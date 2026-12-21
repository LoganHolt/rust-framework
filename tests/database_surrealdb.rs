//! Integration tests for the native SDK. No running service is required for embedded tests.

#[cfg(feature = "database-surrealdb-mem")]
pub(super) mod application;
mod auth;
mod edges;
#[cfg(feature = "database-surrealdb-mem")]
mod existing_schemas;
mod maintenance;
#[cfg(feature = "database-surrealdb-mem")]
mod memory;
mod plans;
mod pool;
mod schema;
#[cfg(feature = "search")]
mod search;
mod server;
mod values;

use laravel::config::database::{ConnectionConfig, Database, SurrealOptions};
use laravel::db::{self, Connection, DatabaseManager, Driver, RecordId, col, values};

fn connect(config: ConnectionConfig) -> laravel::Result<Connection> {
    DatabaseManager::new(&Database::default(), std::env::temp_dir()).connect(config)
}

#[test]
fn native_ids_preserve_type_table_and_serialization() -> laravel::Result<()> {
    let uuid = laravel::str::uuid7();
    let id = RecordId::new("books", uuid);
    assert_ne!(id, RecordId::new("books", uuid.to_string()));
    assert_ne!(id, RecordId::new("other", uuid));
    assert_eq!(serde_json::from_str::<RecordId>(&serde_json::to_string(&id)?)?, id);
    let db = connect(ConnectionConfig::new("surreal://dev@localhost/library/main"))?;
    assert_eq!(db.driver(), Driver::SurrealDb);
    let sql = db
        .table("books")
        .filter(col("id").eq(&id))
        .filter(col("title").eq("input"))
        .to_sql()?;
    assert_eq!(
        sql.text(),
        "SELECT * FROM `books` WHERE (`id` = $_p1) AND (`title` = $_p2)"
    );
    assert_eq!(sql.bindings(), &[id.into(), "input".into()]);
    assert!(db.table("books").filter(col("id").eq(u64::MAX)).to_sql().is_err());
    assert!(
        db.table("books")
            .filter(col("id").eq(RecordId::new("other", 1)))
            .to_sql()
            .is_err()
    );
    assert!(db.table("schema.books").to_sql().is_err());
    assert!(db.table("books").skip_locked().to_sql().is_err());
    assert!(db.table("books").shared_lock().to_sql().is_err());
    Ok(())
}

#[cfg(feature = "database-sqlite")]
#[tokio::test]
async fn sql_connections_reject_graph_operations_before_sending_them() -> laravel::Result<()> {
    let db = connect(ConnectionConfig::new("sqlite::memory:"))?;
    let id = RecordId::new("readers", 1);
    let edge = RecordId::new("follows", 1);
    assert!(db.query("SELECT $id").bind_named("id", 1).select().await.is_err());
    assert!(db.query("SELECT ?").bind(vec![id.clone()]).select().await.is_err());
    let err = db.relate(&id, &edge, &id, db::Values::new()).await.unwrap_err();
    assert!(err.to_string().contains("SurrealDB connection"));
    assert!(
        db.schema()
            .create("follows", |table| {
                table.relation("readers", "readers");
                table.integer("weight");
            })
            .to_sql()
            .is_err()
    );
    assert!(
        db.schema()
            .create("shelves", |table| {
                table.record("owner", "readers");
            })
            .to_sql()
            .is_err()
    );
    Ok(())
}

#[cfg(not(feature = "database-surrealdb-mem"))]
#[tokio::test]
async fn refresh_requires_the_memory_engine_before_opening_a_remote_connection() {
    let app = laravel::Application::configure()
        .replace_env(laravel::config::Env::from_iter([("APP_ENV", "testing")]))
        .with_config(|config, _| {
            config.database.default = "app".into();
            let remote = ConnectionConfig::new("surreal://dev@127.0.0.1:1/app/db")
                .password_provider(|_| async { panic!("refresh must never open the configured database") });
            config.database.add_connection("app", remote);
        })
        .refresh_database()
        .create();

    let error = app.boot().await.unwrap_err();
    assert!(format!("{error:?}").contains("database-surrealdb-mem"), "{error:?}");
}

