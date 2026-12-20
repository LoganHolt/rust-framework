//! A subscription owns its WebSocket lease until cleanup. Returning this
//! session to the idle list could deliver a notification to another borrower.

use std::fmt;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::{Stream, StreamExt as _};
use surrealdb::method::QueryStream;
use surrealdb::types::{self, Action, Value as Native};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::db::driver::DriverConn;
use crate::db::pools::Lease;
use crate::db::surrealql::{Statement, statements};
use crate::db::{Row, Value};

use super::{Protocol, Result, SurrealConn, SurrealRow, check, protocol};

/// What changed in a SurrealDB live subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveAction {
    /// A record was created.
    Create,
    /// A record was updated.
    Update,
    /// A record was removed.
    Delete,
}

/// One SurrealDB change, decoded with the same column types as a regular query.
#[derive(Debug)]
pub struct LiveNotification {
    /// The live query's server-assigned identifier.
    pub query_id: Uuid,
    /// The mutation that produced this notification.
    pub action: LiveAction,
    /// The live projection, or the deleted record's previous value.
    pub row: Row,
}

/// Why a subscription ended without a continuous view of the data.
/// Reload the affected records before relying on a new subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LiveError {
    /// The consumer fell behind. The next change would exceed the requested capacity.
    Overflow,
    /// The transport stopped delivering changes, possibly across a reconnect.
    Interrupted,
    /// The server couldn't evaluate the live query for a change.
    Evaluation,
}

impl fmt::Display for LiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self {
            Self::Overflow => "the notification buffer filled",
            Self::Interrupted => "the connection was interrupted",
            Self::Evaluation => "the server couldn't evaluate the query",
        };
        write!(
            f,
            "SurrealDB live query stopped because {reason}. Resynchronize before subscribing again"
        )
    }
}

impl std::error::Error for LiveError {}

/// A bounded stream of changes from a single `LIVE SELECT`. One writer
/// connection stays checked out for the lifetime of this stream.
///
/// Await [`close`](Self::close) to confirm cleanup. Dropping the stream
/// also requests cleanup, but cannot wait for the server's acknowledgement.
#[derive(Debug)]
#[must_use = "keep the subscription alive to receive changes"]
pub struct LiveQuery {
    id: Uuid,
    changes: mpsc::Receiver<LiveNotification>,
    stop: oneshot::Sender<()>,
    task: Option<JoinHandle<crate::Result<()>>>,
}

impl LiveQuery {
    /// The server's subscription identifier.
    #[must_use]
    pub const fn id(&self) -> Uuid {
        self.id
    }

    /// Stop receiving changes, kill the subscription and release its lease.
    ///
    /// # Errors
    ///
    /// Returns a delivery error that hasn't been read yet, or an error if
    /// the server doesn't acknowledge cancellation.
    pub async fn close(self) -> crate::Result<()> {
        let _ = self.stop.send(());
        if let Some(task) = self.task {
            task.await??;
        }
        Ok(())
    }
}

impl Stream for LiveQuery {
    type Item = crate::Result<LiveNotification>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(change) = std::task::ready!(self.changes.poll_recv(cx)) {
            return Poll::Ready(Some(Ok(change)));
        }
        // Report any gap once, after the last successfully buffered change.
        let Some(task) = &mut self.task else {
            return Poll::Ready(None);
        };
        let result = std::task::ready!(Pin::new(task).poll(cx));
        self.task = None;
        Poll::Ready(match result {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(Err(error)),
            Err(error) => Some(Err(error.into())),
        })
    }
}

fn session(lease: &Lease) -> Result<&SurrealConn> {
    match &**lease {
        DriverConn::SurrealDb(conn) if matches!(conn.protocol, Protocol::Ws | Protocol::Wss) => Ok(conn),
        _ => Err(protocol("live queries require a SurrealDB WebSocket connection")),
    }
}

pub(crate) async fn subscribe(
    mut lease: Lease,
    sql: &str,
    params: &[Value<'static>],
    precision: u8,
    capacity: usize,
    timeout: Duration,
) -> Result<LiveQuery> {
    let mut shapes = statements(sql)?;
    if shapes.len() != 1 || shapes[0].operation != "LIVE SELECT" {
        return Err(protocol("expected exactly one LIVE SELECT statement"));
    }
    if !(1..=tokio::sync::Semaphore::MAX_PERMITS).contains(&capacity) {
        return Err(protocol("invalid SurrealDB notification buffer capacity"));
    }

    lease.close_on_drop();
    let client = session(&lease)?.idle()?;
    let (sql, vars) = super::codec::parameters(sql, params, precision, true)?;
    let query = client.query(sql).bind(vars);
    let mut results = tokio::time::timeout(timeout, query.into_future())
        .await
        .map_err(|_| protocol("timed out registering the live query"))??;
    check(&mut results)?;
    let mut stream = results.stream::<Native>(0)?;
    let Native::Uuid(id) = results.take::<Native>(0)? else {
        return Err(protocol("expected a SurrealDB live query ID"));
    };
    let id = id.into_inner();
    let (tx, changes) = mpsc::channel(capacity);
    let (stop, cancelled) = oneshot::channel();
    let shape = shapes.remove(0);
    let task = tokio::spawn(async move {
        let closing = lease.pool_closing();
        let result = forward(&mut stream, &shape, tx, cancelled, closing).await;
        if matches!(result, Ok(End::Killed)) {
            return Ok(());
        }
        // Cleanup is bounded even when the server goes away. The SDK also
        // asks for cancellation on drop, so the lease is never reused.
        let cleanup = tokio::time::timeout(timeout.min(Duration::from_secs(5)), kill(&lease, id)).await;
        result?;
        cleanup.map_err(|_| protocol("timed out closing the live query"))??;
        Ok(())
    });
    Ok(LiveQuery {
        id,
        changes,
        stop,
        task: Some(task),
    })
}

enum End {
    Stop,
    Killed,
}

async fn forward(
    stream: &mut QueryStream<Native>,
    shape: &Statement,
    tx: mpsc::Sender<LiveNotification>,
    mut cancelled: oneshot::Receiver<()>,
    closing: impl Future<Output = ()>,
) -> std::result::Result<End, LiveError> {
    tokio::pin!(closing);
    loop {
        let result = tokio::select! {
            biased;
            _ = &mut cancelled => return Ok(End::Stop),
            () = &mut closing => return Err(LiveError::Interrupted),
            item = stream.next() => item,
        };
        let Some(notification) = result else {
            return Ok(End::Killed);
        };
        let notification = notification.map_err(|_| LiveError::Interrupted)?;
        let action = match notification.action {
            Action::Create => LiveAction::Create,
            Action::Update => LiveAction::Update,
            Action::Delete => LiveAction::Delete,
            Action::Error => return Err(LiveError::Evaluation),
            Action::Killed => return Ok(End::Killed),
        };
        let change = LiveNotification {
            query_id: notification.query_id.into_inner(),
            action,
            row: Row(SurrealRow::wrap(notification.data, &shape.names, shape.scalar)),
        };
        match tx.try_send(change) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Closed(_)) => return Ok(End::Stop),
            Err(mpsc::error::TrySendError::Full(_)) => return Err(LiveError::Overflow),
        }
    }
}

async fn kill(lease: &Lease, id: Uuid) -> Result<()> {
    let client = session(lease)?.idle()?;
    let mut results = client
        .query("KILL $_subscription")
        .bind(("_subscription", types::Uuid::from(id)))
        .await?;
    check(&mut results)?;
    Ok(())
}
