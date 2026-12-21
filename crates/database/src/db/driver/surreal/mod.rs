//! A pool slot owns a session. The SDK moves that session into an interactive
//! transaction and returns it only after a successful commit or cancellation.

mod auth;
mod codec;
mod error;
pub(crate) mod live;
mod options;
mod wire;

use std::borrow::Cow;

use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use surrealdb::engine::any::{self, Any};
use surrealdb::method::{Query, StreamItem, Transaction};
use surrealdb::opt::Config;
use surrealdb::types::Value as Native;
use tokio::time::{Instant, timeout_at};

use crate::config::database::{SslMode, SurrealProtocol as Protocol};
use crate::db::Driver;
use crate::db::driver::Parameters;
use crate::db::surrealql::{Statement, statements};
use crate::db::transaction::Lifecycle;

use super::{DatabaseError, DriverResult, DriverResultSet, DriverRow};
pub(crate) use codec::SurrealRow;
use error::check;
pub(crate) use options::{Options, SharedTransport};

type Client = surrealdb::Surreal<Any>;
type Result<T> = std::result::Result<T, DatabaseError>;

// Transaction contains a native Value, whose auto-trait proof alone can
// consume the handler's entire recursion budget. Keep that proof here,
// outside the types stored in every application connection pool.
trait ActiveTransaction: Send + Sync {
    fn client(&self) -> &Client;
    fn query<'a>(&'a self, sql: Cow<'a, str>) -> Query<'a, Any>;
    fn finish(self: Box<Self>, command: Lifecycle) -> BoxFuture<'static, Result<Client>>;
}

impl ActiveTransaction for Transaction<Any> {
    fn client(&self) -> &Client {
        Transaction::client(self)
    }

    fn query<'a>(&'a self, sql: Cow<'a, str>) -> Query<'a, Any> {
        Transaction::query(self, sql)
    }

    fn finish(self: Box<Self>, command: Lifecycle) -> BoxFuture<'static, Result<Client>> {
        Box::pin(async move {
            match command {
                Lifecycle::Commit => self.commit().await,
                Lifecycle::Rollback => self.cancel().await,
                _ => return Err(protocol("invalid SurrealDB transaction state")),
            }
            .map_err(DatabaseError::from)
        })
    }
}

enum Session {
    Idle(Client),
    InTransaction(Box<dyn ActiveTransaction>),
    Closed,
}

pub(crate) struct SurrealConn {
    session: Session,
    protocol: Protocol,
    /// Whether closing this session may shut down the connection under it. An embedded
    /// store and a borrowed connection both serve other sessions.
    owns_transport: bool,
}

fn protocol(reason: &str) -> DatabaseError {
    DatabaseError::Protocol(reason.into())
}

impl SurrealConn {
    pub(super) async fn connect(options: &Options, deadline: Instant) -> Result<Self> {
        timeout_at(deadline, Self::open(options))
            .await
            .map_err(|_| DatabaseError::PoolTimedOut)?
    }

    async fn open(options: &Options) -> Result<Self> {
        let o = &options.settings;
        let address = options.endpoint().map_err(|_| protocol("invalid SurrealDB endpoint"))?;
        let mut config = Config::new();
        if o.protocol.secure() {
            config = config.rustls(super::tls::client_config(
                SslMode::VerifyFull,
                o.ssl_root_cert.as_deref(),
                o.ssl_client_cert.as_deref(),
                o.ssl_client_key.as_deref(),
            )?);
        }
        let connect = || async move { any::connect((address, config)).await.map_err(DatabaseError::from) };
        // A clone starts with the identity of the session it was cloned from. Nothing may
        // query it before the authentication below replaces that identity, and only a
        // token replaces it for certain.
        if options.borrowed_transport && o.auth_level != crate::config::database::SurrealAuthLevel::Token {
            return Err(protocol(
                "a borrowed SurrealDB connection requires token authentication",
            ));
        }
        let shares_transport = o.protocol.embedded() || options.borrowed_transport;
        let client = if shares_transport {
            options.engine.get_or_try_init(connect).await?.clone()
        } else {
            connect().await?
        };

        auth::authenticate(&client, o)
            .await
            .map_err(|err| error::authentication(&err))?;

        // USE may create both the namespace and the database. Two new sessions
        // can race on either creation. Retry only USE, before any user query.
        let mut conflicts = 0;
        while let Err(error) = client.use_ns(&o.namespace).use_db(&o.database).await {
            let error = DatabaseError::from(error);
            if conflicts == 2 || !error.is_retryable(Driver::SurrealDb) {
                return Err(error);
            }
            conflicts += 1;
        }

        let mut scope = client.query("RETURN session::ns(); RETURN session::db()").await?;
        if check(&mut scope)? != 2
            || scope.take::<Native>(0)? != Native::String(o.namespace.clone())
            || scope.take::<Native>(1)? != Native::String(o.database.clone())
        {
            return Err(protocol(
                "SurrealDB failed to select the configured namespace and database",
            ));
        }
        Ok(Self {
            session: Session::Idle(client),
            protocol: o.protocol,
            owns_transport: !shares_transport,
        })
    }