#[tokio::test]
async fn rejects_invalid_options_without_displaying_credentials() -> laravel::Result<()> {
    for url in [
        "surreal://a:secret-value@localhost/ns",
        "surreal://a:secret-value@localhost/ns/../other/db",
        "surreal://a:secret-value@localhost/ns/%2e/db",
        "surreal://a:secret-value@localhost/ns/db%GG",
        "surreal://a:secret-value@localhost/ns/db?auth_level=namespace&auth_level=database",
        "surreal+wss://localhost/ns/db?auth_level=token&token=secret-value%ff",
        "surreal+ws://a:secret-value@localhost/ns/db?sslmode=verify-full",
        "surreal+mem://a:secret-value@ns/db",
        "surreal+mem://ns/db?path=secret-value",
        "surreal+kv://ns/db?unknown=secret-value",
        "surreal+wss://localhost/ns/db?token=secret-value&auth_level=database",
        "surreal+wss://localhost/ns/db?key=secret-value",
        "surreal+wss://localhost/ns/db?access=&key=secret-value",
        "surreal+wss://localhost/ns/db?access=secret-value&key=",
        "surreal+wss://localhost/ns/db?access=books&key=secret-value&auth_level=none",
        "surreal+wss://localhost/ns/db?access=books&key=secret-value&auth_level=token",
        "surreal+wss://localhost/ns/db?access=books&token=secret-value",
        "surreal+wss://user:secret-value@localhost/ns/db?access=books",
        "surreal+mem://ns/db?access=books&key=secret-value",
        "surreal://a:secret-value@localhost/ns/db?auth_level=none",
    ] {
        let db = connect(ConnectionConfig::new(url))?;
        let error = db.query("RETURN true").select().await.unwrap_err();
        assert!(!format!("{error:?}").contains("secret-value"));
    }
    let typed = SurrealOptions::new()
        .namespace("test")
        .database("test")
        .token("secret-value");
    assert!(!format!("{typed:?}").contains("secret-value"));
    Ok(())
}

async fn native_mutations(db: &Connection) -> laravel::Result<()> {
    let id = RecordId::new("stock", laravel::str::uuid7());
    let options = db::Value::json(serde_json::json!([{"format": "audio"}, {"format":"print"}]));
    db::query!(
        db,
        "UPSERT {id} CONTENT {{ title: 'Blue', note: 'old', label: 'old', copies: 1, options: {options} }}"
    )
    .statement()
    .await?;
    let missing: Option<String> = None;
    let null = db::Value::json(serde_json::Value::Null);
    assert_eq!(
        db::query!(db, "UPDATE {id} MERGE {{ note: {missing}, label: {null} }}")
            .update()
            .await?,
        1
    );
    let states = db::query!(
        db,
        "SELECT title, note IS NONE AS absent, label IS NULL AS explicit FROM ONLY {id}"
    )
    .select_one_as::<(String, bool, bool)>()
    .await?
    .unwrap();
    assert_eq!(states, ("Blue".into(), true, true));

    db::query!(
        db,
        "UPDATE {id} PATCH [{{ op: 'replace', path: '/options/0/format', value: 'paper' }}];
        UPDATE {id} UNSET label"
    )
    .statement()
    .await?;
    let formats = db::query!(db, "SELECT VALUE options FROM ONLY {id}")
        .scalar::<serde_json::Value>()
        .await?;
    assert_eq!(
        formats,
        Some(serde_json::json!([{"format": "paper"}, {"format":"print"}]))
    );
    let quantity = 3_i64;
    let failed = db::query!(
        db,
        "BEGIN TRANSACTION;
        IF (SELECT VALUE copies FROM ONLY {id}) < {quantity} {{ THROW 'insufficient stock' }};
        UPDATE {id} SET copies -= {quantity};
        COMMIT TRANSACTION"
    )
    .statement()
    .await
    .unwrap_err();
    assert!(failed.to_string().contains("insufficient stock"), "{failed:?}");
    assert_eq!(
        db::query!(db, "SELECT VALUE copies FROM ONLY {id}")
            .scalar::<i64>()
            .await?,
        Some(1)
    );
    db::query!(db, "UPDATE {id} SET copies += {quantity}")
        .statement()
        .await?;
    assert_eq!(
        db::query!(db, "UPDATE {id} SET copies -= 1 WHERE copies >= 1 RETURN VALUE copies")
            .scalar::<i64>()
            .await?,
        Some(3)
    );

    let longitude = -0.1_f64;
    let distance = db::query!(
        db,
        "RETURN geo::distance(type::point([{longitude}, 51.5]), type::point([{longitude}, 52.5]))"
    )
    .scalar::<f64>()
    .await?
    .unwrap();
    assert!((distance - 111_195.0).abs() < 1.0);
    Ok(())
}

