//! Run the same assertions on fresh, upgraded and restored databases.

use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::testing::MakesConsoleRequests;

use super::*;

async fn install(db: &Connection, upgrade: bool) -> laravel::Result<()> {
    db.schema()
        .create_analyzer("words", "TOKENIZERS blank, class FILTERS lowercase, snowball(english)")
        .await?;
    let function = db.schema().create_function(
        "library::label",
        "$title: string",
        "RETURN string::uppercase($title);",
        "FULL",
    );
    assert!(function.to_sql()?[0].contains("SECURITY INVOKER"));
    function.await?;
    db.schema()
        .create("editions", |table| {
            table.id();
            table.string("title");
            table.string("summary");
            if !upgrade {
                table.boolean("visible").default(true);
            }
        })
        .await?;
    db.query(
        "DEFINE TABLE changes PERMISSIONS NONE;
        DEFINE FIELD code ON editions TYPE string READONLY ASSERT string::len($value) = 2;
        DEFINE FIELD label ON editions TYPE string VALUE fn::library::label($this.title)",
    )
    .statement()
    .await?;
    db.schema()
        .create_event(
            "editions",
            "track",
            "$event = 'CREATE'",
            "CREATE changes SET book = $after.id;",
        )
        .await?;
    if upgrade {
        seed(db).await?;
        db.query(
            "DEFINE FIELD visible ON editions TYPE bool DEFAULT true
             MIGRATE EXISTING ROWS AS backfill_visible USING true FALLBACK false",
        )
        .statement()
        .await?;
    }
    db.schema()
        .alter("editions", |table| {
            table.full_text("title").name("by_title").analyzer("words").online();
            table.full_text("summary").name("by_summary").language("english");
        })
        .await?;
    db.schema()
        .create_view(
            "catalog",
            "SELECT label, visible FROM editions",
            "FOR select WHERE visible",
        )
        .await?;
    if !upgrade {
        seed(db).await?;
    }
    Ok(())
}

async fn seed(db: &Connection) -> laravel::Result<()> {
    db.query("CREATE editions:100 SET title = 'Running books', summary = 'Reading', code = 'EN'")
        .statement()
        .await?;
    Ok(())
}

async fn verify(db: &Connection) -> laravel::Result<()> {
    for index in ["by_title", "by_summary"] {
        db.schema()
            .wait_for_index("editions", index, Duration::from_secs(10))
            .await?;
    }
    assert_eq!(
        db.query("RETURN search::analyze('words', 'Running BOOKS')")
            .select_as::<String>()
            .await?,
        ["run", "book"]
    );
    assert_eq!(
        db.query("RETURN (INFO FOR DB STRUCTURE).sequences[WHERE name = 'editions_id_seq'].start")
            .select_as::<String>()
            .await?,
        ["1"]
    );
    assert_eq!(
        db.query("RETURN (INFO FOR DB STRUCTURE).tables[WHERE name = 'catalog'].permissions.select")
            .select_as::<String>()
            .await?,
        ["visible"]
    );
    assert_eq!(db.table("changes").count().await?, 1);
    assert_eq!(
        db.table("catalog")
            .select(["label", "visible"])
            .get::<(String, bool)>()
            .await?,
        [("RUNNING BOOKS".into(), true)]
    );
    for (field, term) in [("title", "run"), ("summary", "read")] {
        assert_eq!(
            db.table("editions")
                .filter(db::search([field], term))
                .pluck::<i64>("id")
                .await?,
            [100]
        );
    }
    assert!(
        db.query("UPDATE editions:100 SET code = 'FR'")
            .statement()
            .await
            .is_err()
    );
    assert!(
        db.query("CREATE editions:101 SET title = 'Book', summary = 'Guide', code = 'Bad'")
            .statement()
            .await
            .is_err()
    );
    let next = db
        .table("editions")
        .insert_get_id(values! { title: "A book", summary: "Reading", code: "EN" }, "id")
        .await?;
    assert_eq!(next, 1);
    assert_eq!(db.table("changes").count().await?, 2);
    assert_eq!(db.table("catalog").count().await?, 2);
    db.table("editions")
        .filter(col("id").eq(next))
        .update(values! { title: "Revised" })
        .await?;
    assert!(db.table("catalog").filter(col("label").eq("REVISED")).exists().await?);
    db.table("editions").filter(col("id").eq(next)).delete().await?;
    assert_eq!(db.table("catalog").count().await?, 1);
    Ok(())
}