    /// This session's WebSocket, for a record user's sessions to share.
    ///
    /// HTTP has no socket to share, and an embedded engine has no users. A session inside a
    /// transaction isn't lent, so a user's session can't start from an open transaction.
    pub(super) fn shareable_transport(&self) -> Option<SharedTransport> {
        match (&self.session, self.protocol) {
            (Session::Idle(client), Protocol::Ws | Protocol::Wss) if self.owns_transport => {
                Some(SharedTransport::of(client))
            }
            _ => None,
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        matches!(self.session, Session::Closed)
    }

    pub(super) fn in_transaction(&self) -> bool {
        matches!(self.session, Session::InTransaction(_))
    }

    fn idle(&self) -> Result<&Client> {
        match &self.session {
            Session::Idle(client) => Ok(client),
            _ => Err(protocol("expected an idle SurrealDB session")),
        }
    }

    pub(crate) async fn version(&self) -> Result<String> {
        // The version RPC reads server metadata without executing a query on the transaction.
        let client = match &self.session {
            Session::InTransaction(tx) => tx.client(),
            _ => self.idle()?,
        };
        Ok(client.version().await?.to_string())
    }

    pub(super) async fn ping(&self) -> Result<()> {
        self.idle()?.health().await.map_err(DatabaseError::from)
    }

    pub(super) async fn close(self) {
        let client = match self.session {
            Session::Idle(client) => client,
            Session::InTransaction(tx) => match tx.finish(Lifecycle::Rollback).await {
                Ok(client) => client,
                Err(_) => return,
            },
            Session::Closed => return,
        };
        // An embedded session shares the pool's store. Shutting it down here
        // would invalidate every other session and erase a memory database.
        // A record user's session shares the service's socket in the same way.
        if self.owns_transport {
            let _ = client.shutdown().await;
        }
    }

    pub(super) async fn lifecycle(&mut self, command: Lifecycle) -> Result<DriverResult> {
        if matches!(self.protocol, Protocol::Http | Protocol::Https) {
            return Err(protocol(
                "interactive SurrealDB transactions require WebSocket or an embedded engine",
            ));
        }
        if command == Lifecycle::Begin && self.in_transaction() {
            return Err(protocol("SurrealDB doesn't support savepoints"));
        }
        // A cancelled future or ambiguous failure leaves the slot closed.
        let session = std::mem::replace(&mut self.session, Session::Closed);
        self.session = match (session, command) {
            (Session::Idle(client), Lifecycle::Begin) => Session::InTransaction(Box::new(client.begin().await?)),
            (Session::InTransaction(tx), command) => Session::Idle(tx.finish(command).await?),
            _ => return Err(protocol("invalid SurrealDB transaction state")),
        };
        Ok(DriverResult::default())
    }

    fn prepare<'a>(
        &'a self,
        sql: &'a str,
        params: &Parameters,
        precision: u8,
    ) -> Result<(Query<'a, Any>, Vec<Statement>)> {
        let shapes = statements(sql)?;
        let mut batch = false;
        for shape in &shapes {
            if matches!(shape.operation.as_str(), "USE" | "OPTION") {
                return Err(protocol(
                    "SurrealDB session settings belong in the connection configuration",
                ));
            }
            if shape.operation == "LIVE SELECT" {
                return Err(protocol(
                    "LIVE SELECT needs a dedicated subscription, not a pooled query",
                ));
            }
            if self.in_transaction() && matches!(shape.operation.as_str(), "BEGIN" | "COMMIT" | "CANCEL" | "ROLLBACK") {
                return Err(protocol(
                    "raw transaction control inside a Laravel transaction is unsupported",
                ));
            }
            match shape.operation.as_str() {
                "BEGIN" if !batch => batch = true,
                "COMMIT" | "CANCEL" | "ROLLBACK" if batch => batch = false,
                "BEGIN" | "COMMIT" | "CANCEL" | "ROLLBACK" => {
                    return Err(protocol("unmatched SurrealDB transaction control"));
                }
                _ => {}
            }
        }
        if batch {
            return Err(protocol("complete a raw SurrealDB transaction in one request"));
        }
        let (sql, vars) = wire::parameters(sql, params, precision, !self.protocol.embedded())?;
        let query = match &self.session {
            Session::Idle(client) => client.query(sql),
            Session::InTransaction(tx) => tx.query(sql),
            Session::Closed => return Err(protocol("the SurrealDB session is closed")),
        };
        Ok((query.bind(vars), shapes))
    }

    async fn run(&self, sql: &str, params: &Parameters, precision: u8) -> Result<Vec<(Native, Statement)>> {
        let (query, shapes) = self.prepare(sql, params, precision)?;
        let mut response = query.await?;
        let count = check(&mut response)?;
        let mut slots = Vec::with_capacity(count);
        let mut shapes = shapes.into_iter();
        for i in 0..count {
            slots.push((response.take::<Native>(i)?, shapes.next().unwrap_or_default()));
        }
        Ok(slots)
    }