async fn constraint_errors(db: &Connection) -> laravel::Result<()> {
    use db::ErrorKind::{CheckViolation, ForeignKeyViolation, NotNullViolation, Other};

    db.query(
        "DEFINE TABLE editions SCHEMAFULL;
         DEFINE FIELD title ON editions TYPE string;
         DEFINE FIELD copies ON editions TYPE int DEFAULT 0 ASSERT $value >= 0;
         DEFINE FIELD sizes ON editions TYPE option<array<int>>;
         DEFINE FIELD note ON editions TYPE any ASSERT $value != NONE AND $value != NULL;
         CREATE editions:original SET title = 'Atlas';
         DEFINE TABLE loans;
         DEFINE FIELD edition ON loans TYPE record<editions> REFERENCE ON DELETE CASCADE;
         CREATE loans:one SET edition = editions:original;
         DEFINE TABLE holds;
         DEFINE FIELD loan ON holds TYPE record<loans> REFERENCE ON DELETE REJECT;
         CREATE holds:one SET loan = loans:one",
    )
    .statement()
    .await?;

    for (query, expected) in [
        (
            "CREATE editions:private SET title = 'Atlas', copies = -123456",
            CheckViolation,
        ),
        ("CREATE editions:private", NotNullViolation),
        ("CREATE editions:private SET title = NONE", NotNullViolation),
        ("CREATE editions:private SET title = NULL", NotNullViolation),
        (
            "CREATE editions:private SET title = 'Atlas', note = NULL",
            NotNullViolation,
        ),
        ("DELETE loans:one", ForeignKeyViolation),
        ("DELETE editions:original", ForeignKeyViolation),
        ("CREATE editions:private SET title = 'Atlas', copies = 'NONE'", Other),
        ("CREATE editions:private SET title = 'Atlas', sizes = [1, NULL]", Other),
        (
            "THROW 'Found 1 for field `n`, with record `t:1`, but field must conform to: false'",
            Other,
        ),
    ] {
        let error = db.query(query).statement().await.unwrap_err();
        let server = error
            .downcast_ref::<db::DatabaseError>()
            .and_then(db::DatabaseError::as_server_error)
            .unwrap();
        assert_eq!(server.kind, expected, "{query}");
        assert_eq!(db::is_check_violation(&error), expected == CheckViolation);
        assert_eq!(db::is_foreign_key_violation(&error), expected == ForeignKeyViolation);
        for value in ["private", "123456", "loans:one", "editions:original", "holds:one"] {
            assert!(!format!("{error:?}").contains(value));
        }
    }
    assert_eq!(db.table("editions").count().await?, 1);
    Ok(())
}

async fn redacted_errors(db: &Connection) -> laravel::Result<()> {
    use futures_util::TryStreamExt as _;

    constraint_errors(db).await?;
    db.schema()
        .create("books", |table| {
            table.id();
            table.string("title").unique();
            table.big_integer("copies").unsigned().default(0_i64);
        })
        .await?;
    let sensitive = "confidential_book_title";
    db::query!(db, "CREATE books SET title = {sensitive}")
        .statement()
        .await?;
    let duplicate = db::query!(db, "CREATE books SET title = {sensitive}")
        .statement()
        .await
        .unwrap_err();
    assert!(db::is_unique_violation(&duplicate));
    let invalid = db
        .query("SELECT FROM 'confidential_book_title'")
        .select()
        .await
        .unwrap_err();
    let validation = db::query!(db, "CREATE books SET title = {sensitive}, copies = {sensitive}")
        .statement()
        .await
        .unwrap_err();
    for error in [duplicate, invalid, validation] {
        assert!(!format!("{error:?}").contains(sensitive));
    }

    let batch = "LET $title = 'confidential_book_title';
                 FOR $session IN [] { LET $copy = $session };
                 SELECT * FROM books";
    for error in [
        db.query(batch).select_result_sets().await.unwrap_err(),
        db.query(batch).cursor().try_collect::<Vec<_>>().await.unwrap_err(),
    ] {
        let message = error.to_string();
        assert!(message.contains("reserves `$session`"), "{error:?}");
        assert!(message.contains("statement 2"), "{error:?}");
        assert!(!format!("{error:?}").contains(sensitive));
    }
    Ok(())
}