async fn parity(urls: [&str; 3]) -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let app = |url| {
        Application::configure()
            .replace_env(Env::from_iter([
                ("APP_ENV", "testing"),
                ("APP_BASE_PATH", root.path().to_str().unwrap()),
                ("DB_CONNECTION", "primary"),
                ("DATABASE_URL", url),
            ]))
            .create()
    };
    let [fresh, upgrade, copy] = urls.map(app);
    let first = fresh.resolve::<DatabaseManager>().await.default_connection()?;
    let second = upgrade.resolve::<DatabaseManager>().await.default_connection()?;
    let restored = copy.resolve::<DatabaseManager>().await.default_connection()?;
    install(&first, false).await?;
    install(&second, true).await?;
    upgrade
        .command("schema:dump --without-migration-data")
        .await
        .assert_successful();
    copy.command("migrate --schema-only").await.assert_successful();
    assert_eq!(restored.table("changes").count().await?, 0);
    seed(&restored).await?;
    for (db, url) in [first, second, restored].into_iter().zip(urls) {
        verify(&db).await?;
        if !url.starts_with("surreal+mem:") {
            let reader = auth::catalog_reader(&db, url::Url::parse(url)?).await?;
            assert_eq!(reader.table("editions").count().await?, 0);
            assert_eq!(
                reader.table("catalog").pluck::<String>("label").await?,
                ["RUNNING BOOKS"]
            );
            db.table("editions").update(values! { visible: false }).await?;
            assert_eq!(reader.table("catalog").count().await?, 0);
            assert_eq!(db.table("catalog").count().await?, 1);
            reader.close().await;
        }
        db.close().await;
    }
    Ok(())
}

#[cfg(feature = "database-surrealdb-mem")]
#[tokio::test]
async fn fresh_upgraded_and_restored_schemas_behave_alike() -> laravel::Result<()> {
    parity(["surreal+mem://test/main"; 3]).await
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn websocket_fresh_upgraded_and_restored_schemas_behave_alike() -> laravel::Result<()> {
    let urls = [
        crate::support::surreal_url("fresh")?,
        crate::support::surreal_url("upgraded")?,
        crate::support::surreal_url("restored")?,
    ];
    crate::support::surreal_fixture(parity(urls.each_ref().map(url::Url::as_str))).await
}

#[cfg(feature = "database-surrealdb-mem")]
#[tokio::test]
async fn schema_helpers_validate_permissions_and_wait_outside_transactions() -> laravel::Result<()> {
    let db = connect(ConnectionConfig::new("surreal+mem://test/main").max_connections(1))?;
    for missing in ["", "  ", "/* deliberately empty */"] {
        assert!(
            db.schema()
                .create_view("catalog", "SELECT * FROM editions", missing)
                .to_sql()
                .is_err()
        );
    }
    assert!(
        db.schema()
            .create_view("catalog", "SELECT * FROM editions; DELETE editions", "NONE")
            .to_sql()
            .is_err()
    );
    assert!(
        db.schema()
            .create_function("fn::bad", "", "RETURN 1", "NONE")
            .to_sql()
            .is_err()
    );
    assert!(
        db.schema()
            .create_event("missing", "track", "true", "RETURN 1")
            .await
            .is_err()
    );
    assert!(!db.schema().has_table("missing").await?);
    db.schema()
        .create("volumes", |table| {
            table.string("title").unique();
        })
        .await?;
    let mut tx = db.begin().await?;
    assert!(
        tx.schema()
            .rebuild_index_online("volumes", "volumes_title_unique")
            .await
            .is_err()
    );
    assert!(
        tx.schema()
            .wait_for_index("volumes", "volumes_title_unique", Duration::from_secs(5))
            .await
            .is_err()
    );
    let err = db
        .schema()
        .wait_for_index("volumes", "volumes_title_unique", Duration::from_millis(25))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("timed out waiting"), "{err:?}");
    tx.rollback().await?;
    db.schema()
        .wait_for_index("volumes", "volumes_title_unique", Duration::from_secs(5))
        .await
}

