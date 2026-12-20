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
            indexed_neighbors(&db, index).await?;
            db.query(
                "ALTER TABLE docs PERMISSIONS FOR select WHERE published;
                 UPDATE docs:1 SET embedding = [1,0.1]",
            )
            .statement()
            .await?;

            let reader = catalog_reader(&db, endpoint).await?;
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
        scoped_writes(&db).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn online_indexes_and_transaction_modes_use_the_server_guarantees() -> laravel::Result<()> {
    let db = connect(crate::support::surreal_database("indexes")?)?;
    online_indexes(&db).await?;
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
        redacted_errors(&db).await?;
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
    futures_util::future::try_join_all(builds).await?;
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
    db.query("DEFINE TABLE IF NOT EXISTS live_search SCHEMALESS;
              DEFINE ANALYZER IF NOT EXISTS live_ft TOKENIZERS blank, class FILTERS lowercase;
              DEFINE INDEX IF NOT EXISTS ft_title ON live_search FIELDS title FULLTEXT ANALYZER live_ft BM25 HIGHLIGHTS")
        .statement().await?;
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

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn namespace_and_database_users_keep_their_own_permissions() -> laravel::Result<()> {
    use laravel::config::database::SurrealAuthLevel;
    let url = url()?;
    let admin = connect(ConnectionConfig::new(url.to_string()))?;
    let (ns, database) = url.path().trim_start_matches('/').split_once('/').unwrap();
    // Other disposable databases can share this namespace.
    let reader_name = format!("reader_{}", laravel::str::uuid7().simple());
    let secret = laravel::str::uuid7().to_string();
    admin
        .query(db::AssertSqlSafe(format!(
            "DEFINE USER catalog_editor ON DATABASE PASSWORD '{secret}' ROLES EDITOR;
         DEFINE USER {reader_name} ON NAMESPACE PASSWORD '{secret}' ROLES VIEWER;
         DEFINE TABLE IF NOT EXISTS catalog SCHEMALESS PERMISSIONS NONE"
        )))
        .statement()
        .await?;
    let options = SurrealOptions::new()
        .host(url.host_str().unwrap())
        .port(url.port().unwrap())
        .namespace(ns)
        .database(database)
        .password(&secret);
    let writer = connect(ConnectionConfig::surrealdb(
        options
            .clone()
            .username("catalog_editor")
            .auth_level(SurrealAuthLevel::Database),
    ))?;
    let reader = connect(ConnectionConfig::surrealdb(
        options.username(&reader_name).auth_level(SurrealAuthLevel::Namespace),
    ))?;
    writer.query("CREATE catalog SET title = 'Atlas'").statement().await?;
    assert_eq!(reader.table("catalog").count().await?, 1);
    assert!(
        reader
            .query("CREATE catalog SET title = 'Denied'")
            .statement()
            .await
            .is_err()
    );
    assert_eq!(
        admin.table("catalog").filter(col("title").eq("Denied")).count().await?,
        0
    );
    admin
        .query(db::AssertSqlSafe(format!(
            "REMOVE USER catalog_editor ON DATABASE; REMOVE USER {reader_name} ON NAMESPACE"
        )))
        .statement()
        .await?;
    Ok(())
}

async fn sign_in(endpoint: String, body: String) -> laravel::Result<String> {
    let response = reqwest::Client::new()
        .post(endpoint)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .body(body)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let data: serde_json::Value = serde_json::from_slice(&response)?;
    Ok(data["token"].as_str().expect("a database JWT").to_owned())
}

pub(super) async fn catalog_reader(admin: &Connection, url: url::Url) -> laravel::Result<Connection> {
    connect(reader_config(admin, url).await?)
}

pub(super) async fn reader_config(admin: &Connection, mut url: url::Url) -> laravel::Result<ConnectionConfig> {
    let (ns, database) = url.path().trim_start_matches('/').split_once('/').unwrap();
    let code = laravel::str::uuid7().to_string();
    admin
        .query(
            "DEFINE TABLE readers PERMISSIONS NONE;
         CREATE readers:one SET passcode = $_p1;
         DEFINE ACCESS catalog ON DATABASE TYPE RECORD SIGNIN (SELECT * FROM readers WHERE passcode = $code)",
        )
        .bind(&code)
        .statement()
        .await?;
    let token = sign_in(
        format!("http://{}:{}/signin", url.host_str().unwrap(), url.port().unwrap()),
        serde_json::json!({"ns": ns, "db": database, "ac": "catalog", "code": code}).to_string(),
    )
    .await?;
    url.set_username("").unwrap();
    url.set_password(None).unwrap();
    url.set_query(Some("auth_level=token"));
    Ok(ConnectionConfig::new(url.to_string()).password_provider(move |_| {
        let token = token.clone();
        async move { Ok(token) }
    }))
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn materialized_views_enforce_their_own_record_permissions() -> laravel::Result<()> {
    let url = url()?;
    let admin = connect(ConnectionConfig::new(url.to_string()))?;
    let reader = catalog_reader(&admin, url).await?;
    admin
        .query(
            "DEFINE TABLE books PERMISSIONS NONE;
         CREATE books:1 SET owner = readers:one, title = 'Atlas';
         CREATE books:2 SET owner = readers:two, title = 'Ocean'",
        )
        .statement()
        .await?;
    admin
        .schema()
        .create_view(
            "my_books",
            "SELECT owner, title FROM books",
            "FOR select WHERE owner = $auth.id",
        )
        .await?;
    admin
        .schema()
        .create_view("all_books", "SELECT title FROM books", "NONE")
        .await?;
    assert_eq!(admin.table("all_books").count().await?, 2);
    assert_eq!(reader.table("books").count().await?, 0);
    assert_eq!(reader.table("all_books").count().await?, 0);
    assert_eq!(reader.table("my_books").pluck::<String>("title").await?, ["Atlas"]);
    admin
        .query("UPDATE books:1 SET owner = readers:two; UPDATE books:2 SET owner = readers:one")
        .statement()
        .await?;
    assert_eq!(reader.table("my_books").pluck::<String>("title").await?, ["Ocean"]);
    admin.query("DELETE books:2").statement().await?;
    assert_eq!(reader.table("my_books").count().await?, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn a_new_session_requests_a_fresh_database_token_after_expiry() -> laravel::Result<()> {
    use tokio::time::Duration;
    let mut url = url()?;
    let admin = connect(ConnectionConfig::new(url.to_string()))?;
    let secret = laravel::str::uuid7().to_string();
    admin
        .query(db::AssertSqlSafe(format!(
            "DEFINE USER token_reader ON DATABASE PASSWORD '{secret}' ROLES VIEWER DURATION FOR TOKEN 2s;
         DEFINE TABLE IF NOT EXISTS catalog SCHEMALESS PERMISSIONS NONE;
         CREATE catalog:book"
        )))
        .statement()
        .await?;

    let (ns, database) = url.path().trim_start_matches('/').split_once('/').unwrap();
    let body = serde_json::json!({
        "ns": ns, "db": database, "user": "token_reader", "pass": secret,
    })
    .to_string();
    let endpoint = format!("http://{}:{}/signin", url.host_str().unwrap(), url.port().unwrap());
    url.set_password(None).unwrap();
    url.set_username("").unwrap();
    url.set_query(Some("auth_level=token"));
    let requests = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&requests);
    let db = connect(
        ConnectionConfig::new(url.to_string())
            .max_connections(1)
            .password_provider(move |request| {
                assert_eq!(request.username, "token");
                let endpoint = endpoint.clone();
                let body = body.clone();
                calls.fetch_add(1, Ordering::SeqCst);
                sign_in(endpoint, body)
            }),
    )?;
    assert_eq!(db.table("catalog").count().await?, 1);
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_secs(3)).await;

    // An idle socket may already have been discarded by the checkout ping...
    match db.table("catalog").count().await {
        Ok(count) => assert_eq!(count, 1),
        Err(error) => {
            assert!(db::is_lost_connection(&error), "{error:?}");
            assert_eq!(requests.load(Ordering::SeqCst), 1);
            assert_eq!(db.table("catalog").count().await?, 1);
        }
    }
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    admin.query("REMOVE USER token_reader ON DATABASE").statement().await?;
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