async fn cursor_results(db: &Connection) -> laravel::Result<()> {
    use futures_util::TryStreamExt as _;

    db.query("CREATE pages:1 SET numbers = [3, 4]").statement().await?;
    for sql in [
        "SELECT VALUE numbers FROM ONLY pages:1",
        "SELECT VALUE numbers FROM pages:1",
        "SELECT * FROM ONLY pages:2",
        "LET $value = 17; RETURN $value",
        "RETURN [3, 4]",
        "RETURN NONE",
        "SELECT VALUE NONE FROM [1]",
    ] {
        let rows = db.query(sql).select().await?;
        let streamed = db.query(sql).cursor().try_collect::<Vec<_>>().await?;
        assert_eq!(streamed.len(), rows.len(), "{sql}");
        for (row, streamed) in rows.iter().zip(streamed) {
            assert_eq!(
                streamed.try_get::<Option<serde_json::Value>>(0)?,
                row.try_get::<Option<serde_json::Value>>(0)?,
                "{sql}"
            );
        }
    }
    let failure = db
        .query("BEGIN; CREATE pages:2; THROW 'failed page'; COMMIT; SELECT * FROM pages")
        .cursor()
        .try_collect::<Vec<_>>()
        .await
        .unwrap_err();
    assert!(failure.to_string().contains("failed page"), "{failure:?}");
    assert_eq!(db.table("pages").count().await?, 1);
    Ok(())
}

async fn graph_edges(db: &Connection) -> laravel::Result<()> {
    db.query("CREATE readers:1 SET name = 'Alex'; CREATE readers:2 SET name = 'Pip'")
        .statement()
        .await?;
    db.schema()
        .create("follows", |table| {
            table.relation("readers", "readers");
            table.big_integer("weight");
        })
        .await?;
    assert!(
        db.schema()
            .tables()
            .await?
            .iter()
            .any(|table| table.name == "follows" && table.relation)
    );
    db.schema()
        .create("shelves", |table| {
            table.record("owner", "readers").nullable();
        })
        .await?;
    // A typed record link restricts the table but does not require a row.
    let missing = RecordId::new("readers", 42);
    db.table("shelves").insert(values! { owner: &missing }).await?;
    assert_eq!(db.table("shelves").value::<RecordId>("owner").await?, Some(missing));
    assert!(
        db.table("shelves")
            .insert(values! { owner: RecordId::new("books", 42) })
            .await
            .is_err()
    );
    let source = RecordId::new("readers", 1);
    let target = RecordId::new("readers", 2);
    let edge = RecordId::new("follows", "pair");
    let weight = 4;
    let link = async || {
        db::query!(
            db,
            "RELATE {source}->({edge})->{target} SET weight = {weight} RETURN AFTER"
        )
        .insert_returning()
        .await
    };
    let row = db.relate(&source, &edge, &target, values! { weight: weight }).await?;
    assert_eq!(row.try_get::<RecordId>("id")?, edge);
    assert_eq!(row.try_get::<RecordId>("in")?, source);
    assert_eq!(row.try_get::<RecordId>("out")?, target);
    assert_eq!(row.try_get::<i64>("weight")?, 4);
    assert!(
        db.relate(&source, &edge, &target, values! { "out": &source })
            .await
            .is_err()
    );
    assert!(
        db.relate(&target, &edge, &source, values! { weight: 10 })
            .await
            .is_err()
    );
    assert_eq!(
        db.relate(&source, &edge, &target, values! { weight: 7 })
            .await?
            .try_get::<i64>("weight")?,
        7
    );
    // Repeating a native RELATE against the same deterministic edge
    // updates the attributes without creating a second edge.
    link().await?;
    assert_eq!(db.table("follows").count().await?, 1);

    assert_eq!(db.table("follows").value::<i64>("weight").await?, Some(4));
    let names = db::query!(db, "SELECT ->follows->readers.name AS names FROM ONLY {source}")
        .scalar::<serde_json::Value>()
        .await?;
    assert_eq!(names, Some(serde_json::json!(["Pip"])));
    let edge_row = db::query!(db, "SELECT * FROM ONLY {edge} FETCH in, out")
        .select_one()
        .await?
        .unwrap();
    assert_eq!(edge_row.try_get::<serde_json::Value>("in")?["name"], "Alex");
    assert_eq!(edge_row.try_get::<serde_json::Value>("out")?["name"], "Pip");
    assert_eq!(db::query!(db, "DELETE {source}").delete().await?, 1);
    assert_eq!(db.table("follows").count().await?, 0);
    assert!(link().await.is_err(), "ENFORCED rejects a missing endpoint");
    Ok(())
}