async fn references(db: &Connection, interactive: bool) -> laravel::Result<()> {
    use laravel::db::schema::ReferenceAction;

    assert!(
        db.schema()
            .create("links", |table| {
                table
                    .record("book", "books")
                    .reference_on_delete(ReferenceAction::Unset);
            })
            .await
            .is_err()
    );
    assert!(
        db.schema()
            .create("links", |table| {
                table.string("title").reference_on_delete(ReferenceAction::Reject);
            })
            .await
            .is_err()
    );
    assert!(!db.schema().has_table("links").await?);

    db.schema()
        .create("links", |table| {
            table
                .record("book", "books")
                .reference_on_delete(ReferenceAction::Reject);
            table
                .record("reader", "readers")
                .nullable()
                .reference_on_delete(ReferenceAction::Unset);
            table.any_record("source").reference_on_delete(ReferenceAction::Cascade);
        })
        .await?;

    let fields = db.schema().columns("links").await?;
    for (name, action) in [("book", "REJECT"), ("reader", "UNSET"), ("source", "CASCADE")] {
        let field = fields.iter().find(|field| field.name == name).unwrap();
        assert_eq!(field.reference_on_delete.as_deref(), Some(action));
    }

    let book = RecordId::new("books", 1);
    let reader = RecordId::new("readers", 1);
    let source = RecordId::new("editions", 1);
    let links = db.table("links");

    // A record link checks the table when written, even if the record doesn't exist yet...
    assert!(links.insert(values! { book: &reader, source: &source }).await.is_err());
    links
        .insert(values! { book: &book, reader: &reader, source: &source })
        .await?;
    db.query("CREATE books:1; CREATE books:2; CREATE books:3; CREATE readers:1; CREATE editions:1")
        .statement()
        .await?;
    let error = db.table("books").filter(col("id").eq(1)).delete().await.unwrap_err();
    assert!(db::is_foreign_key_violation(&error));
    assert_eq!(db.table("readers").delete().await?, 1);
    assert_eq!(links.count().await?, 1);
    assert_eq!(links.value::<RecordId>("source").await?, Some(source));
    assert_eq!(
        db.query("SELECT VALUE reader IS NONE FROM links")
            .select_as::<bool>()
            .await?,
        [true]
    );

    if interactive {
        // Only the winning transaction's link should prevent deletion...
        let mut first = db.begin().await?;
        let mut second = db.begin().await?;
        first.query("UPDATE links SET book = books:2").update().await?;
        second.query("UPDATE links SET book = books:3").update().await?;
        first.commit().await?;
        assert!(second.commit().await.is_err());
        assert_eq!(links.value::<RecordId>("book").await?, Some(RecordId::new("books", 2)));
        assert_eq!(db.table("books").filter(col("id").is_in([1, 3])).delete().await?, 2);
        let error = db.table("books").delete().await.unwrap_err();
        assert!(db::is_foreign_key_violation(&error));
    }
    assert_eq!(db.table("editions").delete().await?, 1);
    assert_eq!(links.count().await?, 0);
    assert_eq!(db.table("books").delete().await?, if interactive { 1 } else { 3 });
    Ok(())
}