    pub(super) async fn result_sets(
        &self,
        sql: &str,
        params: &Parameters,
        precision: u8,
    ) -> Result<Vec<DriverResultSet>> {
        Ok(self
            .run(sql, params, precision)
            .await?
            .into_iter()
            .map(|(value, shape)| {
                let rows = rows(value, &shape);
                let count = if shape.writes() { rows.len() as u64 } else { 0 };
                (
                    rows,
                    DriverResult {
                        rows_affected: count,
                        last_insert_id: None,
                    },
                )
            })
            .collect())
    }

    pub(super) async fn rows(&self, sql: &str, params: &Parameters, precision: u8) -> Result<Vec<DriverRow>> {
        Ok(self
            .run(sql, params, precision)
            .await?
            .pop()
            .map(|(value, shape)| rows(value, &shape))
            .unwrap_or_default())
    }

    pub(super) async fn returning(
        &self,
        sql: &str,
        params: &Parameters,
        precision: u8,
        limit: usize,
    ) -> Result<(Vec<DriverRow>, bool)> {
        let mut rows = self.rows(sql, params, precision).await?;
        let modified = !rows.is_empty();
        rows.truncate(limit);
        Ok((rows, modified))
    }

    pub(super) async fn execute(&self, sql: &str, params: &Parameters, precision: u8) -> Result<DriverResult> {
        let slots = self.run(sql, params, precision).await?;
        let rows_affected = slots
            .into_iter()
            .filter(|(_, shape)| shape.writes())
            .map(|(value, shape)| match value {
                Native::Array(array) if !shape.only => array.len() as u64,
                Native::None => 0,
                _ => 1,
            })
            .sum();
        Ok(DriverResult {
            rows_affected,
            last_insert_id: None,
        })
    }

    pub(super) async fn column_names(&self, sql: &str) -> Result<Vec<String>> {
        let mut shapes = statements(sql)?;
        if shapes.len() != 1 || shapes[0].operation != "SELECT" {
            return Err(protocol("SurrealDB projection discovery requires a single SELECT"));
        }
        let mut shape = shapes.remove(0);
        if shape.wildcard {
            let table = shape
                .table
                .ok_or_else(|| protocol("cannot infer a SurrealDB wildcard projection"))?;
            let sql = "INFO FOR TABLE $_p1 STRUCTURE";
            let params = Parameters {
                values: vec![table.into()],
                ..Default::default()
            };
            let Some((Native::Object(info), _)) = self.run(sql, &params, 9).await?.pop() else {
                return Err(protocol("SurrealDB returned no table metadata"));
            };
            shape.names.push("id".into());
            if let Some(Native::Array(fields)) = info.get("fields") {
                for field in fields.iter() {
                    if let Native::Object(def) = field
                        && let Some(Native::String(name)) = def.get("name")
                        && !shape.names.contains(name)
                    {
                        shape.names.push(name.clone());
                    }
                }
            }
        }
        Ok(shape.names)
    }

    pub(super) fn query_stream<'a>(
        &'a self,
        sql: &'a str,
        params: &Parameters,
        precision: u8,
    ) -> Result<BoxStream<'a, Result<DriverRow>>> {
        let (query, shapes) = self.prepare(sql, params, precision)?;
        let count = shapes.len();
        let last = count.saturating_sub(1);
        let shape = shapes.into_iter().last().unwrap_or_default();
        // The SDK flattens arrays in ONLY projections and omits NONE
        // values in some streams. Fetch these scalar results intact.
        if shape.only || shape.operation == "RETURN" {
            return Ok(Box::pin(async_stream::try_stream! {
                let mut response = query.await?;
                if check(&mut response)? > last {
                    for row in rows(response.take::<Native>(last)?, &shape) {
                        yield row;
                    }
                }
            }));
        }
        let mut stream = query.stream_items()?;
        Ok(Box::pin(async_stream::try_stream! {
            let mut cancelled = None;
            while let Some(item) = stream.next().await {
                match item? {
                    StreamItem::Row { statement, value } => {
                        if statement == last && cancelled.is_none() {
                            yield SurrealRow::wrap(value, &shape.names, shape.scalar);
                        }
                    }
                    StreamItem::StatementEnd { statement, result, .. } => {
                        if let Err(error) = result {
                            if !error::secondary(&error) {
                                Err(error::statement(error, statement, count))?;
                            } else if cancelled.is_none() {
                                cancelled = Some(error::statement(error, statement, count));
                            }
                        }
                    }
                }
            }
            if let Some(error) = cancelled {
                Err(error)?;
            }
        }))
    }
}

fn rows(value: Native, shape: &Statement) -> Vec<DriverRow> {
    let wrap = |v| SurrealRow::wrap(v, &shape.names, shape.scalar);
    match value {
        Native::Array(array) if !shape.only => array.into_iter().map(wrap).collect(),
        Native::None if shape.operation != "RETURN" => Vec::new(),
        value => vec![wrap(value)],
    }
}