async fn indexed_neighbors(db: &Connection, index: &str) -> laravel::Result<()> {
    db.schema()
        .create("docs", |table| {
            table.boolean("published");
            table.string("title").full_text();
            table.string("body").full_text();
            table.vector("embedding", 2);
            table.vector_index("embedding").name("neighbors").algorithm(index);
        })
        .await?;
    let meta = db
        .query("RETURN (INFO FOR TABLE docs STRUCTURE).indexes[WHERE name = 'neighbors'][0].index")
        .scalar::<String>()
        .await?
        .unwrap();
    assert!(meta.starts_with(index), "{meta}");
    assert!(meta.contains("DIMENSION 2 DIST COSINE TYPE F32"), "{meta}");
    db.query(
        "CREATE docs:1 SET published = true, title = 'Rust', body = 'Examples', embedding = [1,0.2];
         CREATE docs:2 SET published = true, title = 'Guide', body = 'Rust book', embedding = [1,0.1];
         CREATE docs:3 SET published = false, title = 'Rust', body = 'Rust guide', embedding = [1,0]",
    )
    .statement()
    .await?;
    let query: db::Vector = vec![1.0_f32, 0.0].into();
    let term = "rust";
    let title = db::search(["title"], term);
    let body = db::search(["body"], term);
    let scores = db
        .table("docs")
        .select([
            body.relevance().alias("body_score"),
            title.relevance().alias("title_score"),
        ])
        .filter(col("published").eq(true))
        .filter(db::any([title, body]))
        .order_by("id")
        .get::<(f64, f64)>()
        .await?;
    assert_eq!(scores.len(), 2);
    assert!(scores[0].0 == 0.0 && scores[0].1 > 0.0, "{scores:?}");
    assert!(scores[1].0 > 0.0 && scores[1].1 == 0.0, "{scores:?}");
    let combined = db::search(["title", "body"], term);
    let combined_scores = db
        .table("docs")
        .select([combined.relevance().alias("score")])
        .filter(col("published").eq(true))
        .filter(combined)
        .order_by("id")
        .get::<f64>()
        .await?;
    assert_eq!(combined_scores, [scores[0].1, scores[1].0]);

    let hit = db::query!(
        db,
        "SELECT search::highlight('<b>', '</b>', 0) AS hit FROM docs WHERE published AND title @0@ {term}"
    )
    .scalar::<String>()
    .await?;
    assert_eq!(hit.as_deref(), Some("<b>Rust</b>"));
    let exact = db::query!(
        db,
        "SELECT id, vector::distance::cosine(embedding, {query}) AS distance
        FROM docs WHERE published ORDER BY distance, id LIMIT 2"
    )
    .select_as::<(RecordId, f64)>()
    .await?;
    let indexed = db::query!(
        db,
        "SELECT id, vector::distance::knn() AS distance
        FROM docs WHERE published AND embedding <|2,50|> {query} ORDER BY distance, id"
    )
    .select_as::<(RecordId, f64)>()
    .await?;
    assert_eq!(indexed.len(), 2, "{index}");
    assert_eq!(exact.len(), indexed.len());
    for ((id, distance), (expected, score)) in indexed.iter().zip(exact) {
        assert_eq!(id, &expected);
        assert!((distance - score).abs() < 1e-5);
    }

    let ranked = db::query!(
        db,
        "LET $text = SELECT id, search::score(0) AS score FROM docs
        WHERE published AND title @0@ {term} ORDER BY score DESC, id;
     LET $nearest = SELECT id, vector::distance::knn() AS distance FROM docs
        WHERE published AND embedding <|2,50|> {query} ORDER BY distance, id;
     RETURN search::rrf([$text, $nearest], 10, 60)"
    )
    .select()
    .await?;
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0].try_get::<RecordId>("id")?, RecordId::new("docs", 1));
    assert_eq!(ranked[1].try_get::<RecordId>("id")?, RecordId::new("docs", 2));
    assert!(ranked[0].try_get::<f64>("rrf_score")? > ranked[1].try_get::<f64>("rrf_score")?);
    Ok(())
}

