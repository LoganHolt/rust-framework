//! Model, migration, and isolated application contracts.

use super::*;
use laravel::Application;
use laravel::config::Env;
use laravel::model::model;
use laravel::testing::MakesConsoleRequests;

db::migrations!(pub fn books = "tests/fixtures/migrations/surrealdb");
db::migrations!(fn failing = "tests/fixtures/migrations/surrealdb-failing");
use crate::framework;

#[model]
#[derive(PartialEq)]
pub struct Book {
    pub id: i64,
    pub title: String,
    #[default]
    pub copies: u64,
    pub note: Option<String>,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

fn app(path: &std::path::Path) -> Application {
    application(path, "surreal+mem://test/main")
}

fn application(path: &std::path::Path, url: &str) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", path.to_str().unwrap()),
            ("APP_ENV", "testing"),
            ("DB_CONNECTION", "primary"),
            ("DATABASE_URL", url),
        ]))
        .with_migrations(books())
        .create()
}

#[model(hooks)]
pub struct Edition {
    pub id: i64,
    pub title: String,
    pub copies: i64,
}

static CREATING: tokio::sync::Notify = tokio::sync::Notify::const_new();

impl laravel::model::Hooks for Edition {
    async fn creating(edition: &mut laravel::model::Draft<Self>) -> laravel::Result<()> {
        match edition.get(Self::title).map(String::as_str) {
            Some("Delayed") => {
                CREATING.notify_one();
                std::future::pending().await
            }
            Some("Rejected") => Err(laravel::abort_with(422, "edition rejected")),
            Some("Contested") => {
                // Commit the other writer's insert between the lookup and create.
                db::default_connection()?
                    .outside_transaction()
                    .table("editions")
                    .insert(values! { title: "Contested", copies: 7 })
                    .await?;
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[tokio::test]
async fn failed_or_cancelled_hooks_cannot_commit_part_of_a_group() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    app(root.path())
        .scope(async || {
            let db = db::default_connection()?;
            db.schema()
                .create("editions", |table| {
                    table.id();
                    table.string("title").unique();
                    table.big_integer("copies");
                })
                .await?;

            for title in ["Rejected", "Delayed"] {
                let result = db
                    .transaction(async |_tx| {
                        let writes = Edition::query().create_many([
                            Edition::create().title("First").copies(1),
                            Edition::create().title(title).copies(2),
                        ]);
                        if title == "Rejected" {
                            assert!(writes.await.is_err());
                        } else {
                            tokio::select! {
                                _ = CREATING.notified() => {},
                                _ = async { writes.await } => panic!("the second hook should be pending"),
                                _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("hook not called"),
                            }
                        }
                        Ok(())
                    })
                    .await;
                assert!(result.is_err(), "a partially applied group cannot commit");
                assert_eq!(Edition::query().count().await?, 0);
            }

            let winner = Edition::first_or_create(Edition::title.eq("Contested"), Edition::create().copies(2)).await?;
            assert_eq!(winner.copies, 7);
            assert_eq!(Edition::query().count().await?, 1);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn model_helpers_join_the_open_transaction_without_a_savepoint() -> laravel::Result<()> {
    use laravel::model::{create, row};
    let root = tempfile::tempdir()?;
    let app = app(root.path());
    app.command("migrate").await.assert_successful();
    app.scope(async || {
        db::transaction(async |_tx| {
            let first = Book::first_or_create(Book::title.eq("One"), create!(Book { .. })).await?;
            let same = Book::update_or_create(Book::title.eq("One"), create!(Book { copies: 2, .. })).await?;
            assert_eq!(same.id, first.id);
            assert_eq!(same.copies, 2);
            let created = Book::query()
                .create_many([Book::create().title("Two"), Book::create().title("Three")])
                .await?;
            assert_eq!(created.len(), 2);
            let inserted = Book::insert([
                row!(Book { title: "Four" }),
                row!(Book {
                    title: "Five",
                    copies: 10
                }),
            ])
            .await?;
            assert_eq!(inserted, 2);
            Ok(())
        })
        .await?;
        assert_eq!(Book::query().count().await?, 5);

        // No savepoint is available to roll back just the first row.
        // Catching the error must not allow the outer commit to keep it.
        let result = db::transaction(async |_tx| {
            let failed = Book::query()
                .create_many([Book::create().title("Six"), Book::create().title("One")])
                .await;
            assert!(failed.is_err());
            Ok(())
        })
        .await;
        assert!(result.is_err());
        assert_eq!(Book::query().count().await?, 5);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn graph_writes_follow_default_and_explicit_transactions() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    app(root.path())
        .scope(async || {
            let db = db::default_connection()?;
            db.query(
                "DEFINE TABLE reviews TYPE RELATION IN readers OUT books ENFORCED;
            CREATE readers:1; CREATE books:7",
            )
            .statement()
            .await?;
            let from = RecordId::new("readers", 1);
            let book = RecordId::new("books", 7);
            let edge = RecordId::new("reviews", laravel::str::uuid7());
            let mut tx = db.begin().await?;
            tx.relate(&from, &edge, &book, values! { stars: 3 }).await?;
            tx.rollback().await?;
            assert_eq!(db.table("reviews").count().await?, 0);
            db.transaction(async |_tx| {
                let review = db::relate(&from, &edge, &book, values! { stars: 5 }).await?;
                assert_eq!(review.try_get::<RecordId>("id")?, edge);
                Ok(())
            })
            .await?;
            let submit = || {
                db.transaction_with_attempts(5, async |tx| {
                    tx.relate(&from, &edge, &book, db::Values::new()).await?;
                    Ok(())
                })
            };
            tokio::try_join!(submit(), submit())?;
            assert_eq!(db.table("reviews").count().await?, 1);
            assert_eq!(db.table("reviews").value::<i64>("stars").await?, Some(5));
            Ok(())
        })
        .await
}

#[tokio::test]
async fn assertion_helpers_match_record_keys_optional_fields_and_exact_integers() -> laravel::Result<()> {
    use laravel::testing::InteractsWithDatabase as _;
    use serde_json::json;
    let root = tempfile::tempdir()?;
    let app = app(root.path());
    app.command("migrate").await.assert_successful();
    let book = app
        .scope(async || Book::create().title("Atlas").copies(u64::MAX).await)
        .await?;
    app.assert_model_exists(&book).await;
    app.assert_database_has(
        "books",
        json!({
            "id": book.id, "copies": u64::MAX, "note": null, "title": "Atlas"
        }),
    )
    .await;
    app.assert_database_missing("books", json!({"copies": u64::MAX - 1}))
        .await;
    app.assert_database_count("books", 1).await;
    app.scope(async || db::table("books").delete().await).await?;
    app.assert_model_missing(&book).await;
    app.assert_database_empty("books").await;
    Ok(())
}

async fn record_copy(tx: &mut db::Transaction<'_>, book_id: i64) -> laravel::Result<Option<Book>> {
    let target = RecordId::new("books", book_id);
    // RETURN AFTER omits an unset field. Select it explicitly so an
    // absent note and a misspelled column remain distinguishable.
    let book = db::query!(tx, "UPDATE ONLY {target} SET copies += 1 RETURN *, note")
        .update_returning_as::<Book>()
        .await?;
    if book.is_some() {
        db::table("stock_entries").insert(values! { book_key: book_id }).await?;
    }
    Ok(book)
}

async fn add_copy(book_id: i64) -> laravel::Result<Option<Book>> {
    db::transaction_with_attempts(3, async |tx| record_copy(tx, book_id).await).await
}

async fn stock_conflict(url: &str) -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let app = application(root.path(), url);
    crate::support::surreal_fixture(async { app.command("migrate").await })
        .await
        .assert_successful();
    app.scope(async || {
        let book = Book::create().title("Atlas").await?;
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let saved = db::transaction_with_attempts(3, async |tx| {
            let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let updated = record_copy(tx, book.id).await?;
            if attempt == 0 {
                // A second writer commits after both writes but before the first commit.
                db::default_connection()?
                    .outside_transaction()
                    .table("books")
                    .filter(col("id").eq(book.id))
                    .update(values! { title: "New Atlas" })
                    .await?;
            }
            Ok(updated)
        })
        .await?
        .unwrap();

        assert_eq!(attempts.into_inner(), 2);
        assert_eq!(saved.title, "New Atlas");
        assert_eq!(saved.copies, 1);
        assert_eq!(Book::find(book.id).await?, Some(saved));
        assert_eq!(db::table("stock_entries").pluck::<i64>("book_key").await?, [book.id]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_conflicting_stock_update_records_only_one_entry() -> laravel::Result<()> {
    stock_conflict("surreal+mem://test/main").await
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn websocket_retries_both_stock_writes_together() -> laravel::Result<()> {
    stock_conflict(crate::support::surreal_url("stock")?.as_str()).await
}

#[tokio::test]
async fn a_failed_stock_entry_rolls_back_the_native_update() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let app = app(root.path());
    app.command("migrate").await.assert_successful();
    app.scope(async || {
        assert!(add_copy(100).await?.is_none());
        assert_eq!(db::table("stock_entries").count().await?, 0);
        let book = Book::create().title("Atlas").await?;
        db::default_connection()?
            .schema()
            .alter("stock_entries", |table| {
                table.unique("book_key");
            })
            .await?;
        assert_eq!(add_copy(book.id).await?.unwrap().copies, 1);
        let error = add_copy(book.id).await.unwrap_err();
        assert!(db::is_unique_violation(&error), "{error:?}");
        assert_eq!(Book::find(book.id).await?.unwrap().copies, 1);
        assert_eq!(db::table("stock_entries").count().await?, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_migration_rolls_back_its_schema_changes_and_ledger_entry() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.path().to_str().unwrap()),
            ("APP_ENV", "testing"),
            ("DB_CONNECTION", "primary"),
            ("DATABASE_URL", "surreal+mem://test/main"),
        ]))
        .with_migrations(books())
        .with_migrations(failing())
        .create();
    app.command("migrate")
        .await
        .assert_failed()
        .assert_error_output_contains("migration stopped");
    let db = app.resolve::<DatabaseManager>().await.default_connection()?;
    assert_eq!(db.table("migrations").count().await?, 2);
    assert!(db.schema().has_table("books").await?);
    assert!(!db.schema().has_column("books", "publisher").await?);
    Ok(())
}

#[tokio::test]
async fn model_creation_and_mixed_raw_and_builder_transaction() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let app = app(root.path());
    app.command("migrate").await.assert_successful();
    app.command("migrate").await.assert_successful();
    app.scope(async || {
        assert_eq!(db::table("migrations").count().await?, 2);
        let mut book = Book::create().title("Atlas").await?;
        assert_eq!(book.copies, 0);
        assert_eq!(book.note, None);
        assert_eq!(Book::query().find(book.id).await?, Some(book.clone()));
        let saved = add_copy(book.id).await?;
        assert_eq!(saved.unwrap().copies, 1);
        book.refresh().await?;
        assert_eq!(book.copies, 1);
        assert_eq!(
            db::table("stock_entries").value::<i64>("book_key").await?,
            Some(book.id)
        );
        book.update().title("New atlas").await?;
        assert_eq!(Book::query().find(book.id).await?.unwrap().title, "New atlas");
        book.delete().await?;
        assert_eq!(db::table("books").count().await?, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refresh_isolates_parallel_applications_and_secondary_connections() -> laravel::Result<()> {
    let build = || {
        Application::configure()
            .replace_env(Env::from_iter([("APP_ENV", "testing")]))
            .with_config(|config, _| {
                config.database.default = "primary".into();
                for name in ["primary", "secondary"] {
                    // Refresh must never fall back to the remote target.
                    config
                        .database
                        .add_connection(name, ConnectionConfig::new("surreal://invalid@127.0.0.1:1/app/db"));
                }
            })
            .with_migrations(books())
            .refresh_database()
            .create()
    };
    let (one, two) = tokio::join!(async { build() }, async { build() });
    let writer = one.resolve::<DatabaseManager>().await;
    let reader = two.resolve::<DatabaseManager>().await;
    let primary = writer.default_connection()?;
    primary
        .transaction(async |_| {
            primary.table("books").insert(values! { title: "one" }).await?;
            Ok(())
        })
        .await?;
    assert_eq!(primary.table("books").count().await?, 1);
    assert_eq!(reader.default_connection()?.table("books").count().await?, 0);
    writer.connection("secondary")?.query("CREATE items:1").insert().await?;
    assert!(!reader.connection("secondary")?.schema().has_table("items").await?);
    Ok(())
}

#[tokio::test]
async fn schema_dump_excludes_rows_and_credentials_and_replays_ledger() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let original = app(root.path());
    original.command("migrate").await.assert_successful();
    let database = original.resolve::<DatabaseManager>().await.default_connection()?;
    database
        .table("books")
        .insert(values! { title: "excluded row" })
        .await?;
    let password = laravel::str::uuid7().to_string();
    database
        .query(db::AssertSqlSafe(format!(
            "DEFINE PARAM $private_value VALUE 'excluded param';
         DEFINE USER dump_reader ON DATABASE PASSWORD '{password}' ROLES VIEWER;
         DEFINE ACCESS readers ON DATABASE TYPE RECORD SIGNIN (SELECT * FROM books);
         DEFINE TABLE titles AS SELECT title FROM books PERMISSIONS NONE"
        )))
        .statement()
        .await?;
    original.command("schema:dump").await.assert_successful();
    let path = root.path().join("database/schema/primary-schema.surql");
    let dump = std::fs::read_to_string(path)?;
    assert!(dump.starts_with("-- SurrealDB compatibility 4\n"));
    assert!(!dump.contains("excluded"));
    assert!(!dump.contains(&password));
    assert!(!dump.contains("DEFINE USER"));
    assert!(!dump.contains("DEFINE ACCESS"));
    assert!(dump.contains("PERMISSIONS NONE"));
    let copy = app(root.path());
    copy.command("migrate").await.assert_successful();
    let restored = copy.resolve::<DatabaseManager>().await.default_connection()?;
    assert_eq!(restored.table("migrations").count().await?, 2);
    assert_eq!(restored.table("books").count().await?, 0);
    assert!(restored.schema().has_unique("books", ["title"]).await?);
    assert!(restored.schema().has_view("titles").await?);
    let key = restored
        .table("books")
        .insert_get_id(values! { title: "visible" }, "id")
        .await?;
    assert!(key > 0);
    assert_eq!(
        restored.table("titles").value::<String>("title").await?.as_deref(),
        Some("visible")
    );
    restored.table("books").update(values! { title: "changed" }).await?;
    assert_eq!(
        restored.table("titles").value::<String>("title").await?.as_deref(),
        Some("changed")
    );
    restored.table("books").delete().await?;
    assert_eq!(restored.table("titles").count().await?, 0);

    restored
        .query(db::AssertSqlSafe(format!(
            "DEFINE USER dump_reader ON DATABASE PASSWORD '{password}' ROLES VIEWER;
         DEFINE ACCESS readers ON DATABASE TYPE RECORD SIGNIN (SELECT * FROM books)"
        )))
        .statement()
        .await?;
    copy.command("migrate:fresh").await.assert_successful();
    assert_eq!(
        restored
            .query("RETURN (INFO FOR DB).users.dump_reader IS NOT NONE AND (INFO FOR DB).accesses.readers IS NOT NONE")
            .scalar::<bool>()
            .await?,
        Some(true)
    );
    assert_eq!(restored.table("migrations").count().await?, 2);
    Ok(())
}

#[tokio::test]
async fn schema_dump_preserves_graph_endpoints_functions_events_and_permissions() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let original = app(root.path());
    let db = original.resolve::<DatabaseManager>().await.default_connection()?;
    db.query("DEFINE TYPE availability AS 'in' | 'out';
        DEFINE FUNCTION fn::library::name($title: string) { RETURN string::uppercase($title) } SECURITY INVOKER PERMISSIONS FULL;
        DEFINE FUNCTION fn::internal() { RETURN 3 } SECURITY DEFINER PERMISSIONS NONE;
        DEFINE TABLE authors PERMISSIONS NONE;
        DEFINE TABLE works PERMISSIONS NONE;
        DEFINE TABLE wrote TYPE RELATION IN authors OUT works ENFORCED;
        DEFINE FIELD tags ON works TYPE array<string>;
        DEFINE FIELD author ON works TYPE option<record<authors>> REFERENCE ON DELETE UNSET;
        DEFINE ANALYZER words TOKENIZERS blank FILTERS lowercase;
        DEFINE INDEX by_title ON works FIELDS title FULLTEXT ANALYZER words BM25;
        DEFINE TABLE audit_log;
        DEFINE EVENT audit ON works WHEN $event = 'CREATE' THEN (CREATE audit_log SET work = $after.id);
        CREATE authors:1;
        CREATE works:1 SET title = 'private title', tags = [], author = authors:1;
        RELATE authors:1->wrote->works:1").statement().await?;

    original.command("schema:dump").await.assert_successful();
    let script = std::fs::read_to_string(root.path().join("database/schema/primary-schema.surql"))?;
    assert!(!script.contains("private title"));
    assert_eq!(script.matches("SECURITY DEFINER").count(), 1);

    let copy = app(root.path());
    copy.command("migrate --schema-only").await.assert_successful();
    let restored = copy.resolve::<DatabaseManager>().await.default_connection()?;
    assert_eq!(
        restored
            .query("RETURN fn::library::name('atlas')")
            .scalar::<String>()
            .await?
            .as_deref(),
        Some("ATLAS")
    );
    assert_eq!(
        restored
            .query("RETURN (INFO FOR DB STRUCTURE).functions[WHERE security = 'definer'].name")
            .select_as::<String>()
            .await?,
        vec!["internal"]
    );
    let tables = restored.schema().tables().await?;
    assert!(tables.iter().any(|t| t.name == "wrote" && t.relation));
    assert!(tables.iter().any(|t| t.name == "works" && !t.relation));
    let types = restored.schema().types().await?;
    assert!(
        types
            .iter()
            .any(|t| t.name == "availability" && t.kind == db::schema::TypeKind::Enum)
    );
    let fields = restored.schema().columns("works").await?;
    assert!(
        fields
            .iter()
            .any(|f| f.name == "author" && f.reference_on_delete.as_deref() == Some("UNSET"))
    );
    assert!(restored.schema().foreign_keys("works").await?.is_empty());
    assert_eq!(restored.table("audit_log").count().await?, 0);
    restored
        .query(
            "DEFINE PARAM $preserve VALUE 'kept';
        CREATE authors:1;
        CREATE works:1 SET title = 'Atlas', tags = ['new'], author = authors:1;
        RELATE authors:1->wrote->works:1",
        )
        .statement()
        .await?;
    assert_eq!(restored.table("audit_log").count().await?, 1);
    assert_eq!(
        restored
            .query("SELECT VALUE title FROM works WHERE title @@ 'atlas'")
            .scalar::<String>()
            .await?
            .as_deref(),
        Some("Atlas")
    );
    assert_eq!(
        restored
            .query("RETURN array::len(authors:1->wrote->works)")
            .scalar::<i64>()
            .await?,
        Some(1)
    );
    restored.query("DELETE authors:1").delete().await?;
    assert_eq!(
        restored.query("RETURN works:1.author IS NONE").scalar::<bool>().await?,
        Some(true)
    );
    restored
        .query("CREATE authors:1; RELATE authors:1->wrote->works:1")
        .statement()
        .await?;
    copy.command("migrate:fresh --schema-only").await.assert_successful();
    assert_eq!(
        restored.query("RETURN $preserve").scalar::<String>().await?.as_deref(),
        Some("kept")
    );
    restored
        .query("CREATE authors:1; CREATE works:1 SET tags = []")
        .statement()
        .await?;
    assert_eq!(
        restored
            .query("RETURN array::len(authors:1->wrote->works)")
            .scalar::<i64>()
            .await?,
        Some(0)
    );
    Ok(())
}

#[tokio::test]
async fn embedded_dumps_are_discovered_and_conflicting_formats_fail() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let embedded = db::schema!("tests/fixtures/schema-surrealdb");
    let file = embedded.for_connection("primary", root.path())?.unwrap();
    assert_eq!(
        file.contents(),
        include_bytes!("../fixtures/schema-surrealdb/primary-schema.surql")
    );
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.path().to_str().unwrap()),
            ("APP_ENV", "testing"),
            ("DB_CONNECTION", "primary"),
            ("DATABASE_URL", "surreal+mem://test/main"),
        ]))
        .with_schema(embedded)
        .create();
    app.command("migrate --schema-only").await.assert_successful();
    let db = app.resolve::<DatabaseManager>().await.default_connection()?;
    assert!(db.schema().has_column("publishers", "name").await?);

    let conflicting = db::SchemaDumps::__new(&[("primary-schema.surql", b""), ("primary-schema.sql", b"")]);
    assert!(conflicting.for_connection("primary", root.path()).is_err());
    let folder = root.path().join("database/schema");
    std::fs::create_dir_all(&folder)?;
    for ext in ["surql", "dump"] {
        std::fs::write(folder.join(format!("primary-schema.{ext}")), "")?;
    }
    assert!(
        db::SchemaDumps::default()
            .for_connection("primary", root.path())
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn incompatible_dumps_are_rejected_before_fresh_drops_tables() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let app = app(root.path());
    app.command("migrate").await.assert_successful();
    let db = app.resolve::<DatabaseManager>().await.default_connection()?;
    db.table("books").insert(values! { title: "untouched" }).await?;
    let folder = root.path().join("database/schema");
    std::fs::create_dir_all(&folder)?;
    for (sql, message) in [
        (
            "-- SurrealDB compatibility 3\nDEFINE TABLE other;",
            "requires SurrealDB compatibility 3",
        ),
        (
            "DEFINE PARAM $unrelated VALUE true;",
            "definitions and the migration ledger only",
        ),
        (
            "CREATE books:1 SET title = 'injected';",
            "definitions and the migration ledger only",
        ),
    ] {
        std::fs::write(folder.join("primary-schema.surql"), sql)?;
        app.command("migrate:fresh")
            .await
            .assert_failed()
            .assert_error_output_contains(message);
        assert_eq!(db.table("books").count().await?, 1);
        assert_eq!(db.table("migrations").count().await?, 2);
    }
    Ok(())
}

#[tokio::test]
async fn framework_migrations_run_on_an_empty_database() -> laravel::Result<()> {
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "testing"),
            ("DB_CONNECTION", "primary"),
            ("DATABASE_URL", "surreal+mem://test/main"),
        ]))
        .with_migrations(framework())
        .create();
    app.command("migrate").await.assert_successful();
    let db = app.resolve::<DatabaseManager>().await.default_connection()?;
    for name in ["sessions", "jobs", "cache", "failed_jobs"] {
        assert!(db.schema().has_table(name).await?, "{name}");
    }
    Ok(())
}
