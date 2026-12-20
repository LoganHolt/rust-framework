//! WebSocket and HTTP contracts on a disposable server.

use super::*;
use futures_util::TryStreamExt as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn url() -> laravel::Result<url::Url> {
    crate::support::surreal_url("rpc")
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn native_graph_and_search_queries_keep_their_types_over_rpc() -> laravel::Result<()> {
    for scheme in ["surreal+ws", "surreal+http"] {
        let mut endpoint = url()?;
        endpoint.set_scheme(scheme).unwrap();
        graph_edges(&connect(ConnectionConfig::new(endpoint.to_string()))?).await?;
        for index in ["HNSW", "DISKANN"] {
            let mut endpoint = url()?;
            endpoint.set_scheme(scheme).unwrap();
            let db = connect(ConnectionConfig::new(endpoint.to_string()))?;
            crate::support::surreal_fixture(indexed_neighbors(&db, index)).await?;
            db.query(
                "ALTER TABLE docs PERMISSIONS FOR select WHERE published;
                 UPDATE docs:1 SET embedding = [1,0.1]",
            )
            .statement()
            .await?;

            let reader = auth::catalog_reader(&db, endpoint).await?;
            let vector: db::Vector = vec![1.0_f32, 0.0].into();
            let nearest = db::query!(
                reader,
                "SELECT id, vector::distance::knn() AS distance
                 FROM docs WHERE embedding <|3,50|> {vector} ORDER BY distance, id"
            )
            .select_as::<(RecordId, f64)>()
            .await?;
            assert_eq!(nearest.len(), 2, "{index}");
            assert_eq!(nearest[0].0, RecordId::new("docs", 1));
            assert_eq!(nearest[1].0, RecordId::new("docs", 2));
            assert_eq!(nearest[0].1, nearest[1].1);

            let hidden = db::query!(
                reader,
                "SELECT id FROM docs WHERE published = false AND embedding <|3,50|> {vector}"
            )
            .select()
            .await?;
            assert!(hidden.is_empty(), "{index}");
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn pooled_variables_and_upsert_conflicts_stay_in_scope() -> laravel::Result<()> {
    for scheme in ["surreal+ws", "surreal+http"] {
        let mut endpoint = url()?;
        endpoint.set_scheme(scheme).unwrap();
        let db = connect(ConnectionConfig::new(endpoint.to_string()).max_connections(1))?;
        crate::support::surreal_fixture(scoped_writes(&db)).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn online_indexes_and_transaction_modes_use_the_server_guarantees() -> laravel::Result<()> {
    let db = connect(crate::support::surreal_database("indexes")?)?;
    crate::support::surreal_fixture(online_indexes(&db)).await?;
    transaction_modes(&db).await
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn named_backfills_apply_to_existing_rows() -> laravel::Result<()> {
    migrate_existing_rows(&connect(crate::support::surreal_database("backfill")?)?).await
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn cursors_preserve_shapes_and_report_the_original_failure() -> laravel::Result<()> {
    for scheme in ["surreal+ws", "surreal+http"] {
        let mut endpoint = url()?;
        endpoint.set_scheme(scheme).unwrap();
        let db = connect(ConnectionConfig::new(endpoint.to_string()))?;
        cursor_results(&db).await?;
        crate::support::surreal_fixture(redacted_errors(&db)).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn concurrent_schema_changes_create_each_index_once() -> laravel::Result<()> {
    let builds = (0..12).map(|_| async {
        let db = connect(crate::support::surreal_database("build")?)?;
        db.schema()
            .create("books", |table| {
                table.id();
                table.string("title").unique();
            })
            .await?;
        assert!(db.schema().has_unique("books", ["title"]).await?);

        let attempts = Arc::new(AtomicUsize::new(0));
        let calls = attempts.clone();
        db.before_executing(move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        // A duplicate definition is a permanent error, never a reason to retry.
        assert!(
            db.schema()
                .create("books", |table| {
                    table.id();
                })
                .await
                .is_err()
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        Ok::<_, laravel::Error>(())
    });
    crate::support::surreal_fixture(futures_util::future::try_join_all(builds)).await?;
    Ok(())
}

async fn wait_for_subscription(db: &Connection, id: uuid::Uuid, present: bool) -> laravel::Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let row = db.query("INFO FOR TABLE live_books").select_one().await?.unwrap();
            let lives: serde_json::Value = row.try_get("lives")?;
            if lives.get(id.to_string()).is_some() == present {
                return Ok::<_, laravel::Error>(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await?
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn websocket_live_changes_close_and_drop_are_visible_on_the_server() -> laravel::Result<()> {
    use laravel::db::LiveAction;
    use tokio::time::{Duration, timeout};
    let db = connect(ConnectionConfig::new(url()?.to_string()))?;
    db.query("DEFINE TABLE IF NOT EXISTS live_books SCHEMALESS")
        .statement()
        .await?;
    let key = RecordId::new("live_books", laravel::str::uuid7());
    let mut live = db::query!(db, "LIVE SELECT * FROM live_books WHERE id = {key}")
        .live(4)
        .await?;
    let id = live.id();
    wait_for_subscription(&db, id, true).await?;
    db::query!(db, "CREATE {key} SET title = 'One'").statement().await?;
    db::query!(db, "UPDATE {key} SET title = 'Two'").statement().await?;
    db::query!(db, "DELETE {key}").statement().await?;
    for (action, title) in [
        (LiveAction::Create, "One"),
        (LiveAction::Update, "Two"),
        (LiveAction::Delete, "Two"),
    ] {
        let change = timeout(Duration::from_secs(5), live.try_next())
            .await??
            .expect("expected a change");
        assert_eq!(change.action, action);
        assert_eq!(change.query_id, id);
        assert_eq!(change.row.try_get::<RecordId>("id")?, key);
        assert_eq!(change.row.try_get::<String>("title")?, title);
    }
    live.close().await?;
    wait_for_subscription(&db, id, false).await?;
    let dropped = db.query("LIVE SELECT * FROM live_books").live(1).await?;
    let id = dropped.id();
    wait_for_subscription(&db, id, true).await?;
    drop(dropped);
    wait_for_subscription(&db, id, false).await?;
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn websocket_live_overflow_and_pool_shutdown_signal_a_gap() -> laravel::Result<()> {
    use laravel::db::LiveError;
    use tokio::time::{Duration, timeout};
    let config = crate::support::surreal_database("overflow")?;
    let db = connect(config.clone().max_connections(1))?;
    let writer = connect(config)?;
    db.query("DEFINE TABLE IF NOT EXISTS live_books SCHEMALESS")
        .statement()
        .await?;
    let tag = laravel::str::uuid7();
    let mut live = db::query!(db, "LIVE SELECT * FROM live_books WHERE tag = {tag}")
        .live(1)
        .await?;
    for _ in 0..3 {
        db::query!(writer, "CREATE live_books SET tag = {tag}")
            .statement()
            .await?;
    }
    wait_for_subscription(&writer, live.id(), false).await?;
    assert!(live.try_next().await?.is_some());
    let error = live.try_next().await.unwrap_err();
    assert_eq!(error.downcast_ref::<LiveError>(), Some(&LiveError::Overflow));
    assert!(live.try_next().await?.is_none());
    let mut live = db.query("LIVE SELECT * FROM live_books").live(2).await?;
    timeout(Duration::from_secs(6), db.close()).await?;
    let error = live.try_next().await.unwrap_err();
    assert_eq!(error.downcast_ref::<LiveError>(), Some(&LiveError::Interrupted));
    wait_for_subscription(&writer, live.id(), false).await?;
    writer.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn websocket_live_fulltext_uses_the_previous_value_on_delete() -> laravel::Result<()> {
    use laravel::db::LiveAction;
    use tokio::time::{Duration, timeout};
    let db = connect(ConnectionConfig::new(url()?.to_string()))?;
    let setup = db.query(
        "DEFINE TABLE IF NOT EXISTS live_search SCHEMALESS;
         DEFINE ANALYZER IF NOT EXISTS live_ft TOKENIZERS blank, class FILTERS lowercase;
         DEFINE INDEX IF NOT EXISTS ft_title ON live_search FIELDS title FULLTEXT ANALYZER live_ft BM25 HIGHLIGHTS",
    );
    crate::support::surreal_fixture(setup.statement()).await?;
    let term = "rust";
    let mut live = db::query!(db, "LIVE SELECT * FROM live_search WHERE title @0@ {term}")
        .live(4)
        .await?;
    db.query("CREATE live_search SET title = 'Another book'")
        .statement()
        .await?;
    let key = RecordId::new("live_search", laravel::str::uuid7());
    db::query!(db, "CREATE {key} SET title = 'Rust book'")
        .statement()
        .await?;
    db::query!(db, "DELETE {key}").statement().await?;
    for action in [LiveAction::Create, LiveAction::Delete] {
        let change = timeout(Duration::from_secs(5), live.try_next()).await??.unwrap();
        assert_eq!(change.action, action);
        assert_eq!(change.row.try_get::<RecordId>("id")?, key);
    }
    live.close().await?;
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn replicas_and_sticky_writes_follow_the_environment() -> laravel::Result<()> {
    use laravel::config::Env;
    let writer = url()?;
    let (ns, database) = writer.path().trim_start_matches('/').split_once('/').unwrap();
    let mut reader = writer.clone();
    reader.set_path(&format!("/{ns}/replica"));
    let address = format!("{}:{}", reader.host_str().unwrap(), reader.port().unwrap());
    reader.set_port(Some(1)).unwrap();

    let app = laravel::Application::configure()
        .replace_env(Env::from_iter([
            ("DB_CONNECTION", "primary".to_owned()),
            ("DATABASE_URL", reader.to_string()),
            ("DB_READ_HOSTS", address),
            ("DB_WRITE_URL", writer.to_string()),
            ("DB_STICKY", "true".to_owned()),
        ]))
        .create();
    let read = async || {
        db::default_connection()?
            .query("RETURN session::db()")
            .scalar::<String>()
            .await
    };
    app.scope(async || {
        let db = db::default_connection()?;
        assert_eq!(read().await?.as_deref(), Some("replica"));
        let inside = db
            .transaction(async |tx| tx.query("RETURN session::db()").scalar::<String>().await)
            .await?;
        assert_eq!(inside.as_deref(), Some(database));
        assert_eq!(read().await?.as_deref(), Some("replica"));
        let name = db
            .query("CREATE routing_writes SET source = session::db() RETURN VALUE source")
            .scalar::<String>()
            .await?;
        assert_eq!(name.as_deref(), Some(database));
        assert!(db.has_modified_records());
        assert_eq!(read().await?.as_deref(), Some(database));
        Ok::<_, laravel::Error>(())
    })
    .await?;
    assert_eq!(app.scope(read).await?.as_deref(), Some("replica"));
    connect(ConnectionConfig::new(writer.to_string()))?
        .query("DEFINE SEQUENCE shelf START 42")
        .statement()
        .await?;
    app.scope(async || {
        let db = db::default_connection()?;
        assert_eq!(
            db.query("RETURN sequence::nextval('shelf')").scalar::<i64>().await?,
            Some(42)
        );
        assert!(db.has_modified_records());
        assert_eq!(read().await?.as_deref(), Some(database));
        Ok::<_, laravel::Error>(())
    })
    .await?;
    Ok(())
}

async fn rpc_round_trip(db: &Connection) -> laravel::Result<()> {
    native_mutations(db).await?;
    values::check(db).await?;
    let day = jiff::civil::date(2026, 1, 10);
    let time = jiff::civil::time(8, 55, 43, 444_555_000);
    let local = day.to_datetime(time);
    let decimal: laravel::numeric::Decimal = "123456789012345678901234567891.123456789".parse()?;
    let wide = u64::MAX;
    let short = 12_i16;
    let single = 0.125_f32;
    let input: db::Vector = vec![0.25_f32, 1.0].into();
    let row = db::query!(
        db,
        "RETURN {{ day: {day}, time: {time}, local: {local}, price: {decimal},
            kinds: [type::of({day}), type::of({time}), type::of({local}), type::of({decimal}),
                    type::of({wide}), type::of({short}), type::of({single}), type::of({input}[0])],
            literal: '$_p1' }} /* $_p10 */"
    )
    .select_one()
    .await?
    .unwrap();
    assert_eq!(
        row.try_get::<serde_json::Value>("kinds")?,
        serde_json::json!(["date", "time", "timestamp", "bigdecimal", "u64", "i16", "f32", "f32"])
    );
    assert_eq!(row.try_get::<String>("literal")?, "$_p1");
    assert_eq!(row.try_get::<jiff::civil::Date>("day")?, day);
    assert_eq!(row.try_get::<jiff::civil::Time>("time")?, time);
    assert_eq!(row.try_get::<jiff::civil::DateTime>("local")?, local);
    assert_eq!(row.try_get::<laravel::numeric::Decimal>("price")?, decimal);
    let key = RecordId::new("rpc_books", laravel::str::uuid7());
    let largest = u64::MAX;
    let single = 1.25_f32;
    let title = "a bound 'value'";
    let bytes = vec![0_u8, 4, 255];
    let row = db::query!(
        db,
        "CREATE ONLY {key} SET title = {title}, n = {largest}, f = {single}, data = {bytes} RETURN AFTER"
    )
    .insert_returning()
    .await?
    .unwrap();
    assert_eq!(row.try_get::<RecordId>("id")?, key);
    assert_eq!(row.try_get::<u64>("n")?, largest);
    assert_eq!(row.try_get::<f32>("f")?, single);
    assert_eq!(row.try_get::<Vec<u8>>("data")?, bytes);
    let titles = db::query!(db, "SELECT VALUE title FROM {key}")
        .cursor_as::<String>()
        .try_collect::<Vec<_>>()
        .await?;
    assert_eq!(titles, [title]);
    assert_eq!(
        db::query!(db, "DELETE {key} RETURN VALUE $before.id")
            .delete_returning_as::<RecordId>()
            .await?,
        Some(key)
    );
    assert!(!db.server_version().await?.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn websocket_transactions_provider_and_cursor() -> laravel::Result<()> {
    let mut url = url()?;
    let password = url.password().expect("use a test password in the URL").to_owned();
    url.set_password(None).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let db = connect(ConnectionConfig::new(url.to_string()).password_provider(move |_| {
        observed.fetch_add(1, Ordering::SeqCst);
        let password = password.clone();
        async move { Ok(password) }
    }))?;
    rpc_round_trip(&db).await?;
    let key = RecordId::new("rpc_books", laravel::str::uuid7());
    let mut tx = db.begin().await?;
    db::query!(tx, "CREATE {key} SET title = 'transactional'")
        .insert()
        .await?;
    assert!(db::query!(tx, "SELECT * FROM ONLY {key}").select_one().await?.is_some());
    assert!(db::query!(db, "SELECT * FROM ONLY {key}").select_one().await?.is_none());
    tx.rollback().await?;
    assert!(db::query!(db, "SELECT * FROM ONLY {key}").select_one().await?.is_none());
    assert!(calls.load(Ordering::SeqCst) >= 2);
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn http_rpc_accepts_atomic_batches_and_rejects_interactive_transactions() -> laravel::Result<()> {
    let mut url = url()?;
    let scheme = if url.scheme() == "surreal+wss" {
        "surreal+https"
    } else {
        "surreal+http"
    };
    url.set_scheme(scheme).unwrap();
    let db = connect(ConnectionConfig::new(url.to_string()))?;
    rpc_round_trip(&db).await?;
    assert!(db.begin().await.is_err());
    assert!(db.query("LIVE SELECT * FROM books").live(1).await.is_err());
    let key = RecordId::new("rpc_books", laravel::str::uuid7());
    db::query!(db, "BEGIN; CREATE {key}; DELETE {key}; COMMIT")
        .statement()
        .await?;
    assert!(db::query!(db, "SELECT * FROM ONLY {key}").select_one().await?.is_none());
    db.close().await;
    Ok(())
}