async fn scoped_writes(db: &Connection) -> laravel::Result<()> {
    // The pool has just one slot. None of the first borrower's local state
    // should be visible to the next request on the same session.
    db.query("LET $shelf = 7; RETURN $shelf").statement().await?;
    assert_eq!(db.query("RETURN $shelf IS NONE").scalar::<bool>().await?, Some(true));
    assert!(
        db.query("RETURN 1; /* next */ USE NS other DB other")
            .statement()
            .await
            .is_err()
    );
    assert!(db.query("OPTION IMPORT").statement().await.is_err());

    db.query(
        "DEFINE TABLE listings;
        DEFINE INDEX by_branch ON listings FIELDS branch, number UNIQUE;
        DEFINE INDEX by_barcode ON listings FIELDS barcode UNIQUE",
    )
    .statement()
    .await?;
    let items = db.table("listings");
    let listing = |branch: i64, number: i64, code: &str, copies: i64| {
        values! { branch: branch, number: number, barcode: code.to_owned(), copies: copies }
    };
    let keys = ["branch", "number"];
    assert_eq!(items.upsert(listing(1, 7, "A", 1), keys, ["copies"]).await?, 1);
    assert_eq!(items.upsert(listing(1, 7, "B", 2), keys, ["copies"]).await?, 1);
    // A conflict on the other unique index must not update the wrong
    // branch. The earlier row in the same statement must roll back too.
    let error = items
        .upsert([listing(1, 8, "C", 3), listing(2, 7, "A", 4)], keys, ["copies"])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("outside the requested key"), "{error:?}");
    assert_eq!(items.count().await?, 1);
    assert_eq!(items.value::<i64>("copies").await?, Some(2));
    assert_eq!(
        items
            .insert_or_ignore([listing(1, 7, "A", 4), listing(1, 8, "B", 5), listing(1, 8, "B", 5)])
            .await?,
        1
    );
    assert_eq!(items.order_by("number").pluck::<i64>("copies").await?, [2, 5]);
    Ok(())
}

