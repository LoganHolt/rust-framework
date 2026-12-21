//! Authentication and record permissions on a disposable server.
//!
//! The optional Cloud check uses its own read-only database credentials.
//! Run it with `cargo test --features database-surrealdb --test database cloud_connection -- --ignored`.

use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn url() -> laravel::Result<url::Url> {
    crate::support::surreal_url("auth")
}

#[tokio::test]
#[ignore = "requires a secure instance URL in LARAVEL_TEST_SURREALDB_CLOUD_URL"]
async fn cloud_connection_uses_the_configured_database() -> laravel::Result<()> {
    let Ok(url) = std::env::var("LARAVEL_TEST_SURREALDB_CLOUD_URL") else {
        panic!("set LARAVEL_TEST_SURREALDB_CLOUD_URL to a SurrealDB Cloud instance URL");
    };
    let endpoint = url::Url::parse(&url)?;
    assert_eq!(endpoint.scheme(), "surreal+wss");
    assert!(
        endpoint
            .query_pairs()
            .any(|(key, value)| key == "auth_level" && matches!(value.as_ref(), "database" | "token")),
        "use database credentials or an instance token"
    );

    // Keep the configured scope and leave the instance untouched...
    let db = connect(ConnectionConfig::new(url))?;
    let (ns, name, probe) = db
        .query("SELECT session::ns() AS ns, session::db() AS db, $probe AS probe FROM [true]")
        .bind_named("probe", 42_i64)
        .select_one_as::<(String, String, i64)>()
        .await?
        .unwrap();
    let scope = percent_encoding::percent_decode_str(endpoint.path()).decode_utf8()?;
    assert!(scope == format!("/{ns}/{name}"));
    assert_eq!(probe, 42);
    db.close().await;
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

async fn grant_key(admin: &Connection, statement: String) -> laravel::Result<String> {
    #[derive(serde::Deserialize)]
    struct Grant {
        key: String,
    }

    let row = admin.query(db::AssertSqlSafe(statement)).select_one().await?.unwrap();
    Ok(row.try_get::<db::Json<Grant>>("grant")?.0.key)
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn bearer_grants_respect_the_scope_and_roles_of_the_user() -> laravel::Result<()> {
    use laravel::config::database::{SurrealAuthLevel as Auth, SurrealProtocol};

    let url = url()?;
    let admin = connect(ConnectionConfig::new(url.to_string()))?;
    let (ns, database) = url.path().trim_start_matches('/').split_once('/').unwrap();
    admin
        .query("DEFINE TABLE catalog PERMISSIONS NONE; CREATE catalog:book")
        .statement()
        .await?;
    let options = SurrealOptions::new()
        .host(url.host_str().unwrap())
        .port(url.port().unwrap())
        .namespace(ns)
        .database(database);

    for (scope, level) in [
        ("ROOT", Auth::Root),
        ("NAMESPACE", Auth::Namespace),
        ("DATABASE", Auth::Database),
    ] {
        let suffix = laravel::str::uuid7().simple().to_string();
        let user = format!("reader_{suffix}");
        let access = format!("catalog_{suffix}");
        let secret = laravel::str::uuid7();
        admin
            .query(db::AssertSqlSafe(format!(
                "DEFINE USER {user} ON {scope} PASSWORD '{secret}' ROLES VIEWER;
                 DEFINE ACCESS {access} ON {scope} TYPE BEARER FOR USER"
            )))
            .statement()
            .await?;
        let key = grant_key(&admin, format!("ACCESS {access} ON {scope} GRANT FOR USER {user}")).await?;
        let reader = options
            .clone()
            .auth_level(level)
            .bearer_access(&access)
            .bearer_key(&key);
        for protocol in [SurrealProtocol::Ws, SurrealProtocol::Http] {
            let db = connect(ConnectionConfig::surrealdb(reader.clone().protocol(protocol)))?;
            assert_eq!(db.table("catalog").count().await?, 1);
            assert!(db.query("CREATE catalog:denied").statement().await.is_err());
        }
        admin
            .query(db::AssertSqlSafe(format!("ACCESS {access} ON {scope} REVOKE ALL")))
            .statement()
            .await?;
        let db = connect(ConnectionConfig::surrealdb(reader))?;
        let error = db.table("catalog").count().await.unwrap_err();
        assert!(matches!(error.downcast_ref::<db::DatabaseError>(),
            Some(db::DatabaseError::Protocol(message)) if message.contains("authentication failed")
        ));
        assert!(!format!("{error:?}").contains(&key));
        admin
            .query(db::AssertSqlSafe(format!(
                "REMOVE ACCESS {access} ON {scope}; REMOVE USER {user} ON {scope}"
            )))
            .statement()
            .await?;
    }
    assert_eq!(admin.table("catalog").count().await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn a_new_session_uses_the_current_bearer_key() -> laravel::Result<()> {
    let mut url = url()?;
    let admin = connect(ConnectionConfig::new(url.to_string()))?;
    admin
        .query(
            "CREATE readers:one, readers:two;
             DEFINE TABLE books PERMISSIONS FOR select WHERE owner = $auth;
             CREATE books:one SET owner = readers:one;
             CREATE books:two SET owner = readers:two;
             DEFINE ACCESS catalog ON DATABASE TYPE BEARER FOR RECORD",
        )
        .statement()
        .await?;
    let grant = "ACCESS catalog ON DATABASE GRANT FOR RECORD";
    let first = grant_key(&admin, format!("{grant} readers:one")).await?;
    let second = grant_key(&admin, format!("{grant} readers:two")).await?;
    url.set_username("").unwrap();
    url.set_password(None).unwrap();
    url.set_query(Some("auth_level=database&access=catalog"));
    let calls = Arc::new(AtomicUsize::new(0));
    let requests = Arc::clone(&calls);
    let config = ConnectionConfig::new(url.to_string()).password_provider(move |request| {
        assert_eq!(request.username, "catalog");
        let key = if requests.fetch_add(1, Ordering::SeqCst) == 0 {
            first.clone()
        } else {
            second.clone()
        };
        async move { Ok(key) }
    });
    for expected in ["one", "two"] {
        let db = connect(config.clone())?;
        let ids = db.query("SELECT VALUE id FROM books").select_as::<RecordId>().await?;
        assert_eq!(ids, [RecordId::new("books", expected)]);
        db.close().await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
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
async fn a_record_token_cannot_open_a_different_database() -> laravel::Result<()> {
    let source = url()?;
    let admin = connect(ConnectionConfig::new(source.to_string()))?;
    let reader = reader_config(&admin, source).await?;
    let mut target = url()?;
    let other = connect(ConnectionConfig::new(target.to_string()))?;
    other
        .query("DEFINE TABLE books PERMISSIONS FULL; CREATE books:one")
        .statement()
        .await?;
    target.set_username("").unwrap();
    target.set_password(None).unwrap();
    target.set_query(Some("auth_level=token"));

    for scheme in ["surreal+ws", "surreal+http"] {
        target.set_scheme(scheme).unwrap();
        let mut config = ConnectionConfig::new(target.to_string());
        config.password_provider = reader.password_provider.clone();
        let error = connect(config)?.table("books").count().await.unwrap_err();
        assert!(!db::is_lost_connection(&error), "{error:?}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn a_rejected_delete_does_not_disclose_the_hidden_reference() -> laravel::Result<()> {
    let url = url()?;
    let admin = connect(ConnectionConfig::new(url.to_string()))?;
    let reader = catalog_reader(&admin, url).await?;
    admin
        .query(
            "DEFINE TABLE books PERMISSIONS FULL;
         DEFINE TABLE loans PERMISSIONS NONE;
         DEFINE FIELD book ON loans TYPE record<books> REFERENCE ON DELETE REJECT;
         CREATE books:one;
         CREATE loans:hidden SET book = books:one",
        )
        .statement()
        .await?;

    assert_eq!(reader.table("loans").count().await?, 0);
    let error = reader.query("DELETE books:one").statement().await.unwrap_err();
    assert!(db::is_foreign_key_violation(&error), "{error:?}");
    assert!(!format!("{error:?}").contains("loans"));
    assert_eq!(admin.table("books").count().await?, 1);
    Ok(())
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

/// The record IDs a connection's identity may read from the `readers` table.
async fn readable_readers(db: &Connection) -> laravel::Result<Vec<RecordId>> {
    db.query("SELECT VALUE id FROM readers ORDER BY id")
        .select_as::<RecordId>()
        .await
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn a_record_user_reads_only_their_rows_while_the_service_keeps_its_identity() -> laravel::Result<()> {
    let mut url = url()?;
    let (namespace, database) = url.path().trim_start_matches('/').split_once('/').unwrap();
    let sign_in_request =
        serde_json::json!({"ns": namespace, "db": database, "ac": "catalog", "code": "first"}).to_string();
    let sign_in_endpoint = format!("http://{}:{}/signin", url.host_str().unwrap(), url.port().unwrap());
    let everyone = [RecordId::new("readers", "one"), RecordId::new("readers", "two")];
    let only_the_user = [RecordId::new("readers", "one")];

    let admin = connect(ConnectionConfig::new(url.to_string()))?;
    admin
        .query(
            "DEFINE TABLE readers PERMISSIONS FOR select WHERE id = $auth.id;
         CREATE readers:one SET passcode = 'first';
         CREATE readers:two SET passcode = 'second';
         DEFINE ACCESS catalog ON DATABASE TYPE RECORD SIGNIN (SELECT * FROM readers WHERE passcode = $code)",
        )
        .statement()
        .await?;
    let token = sign_in(sign_in_endpoint.clone(), sign_in_request.clone()).await?;
    let other_token = sign_in(sign_in_endpoint, sign_in_request.replace("first", "second")).await?;

    for scheme in ["surreal+ws", "surreal+http"] {
        url.set_scheme(scheme).unwrap();
        let service = connect(ConnectionConfig::new(url.to_string()))?;

        let seen_by_both = service
            .as_record_user(token.clone(), async |user| {
                Ok((readable_readers(user).await?, readable_readers(&service).await?))
            })
            .await?;
        assert_eq!(seen_by_both.0, only_the_user, "{scheme}");
        assert_eq!(seen_by_both.1, everyone, "{scheme}");

        // Many users in turn, each on a session of their own, never widen what one may read.
        for _ in 0..20 {
            let seen = service.as_record_user(token.clone(), readable_readers).await?;
            assert_eq!(seen, only_the_user, "{scheme}");
        }
        assert_eq!(readable_readers(&service).await?, everyone, "{scheme}");

        // Two users at once stay apart from each other and from the service.
        let (first, second, service_view) = tokio::join!(
            service.as_record_user(token.clone(), readable_readers),
            service.as_record_user(other_token.clone(), readable_readers),
            readable_readers(&service),
        );
        assert_eq!(first?, only_the_user, "{scheme}");
        assert_eq!(second?, [RecordId::new("readers", "two")], "{scheme}");
        assert_eq!(service_view?, everyone, "{scheme}");

        if scheme == "surreal+ws" {
            // Inside the service's transaction the user still reads as themselves.
            let inside_a_service_transaction = service
                .transaction(async |_| service.as_record_user(token.clone(), readable_readers).await)
                .await?;
            assert_eq!(inside_a_service_transaction, only_the_user);

            // A live query opened by the user is subject to the user's permissions.
            let subscribed = service
                .as_record_user(token.clone(), async |user| {
                    let live = user.query("LIVE SELECT * FROM readers").live(4).await?;
                    live.close().await
                })
                .await;
            assert!(subscribed.is_ok(), "{subscribed:?}");
            assert_eq!(readable_readers(&service).await?, everyone);

            // Losing the shared socket midway fails the user's query. It never widens it.
            let after_socket_loss = service
                .as_record_user(token.clone(), async |user| {
                    readable_readers(user).await?;
                    service.close().await;
                    readable_readers(user).await
                })
                .await;
            assert!(
                after_socket_loss.as_ref().map_or(true, |seen| seen == &only_the_user),
                "{after_socket_loss:?}"
            );
            service.disconnect();
            assert_eq!(readable_readers(&service).await?, everyone);

            // A user's transaction commits on their own session.
            service
                .as_record_user(token.clone(), async |user| {
                    user.transaction(async |_| readable_readers(user).await.map(drop)).await
                })
                .await?;
        }

        // A rejected token never falls back to the service identity.
        let rejected = service.as_record_user("not-a-token", readable_readers).await;
        assert!(rejected.is_err(), "{scheme}");

        // Abandoning the user's work midway leaves the service's sessions untouched.
        for _ in 0..10 {
            let abandoned = tokio::time::timeout(
                std::time::Duration::from_millis(100),
                service.as_record_user(token.clone(), async |user| {
                    readable_readers(user).await?;
                    std::future::pending::<laravel::Result<()>>().await
                }),
            )
            .await;
            assert!(abandoned.is_err(), "{scheme}");
        }
        for _ in 0..service.configuration().max_connections {
            assert_eq!(readable_readers(&service).await?, everyone, "{scheme}");
        }
        service.close().await;
    }
    Ok(())
}
