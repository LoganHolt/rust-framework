//! Checkouts, connection failures, and commits interrupted at the server's reply.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::TryStreamExt as _;
use tokio::sync::oneshot;

use super::*;

fn url() -> laravel::Result<url::Url> {
    crate::support::surreal_url("pool")
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn concurrent_first_connections_can_select_the_same_new_database() -> laravel::Result<()> {
    let mut url = url()?;
    let namespace = format!("library_{}", laravel::str::uuid7().simple());
    url.set_path(&format!("/{namespace}/catalog"));
    let db = connect(ConnectionConfig::new(url.to_string()).max_connections(8))?;
    let sessions = (0..8).map(|_| db.query("RETURN session::db()").scalar::<String>());
    for name in futures_util::future::try_join_all(sessions).await? {
        assert_eq!(name.as_deref(), Some("catalog"));
    }
    db.query(db::AssertSqlSafe(format!("REMOVE NAMESPACE {namespace}")))
        .statement()
        .await?;
    Ok(())
}

enum Reply {
    Drop,
    Hold(oneshot::Sender<()>, oneshot::Receiver<()>),
}

/// Interrupt a single reply after the server has performed the operation. Keeping the
/// server running lets the test check what committed.
struct Proxy {
    connection: Connection,
    next: Arc<Mutex<Option<Reply>>>,
    listener: tokio::task::JoinHandle<()>,
}

impl Proxy {
    async fn start(url: &url::Url) -> laravel::Result<Self> {
        use laravel::config::database::Endpoint;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::{TcpListener, TcpStream};

        let host = url.host_str().unwrap().to_owned();
        let port = url.port().unwrap_or(8000);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?.to_string();
        let connection = connect(
            ConnectionConfig::new(url.to_string())
                .write(Endpoint::hosts([addr]))
                .max_connections(1),
        )?;
        let next = Arc::new(Mutex::new(None));
        let replies = Arc::clone(&next);
        let listener = tokio::spawn(async move {
            while let Ok((mut downstream, _)) = listener.accept().await {
                let Ok(mut upstream) = TcpStream::connect((host.as_str(), port)).await else {
                    break;
                };
                let replies = Arc::clone(&replies);
                tokio::spawn(async move {
                    let (mut client, mut reply) = downstream.split();
                    let (mut server, mut request) = upstream.split();
                    let responses = async {
                        let mut buf = [0; 8192];
                        while let Ok(n) = server.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            let action = replies.lock().unwrap().take();
                            match action {
                                Some(Reply::Drop) => break,
                                Some(Reply::Hold(arrived, release)) => {
                                    let _ = arrived.send(());
                                    let _ = release.await;
                                }
                                None => {}
                            }
                            if reply.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    };
                    tokio::select! {
                        _ = tokio::io::copy(&mut client, &mut request) => {}
                        () = responses => {}
                    }
                });
            }
        });
        Ok(Self {
            connection,
            next,
            listener,
        })
    }

    fn lose_next_reply(&self) {
        *self.next.lock().unwrap() = Some(Reply::Drop);
    }

    fn hold_next_reply(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (arrived, wait) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        *self.next.lock().unwrap() = Some(Reply::Hold(arrived, resume));
        (wait, release)
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn websocket_lost_write_and_commit_replies_are_never_replayed() -> laravel::Result<()> {
    use tokio::time::{Duration, timeout};
    let url = url()?;
    let proxy = Proxy::start(&url).await?;
    let db = &proxy.connection;
    let key = RecordId::new("inventory", laravel::str::uuid7());
    db::query!(db, "CREATE {key} SET copies = 0").statement().await?;
    proxy.lose_next_reply();
    let error = timeout(
        Duration::from_secs(8),
        db::query!(db, "UPDATE {key} SET copies += 1 RETURN AFTER").select(),
    )
    .await?
    .unwrap_err();
    assert!(db::is_lost_connection(&error), "{error:?}");
    assert_eq!(
        db.table("inventory")
            .filter(col("id").eq(&key))
            .value::<i64>("copies")
            .await?,
        Some(1)
    );

    let attempts = AtomicUsize::new(0);
    let callbacks = Arc::new(AtomicUsize::new(0));
    let observer = std::sync::OnceLock::new();
    let result = db.transaction_with_attempts(3, async |tx| {
        attempts.fetch_add(1, Ordering::SeqCst);
        assert!(observer.set(tx.observe()).is_ok());
        let callbacks = Arc::clone(&callbacks);
        tx.after_commit(move || async move {
            callbacks.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await?;
        db::query!(tx, "UPDATE {key} SET copies += 1").update().await?;
        proxy.lose_next_reply();
        Ok(())
    });
    let error = timeout(Duration::from_secs(8), result).await?.unwrap_err();
    assert!(db::is_lost_connection(&error), "{error:?}");
    assert_eq!(
        observer.into_inner().unwrap().wait().await,
        db::TransactionOutcome::Unknown
    );
    assert_eq!(callbacks.load(Ordering::SeqCst), 0);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        db.table("inventory")
            .filter(col("id").eq(&key))
            .value::<i64>("copies")
            .await?,
        Some(2)
    );
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn a_disconnected_live_subscription_reports_a_gap_and_releases_its_slot() -> laravel::Result<()> {
    use tokio::time::{Duration, timeout};
    let url = url()?;
    let proxy = Proxy::start(&url).await?;
    let db = &proxy.connection;
    let writer = connect(ConnectionConfig::new(url.to_string()))?;
    db.query("DEFINE TABLE IF NOT EXISTS live_books SCHEMALESS")
        .statement()
        .await?;
    let tag = laravel::str::uuid7();
    let mut live = db::query!(db, "LIVE SELECT * FROM live_books WHERE tag = {tag}")
        .live(1)
        .await?;
    proxy.lose_next_reply();
    db::query!(writer, "CREATE live_books SET tag = {tag}")
        .statement()
        .await?;
    let error = timeout(Duration::from_secs(8), live.try_next()).await?.unwrap_err();
    assert_eq!(error.downcast_ref::<db::LiveError>(), Some(&db::LiveError::Interrupted));
    assert!(live.try_next().await?.is_none());
    let rows = timeout(
        Duration::from_secs(3),
        db.table("live_books").filter(col("tag").eq(tag)).count(),
    )
    .await??;
    assert_eq!(rows, 1);
    db.close().await;
    writer.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn cancelling_a_stalled_checkout_releases_the_permit() -> laravel::Result<()> {
    use tokio::time::{Duration, timeout};
    let mut url = url()?;
    let password = url.password().unwrap().to_owned();
    url.set_password(None).unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&attempts);
    let db = connect(
        ConnectionConfig::new(url.to_string())
            .max_connections(1)
            .password_provider(move |_| {
                let attempt = calls.fetch_add(1, Ordering::SeqCst);
                let password = password.clone();
                async move {
                    if attempt == 0 {
                        std::future::pending::<()>().await;
                    }
                    Ok(password)
                }
            }),
    )?;
    assert!(
        timeout(Duration::from_millis(75), db.query("RETURN 1").select())
            .await
            .is_err()
    );
    timeout(Duration::from_secs(3), db.query("RETURN 2").select()).await??;
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn timing_out_the_caller_does_not_drop_a_commit_or_its_callbacks() -> laravel::Result<()> {
    use tokio::time::{Duration, timeout};

    let proxy = Proxy::start(&url()?).await?;
    let db = &proxy.connection;
    db.query("CREATE stock:1 SET copies = 0").statement().await?;
    let mut tx = db.begin().await?;
    tx.query("UPDATE stock:1 SET copies += 1").update().await?;
    let observer = tx.observe();
    let (committed, mut after) = oneshot::channel();
    tx.after_commit(move || async move {
        committed.send(()).unwrap();
        Ok(())
    })
    .await?;

    // The server has committed, but the driver can't know that until it receives the reply...
    let (arrived, release) = proxy.hold_next_reply();
    {
        let commit = tx.commit();
        tokio::pin!(commit);
        tokio::select! {
            result = &mut commit => panic!("commit returned before the reply: {result:?}"),
            arrived = timeout(Duration::from_secs(5), arrived) => arrived??,
        }
        assert!(timeout(Duration::from_millis(20), &mut commit).await.is_err());
    }
    assert_eq!(after.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    release.send(()).unwrap();
    assert_eq!(
        timeout(Duration::from_secs(5), observer.wait()).await?,
        db::TransactionOutcome::Committed
    );
    timeout(Duration::from_secs(5), after).await??;
    assert_eq!(db.table("stock").value::<i64>("copies").await?, Some(1));
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn a_burst_of_waiters_respects_the_connection_limit() -> laravel::Result<()> {
    use tokio::time::{Duration, timeout};

    let mut url = url()?;
    // Have the table in place before the first three initializers write to it...
    let setup = connect(ConnectionConfig::new(url.to_string()))?;
    setup.query("DEFINE TABLE sessions SCHEMALESS").statement().await?;
    setup.close().await;

    let password = url.password().unwrap().to_owned();
    url.set_password(None).unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&attempts);
    let db = connect(
        ConnectionConfig::new(url.to_string())
            .max_connections(3)
            .initialize("CREATE sessions SET opened = time::now()")
            .password_provider(move |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                let password = password.clone();
                async move { Ok(password) }
            }),
    )?;

    let (first, second, third) = tokio::try_join!(db.begin(), db.begin(), db.begin())?;
    let waiters = futures_util::future::try_join_all((0..24).map(|n| {
        let query = db::query!(db, "RETURN {n}");
        async move {
            assert_eq!(query.scalar::<i64>().await?, Some(i64::from(n)));
            Ok::<_, laravel::Error>(())
        }
    }));
    tokio::pin!(waiters);
    assert!(timeout(Duration::from_millis(50), &mut waiters).await.is_err());
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    tokio::try_join!(first.rollback(), second.rollback(), third.rollback())?;
    timeout(Duration::from_secs(5), waiters).await??;
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(db.table("sessions").count().await?, 3);
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn idle_and_aged_connections_run_initializers_only_when_replaced() -> laravel::Result<()> {
    use tokio::time::{Duration, sleep};

    for idle in [true, false] {
        let config = ConnectionConfig::new(url()?.to_string())
            .max_connections(1)
            .initialize("CREATE sessions SET opened = time::now()");
        let expiry = Duration::from_millis(300);
        let db = connect(if idle {
            config.idle_timeout(expiry)
        } else {
            config.max_lifetime(expiry)
        })?;
        assert_eq!(db.table("sessions").count().await?, 1);
        if idle {
            sleep(expiry + Duration::from_millis(30)).await;
        } else {
            let mut tx = db.begin().await?;
            sleep(expiry + Duration::from_millis(30)).await;
            assert_eq!(
                tx.query("SELECT VALUE count() FROM sessions GROUP ALL")
                    .scalar::<i64>()
                    .await?,
                Some(1)
            );
            tx.rollback().await?;
        }
        assert_eq!(db.table("sessions").count().await?, 2);
        db.close().await;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn a_connection_idle_long_enough_for_a_ping_keeps_its_scope() -> laravel::Result<()> {
    use tokio::time::{Duration, sleep, timeout};

    let url = url()?;
    let db = connect(ConnectionConfig::new(url.to_string()).max_connections(1))?;
    let key = RecordId::new("stock", laravel::str::uuid7());
    db::query!(db, "CREATE {key} SET copies = 3").statement().await?;
    sleep(Duration::from_millis(1300)).await;

    let query = db::query!(db, "SELECT VALUE copies FROM ONLY {key}");
    assert_eq!(timeout(Duration::from_secs(5), query.scalar::<i64>()).await??, Some(3));
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn acquiring_a_connection_includes_its_initializers() -> laravel::Result<()> {
    use tokio::time::{Duration, timeout};

    let db = connect(
        ConnectionConfig::new(url()?.to_string())
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(150))
            .initialize("SLEEP 1s"),
    )?;
    let error = timeout(Duration::from_secs(3), db.query("RETURN 1").select())
        .await?
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<db::DatabaseError>(),
            Some(db::DatabaseError::PoolTimedOut)
        ),
        "{error:?}"
    );
    timeout(Duration::from_secs(3), db.close()).await?;
    Ok(())
}