async fn online_indexes(db: &Connection) -> laravel::Result<()> {
    db.query(
        "DEFINE TABLE volumes; CREATE volumes:1 SET title = 'Atlas', shelf = 1;
        CREATE volumes:2 SET title = 'Atlas', shelf = 1",
    )
    .statement()
    .await?;
    let change = db.schema().alter("volumes", |table| {
        table.index("shelf").name("by_shelf").online();
    });
    assert!(change.to_sql()?.last().unwrap().ends_with(" CONCURRENTLY"));
    change.await?;
    assert!(db.schema().has_index("volumes", "by_shelf").await?);

    let error = db
        .schema()
        .alter("volumes", |table| {
            table.unique("title").name("by_title").online();
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("by_title"), "{error:?}");
    assert!(!format!("{error:?}").contains("Atlas"));
    // A failed unique build blocks updates that it cannot validate. Repair
    // the duplicate, rebuild, and verify both the lookup plan and new writes.
    db.query("DELETE volumes:2").statement().await?;
    db.schema().rebuild_index("volumes", "by_title").await?;
    db.query("CREATE volumes:2 SET title = 'Ocean'").statement().await?;
    db.schema().rebuild_index_online("volumes", "by_title").await?;
    let missing = db
        .schema()
        .wait_for_index("volumes", "missing", std::time::Duration::from_secs(3))
        .await
        .unwrap_err();
    assert!(missing.to_string().contains("missing SurrealDB index"), "{missing:?}");
    for sql in [
        "SELECT VALUE id FROM volumes WITH INDEX by_title WHERE title = 'Ocean'",
        "SELECT VALUE id FROM volumes WITH NOINDEX WHERE title = 'Ocean'",
    ] {
        assert_eq!(
            db.query(sql).select_as::<RecordId>().await?,
            [RecordId::new("volumes", 2)]
        );
    }
    assert!(
        db.query("CREATE volumes:3 SET title = 'Ocean'")
            .statement()
            .await
            .is_err()
    );
    assert!(
        db.schema()
            .alter("volumes", |table| {
                table.full_text(["title", "shelf"]);
            })
            .to_sql()
            .is_err()
    );
    Ok(())
}

async fn transaction_modes(db: &Connection) -> laravel::Result<()> {
    db.query("BEGIN TRANSACTION ISOLATION LEVEL SERIALIZABLE; CREATE counters:1 SET n = 7; COMMIT")
        .statement()
        .await?;
    let slots = db
        .query(
            "BEGIN TRANSACTION READ ONLY MAX STALENESS 1s;
        SELECT VALUE n FROM ONLY counters:1; COMMIT",
        )
        .select_result_sets()
        .await?;
    assert_eq!(slots.len(), 3);
    assert_eq!(slots[1].rows[0].try_get::<i64>(0)?, 7);
    assert!(
        db.query("BEGIN TRANSACTION READ ONLY; DELETE counters:1; COMMIT")
            .statement()
            .await
            .is_err()
    );
    assert_eq!(db.table("counters").count().await?, 1);
    Ok(())
}

async fn migrate_existing_rows(db: &Connection) -> laravel::Result<()> {
    db.query(
        "DEFINE TABLE editions SCHEMAFULL;
        DEFINE FIELD copies ON editions TYPE string;
        CREATE editions:1 SET copies = '42';
        CREATE editions:2 SET copies = 'invalid'",
    )
    .statement()
    .await?;
    assert!(
        db.query("DEFINE FIELD visibility ON editions TYPE string DEFAULT 'PUBLIC'")
            .statement()
            .await
            .is_err()
    );
    db.query(
        "DEFINE FIELD visibility ON editions TYPE string DEFAULT 'PUBLIC'
        MIGRATE EXISTING ROWS AS backfill_visibility USING 'PUBLIC' FALLBACK 'PUBLIC'",
    )
    .statement()
    .await?;
    for _ in 0..2 {
        db.query(
            "DEFINE FIELD OVERWRITE copies ON editions TYPE int
            MIGRATE EXISTING ROWS AS copies_to_int USING <int>$value FALLBACK 0",
        )
        .statement()
        .await?;
        assert_eq!(
            db.query("SELECT copies, visibility FROM editions ORDER BY copies DESC")
                .select_as::<(i64, String)>()
                .await?,
            vec![(42, "PUBLIC".into()), (0, "PUBLIC".into())]
        );
    }
    db.query(
        "REMOVE FIELD visibility ON editions;
        DEFINE FIELD visibility ON editions TYPE option<string>",
    )
    .statement()
    .await?;
    assert_eq!(
        db.query("SELECT VALUE visibility IS NONE FROM editions")
            .select_as::<bool>()
            .await?,
        vec![true, true]
    );
    Ok(())
}

#[cfg(feature = "database-surrealdb-kv")]
#[tokio::test]
async fn surrealkv_reopens_after_shutdown_and_shares_a_single_store() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let config = ConnectionConfig::surrealdb(
        SurrealOptions::surrealkv(directory.path())
            .namespace("test")
            .database("main"),
    );
    let db = connect(config.clone())?;
    db.query("CREATE books:1 SET title = 'persisted'").insert().await?;
    let tx = db.begin().await?;
    assert_eq!(db.table("books").count().await?, 1);
    tx.rollback().await?;
    db.close().await;
    let reopened = connect(config)?;
    assert!(
        reopened
            .query("BEGIN TRANSACTION ISOLATION LEVEL SERIALIZABLE; DELETE books:1; COMMIT")
            .statement()
            .await
            .is_err()
    );
    assert_eq!(
        reopened.table("books").value::<String>("title").await?.as_deref(),
        Some("persisted")
    );
    reopened.close().await;
    Ok(())
}

#[tokio::test]
async fn secure_websocket_connections_reach_the_tls_handshake() -> laravel::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            drop(socket);
        }
    });
    let db = connect(ConnectionConfig::new(format!(
        "surreal+wss://dev:handshake-secret@127.0.0.1:{port}/library/main"
    )))?;

    // The server hangs up instead of answering the handshake. The driver must report that
    // without waiting for the pool's timeout, and without echoing the password.
    let error = tokio::time::timeout(std::time::Duration::from_secs(5), db.query("RETURN 1").statement())
        .await
        .expect("a refused handshake fails promptly")
        .unwrap_err();
    assert!(!format!("{error:?}").contains("handshake-secret"), "{error:?}");
    Ok(())
}