#[cfg(feature = "database-surrealdb-mem")]
#[tokio::test]
async fn record_references_track_committed_links() -> laravel::Result<()> {
    let db = connect(ConnectionConfig::new("surreal+mem://test/main"))?;
    references(&db, true).await
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn record_references_over_rpc() -> laravel::Result<()> {
    for scheme in ["surreal+ws", "surreal+http"] {
        let mut url = crate::support::surreal_url("references")?;
        url.set_scheme(scheme).unwrap();
        let db = connect(ConnectionConfig::new(url.to_string()))?;
        references(&db, scheme == "surreal+ws").await?;
        db.close().await;
    }
    Ok(())
}

#[cfg(feature = "database-surrealdb-mem")]
#[tokio::test]
async fn dropping_columns_removes_their_values_and_dependent_indexes() -> laravel::Result<()> {
    drop_columns(&connect(ConnectionConfig::new("surreal+mem://test/drafts"))?).await
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn dropping_columns_and_indexes_over_rpc() -> laravel::Result<()> {
    for scheme in ["surreal+ws", "surreal+http"] {
        let mut url = crate::support::surreal_url("drafts")?;
        url.set_scheme(scheme).unwrap();
        let db = connect(ConnectionConfig::new(url.to_string()))?;
        crate::support::surreal_fixture(drop_columns(&db)).await?;
    }
    Ok(())
}

async fn drop_columns(db: &Connection) -> laravel::Result<()> {
    db.schema()
        .create("drafts", |table| {
            table.id();
            table.string("name").unique();
            table.integer("number").index();
            table.index(["number", "name"]);
        })
        .await?;
    db.table("drafts")
        .insert([values! { name: "One", number: 1 }, values! { name: "Two", number: 2 }])
        .await?;
    assert!(
        db.schema()
            .alter("drafts", |table| table.rename_column("name", "title"))
            .await
            .is_err()
    );
    assert!(db.schema().rename("drafts", "posts").await.is_err());

    // Copy the values before dropping the old field and its indexes...
    db.schema()
        .alter("drafts", |table| {
            table.string("title").nullable();
        })
        .await?;
    db.query("UPDATE drafts SET title = name").statement().await?;
    db.schema()
        .alter("drafts", |table| {
            table.drop_column("name");
        })
        .await?;
    assert!(!db.schema().has_column("drafts", "name").await?);
    assert!(db.schema().has_index("drafts", ["number"]).await?);
    assert!(!db.schema().has_index("drafts", ["name"]).await?);
    assert!(!db.schema().has_index("drafts", ["number", "name"]).await?);
    assert_eq!(
        db.query("SELECT title, name IS NONE AS missing FROM drafts ORDER BY title")
            .select_as::<(String, bool)>()
            .await?,
        [("One".into(), true), ("Two".into(), true)]
    );

    db.schema().drop("drafts").await?;
    assert!(!db.schema().has_table("drafts").await?);
    db.schema()
        .create("drafts", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    assert_eq!(db.table("drafts").count().await?, 0);
    assert_eq!(
        db.table("drafts").insert_get_id(values! { name: "New" }, "id").await?,
        1
    );

    db.query(
        "DEFINE TABLE notes SCHEMALESS;
              DEFINE FIELD label ON notes TYPE string;
              CREATE notes:1 SET label = 'Keep'",
    )
    .statement()
    .await?;
    assert!(
        db.schema()
            .alter("notes", |table| {
                table.drop_column("label");
            })
            .await
            .is_err()
    );
    assert!(db.schema().has_column("notes", "label").await?);
    assert_eq!(
        db.table("notes").value::<String>("label").await?.as_deref(),
        Some("Keep")
    );
    Ok(())
}

#[cfg(feature = "database-surrealdb-mem")]
#[tokio::test]
async fn dropping_a_column_never_silently_leaves_its_values_on_older_databases() -> laravel::Result<()> {
    let db = connect(ConnectionConfig::new("surreal+mem://test/legacy"))?;
    db.query("DEFINE DATABASE IF NOT EXISTS legacy; ALTER DATABASE legacy COMPATIBILITY 3")
        .statement()
        .await?;
    db.schema()
        .create("books", |table| {
            table.string("title").index();
        })
        .await?;
    db.table("books").insert(values! { title: "A book" }).await?;
    let result = db
        .schema()
        .alter("books", |table| {
            table.drop_column("title");
        })
        .await;
    assert!(result.is_err());
    assert_eq!(
        db.query("RETURN (INFO FOR DB).compatibility").scalar::<i64>().await?,
        Some(3)
    );
    assert!(db.schema().has_index("books", ["title"]).await?);
    assert_eq!(
        db.table("books").value::<String>("title").await?.as_deref(),
        Some("A book")
    );
    Ok(())
}
