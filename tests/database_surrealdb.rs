//! Integration tests for the native SDK. No running service is required for embedded tests.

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

async fn redacted_errors(db: &Connection) -> laravel::Result<()> {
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
    db.query(
        "DELETE volumes:2; REBUILD INDEX by_title ON TABLE volumes;
        CREATE volumes:2 SET title = 'Ocean'",
    )
    .statement()
    .await?;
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

#[cfg(feature = "database-surrealdb-mem")]
mod memory {
    use super::*;
    use futures_util::TryStreamExt as _;
    use laravel::db::DatabaseError;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn memory() -> laravel::Result<Connection> {
        connect(ConnectionConfig::new("surreal+mem://test/main"))
    }

    #[tokio::test]
    async fn pooled_variables_and_upsert_conflicts_stay_in_scope() -> laravel::Result<()> {
        let db = connect(ConnectionConfig::new("surreal+mem://test/main").max_connections(1))?;
        scoped_writes(&db).await
    }

    #[tokio::test]
    async fn invalid_native_definitions_fail_before_creating_the_table() -> laravel::Result<()> {
        let db = memory()?;
        assert!(
            db.schema()
                .create("links", |table| {
                    table.relation("books", "readers");
                    table.record("in", "books");
                })
                .await
                .is_err()
        );
        assert!(
            db.schema()
                .create("links", |table| {
                    table.record("owner", "other.readers");
                })
                .await
                .is_err()
        );
        assert!(
            db.schema()
                .create("links", |table| {
                    table.vector("embedding", 2);
                    table.vector_index("embedding").algorithm("invalid");
                })
                .await
                .is_err()
        );
        assert!(!db.schema().has_table("links").await?);
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_online_index_can_be_repaired_and_rebuilt() -> laravel::Result<()> {
        let db = memory()?;
        online_indexes(&db).await?;
        db.transaction(async |tx| {
            let error = tx
                .schema()
                .alter("volumes", |table| {
                    table.string("publisher").nullable();
                    table.index("publisher").online();
                })
                .await
                .unwrap_err();
            assert!(error.to_string().contains("outside a transaction"));
            assert!(
                db.schema()
                    .alter("volumes", |table| {
                        table.index("publisher").online();
                    })
                    .await
                    .is_err()
            );
            Ok(())
        })
        .await?;
        assert!(!db.schema().has_column("volumes", "publisher").await?);
        Ok(())
    }

    #[tokio::test]
    async fn raw_transactions_preserve_read_only_and_serializable_modes() -> laravel::Result<()> {
        transaction_modes(&memory()?).await
    }

    #[tokio::test]
    async fn named_backfills_apply_to_existing_rows() -> laravel::Result<()> {
        migrate_existing_rows(&memory()?).await
    }

    #[tokio::test]
    async fn native_updates_distinguish_omitted_null_and_missing_fields() -> laravel::Result<()> {
        native_mutations(&memory()?).await
    }

    #[tokio::test]
    async fn templates_reserve_only_unquoted_parameters_and_reject_hidden_captures() -> laravel::Result<()> {
        let db = memory()?;
        let title = "{hello} $_p1";
        let year = 2026_i32;
        let keys = [1_i64, 2, 3];
        let row = db::query!(
            db,
            "// literal {{braces}} and $_p1
            LET $x = {title}; /* {{ignored}} */
            RETURN {{ title: $x, literal: '{{quoted}}', keys: [{...keys}] }}"
        )
        .select_one()
        .await?
        .unwrap();
        assert_eq!(row.try_get::<String>("title")?, title);
        assert_eq!(row.try_get::<String>("literal")?, "{quoted}");
        assert_eq!(row.try_get::<serde_json::Value>("keys")?, serde_json::json!([1, 2, 3]));
        assert!(db::query!(db, "RETURN {title} // {year}").select().await.is_err());
        assert!(
            db::query!(db, "LET $_p1 = 'wrong'; RETURN {title}")
                .select()
                .await
                .is_err()
        );
        assert!(db.table("books").filter(db::raw!("year = $_p1")).to_sql().is_err());
        assert!(
            db.table("books")
                .filter(db::raw!("title = {title} // {year}"))
                .to_sql()
                .is_err()
        );
        let query = db
            .table("books")
            .filter(col("title").eq(title))
            .filter(db::raw!("year = {year} AND flag = '$_p2' /* $_p3 */"))
            .to_sql()?;
        assert_eq!(query.bindings().len(), 2);
        assert!(query.text().contains("year = $_p2 AND flag = '$_p2'"));
        Ok(())
    }

    #[tokio::test]
    async fn native_rows_round_trip_and_preserve_projection_order() -> laravel::Result<()> {
        let db = memory()?;
        assert!(db.server_version().await?.starts_with("4."));
        let title = "a' quote, `name`, }; DELETE books; --";
        let uuid = laravel::str::uuid7();
        let id = RecordId::new("books", uuid);
        let stored = db::query!(db, "CREATE ONLY {id} SET title = {title} RETURN AFTER")
            .insert_returning()
            .await?
            .unwrap();
        assert_eq!(stored.try_get::<RecordId>("id")?, id);
        assert_eq!(stored.try_get::<uuid::Uuid>("id")?, uuid);
        let title_id = db::query!(db, "SELECT title AS z, id AS a FROM ONLY {id}")
            .select_one_as::<(String, RecordId)>()
            .await?
            .unwrap();
        assert_eq!(title_id, (title.to_owned(), id));
        let missing = RecordId::new("books", uuid.to_string());
        assert!(
            db::query!(db, "SELECT * FROM ONLY {missing}")
                .select_one()
                .await?
                .is_none()
        );
        let sets = db
            .query("LET $x = 2; SELECT * FROM books WHERE false; RETURN $x; RETURN [3,4]")
            .select_result_sets()
            .await?;
        assert_eq!(sets.len(), 4);
        assert!(sets[0].rows.is_empty() && sets[1].rows.is_empty());
        assert_eq!(sets[2].rows[0].try_get::<i64>(0)?, 2);
        assert_eq!(sets[3].rows.len(), 2);
        assert!(db.query("USE NS other DB main").statement().await.is_err());
        assert_eq!(
            db.query("RETURN session::ns()").scalar::<String>().await?.as_deref(),
            Some("test")
        );
        db.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn bindings_preserve_numbers_instants_bytes_vectors_and_nulls() -> laravel::Result<()> {
        let db = memory()?;
        let decimal: laravel::numeric::Decimal = "12345678.0012300".parse()?;
        let instant: jiff::Timestamp = "1969-12-31T23:59:59.123456Z".parse()?;
        let bytes = vec![0_u8, 255, 9];
        let max = u64::MAX;
        let small = -12_i16;
        let vector: db::Vector = vec![0.25_f32, -1.0].into();
        let missing: Option<i64> = None;
        let null = db::Value::json(serde_json::Value::Null);
        let row = db::query!(db, "RETURN {{ wide: {max}, n: {small}, d: {decimal}, t: {instant}, data: {bytes}, v: {vector}, missing: {missing} IS NONE, explicit: {null} IS NULL }}")
            .select_one().await?.unwrap();
        assert_eq!(row.try_get::<u64>("wide")?, max);
        assert!(row.try_get::<i64>("wide").is_err());
        assert_eq!(row.try_get::<i16>("n")?, small);
        assert_eq!(row.try_get::<laravel::numeric::Decimal>("d")?, decimal);
        assert_eq!(row.try_get::<jiff::Timestamp>("t")?, instant);
        assert_eq!(row.try_get::<Vec<u8>>("data")?, bytes);
        assert_eq!(row.try_get::<db::Vector>("v")?, vector);
        assert!(row.try_get::<bool>("missing")? && row.try_get::<bool>("explicit")?);
        assert!(row.try_get::<Option<i64>>("misspelled").is_err());
        Ok(())
    }

    #[tokio::test]
    async fn bound_graph_endpoints_retain_identity_direction_and_attributes() -> laravel::Result<()> {
        graph_edges(&memory()?).await
    }

    #[tokio::test]
    async fn indexed_neighbors_and_hybrid_ranking_respect_the_same_filters() -> laravel::Result<()> {
        for index in ["HNSW", "DISKANN"] {
            indexed_neighbors(&memory()?, index).await?;
        }
        Ok(())
    }

    async fn books(db: &Connection) -> laravel::Result<()> {
        db.schema()
            .create("books", |table| {
                table.id();
                table.string("title").unique();
                table.big_integer("copies").unsigned().default(0_i64);
                table.integer("rank").nullable();
            })
            .await
    }

    #[tokio::test]
    async fn schema_builder_and_crud_use_native_records() -> laravel::Result<()> {
        let db = memory()?;
        books(&db).await?;
        assert!(db.schema().has_table("books").await?);
        assert!(db.schema().has_column("books", "rank").await?);
        assert!(db.schema().has_unique("books", ["title"]).await?);
        let table = || db.table("books");
        let key = table().insert_get_id(values! { title: "Beta" }, "id").await?;
        assert_eq!(key, 1);
        assert_eq!(
            table()
                .insert([values! { title: "Alpha", rank: 1 }, values! { title: "Gamma", rank: 2 }])
                .await?,
            2
        );
        assert_eq!(table().count().await?, 3);
        assert!(table().filter(col("id").eq(key)).exists().await?);
        assert_eq!(table().filter(col("rank").lt(2)).count().await?, 1);
        assert_eq!(table().filter(col("rank").is_null()).count().await?, 1);
        assert_eq!(table().filter(col("id").eq(key)).increment("copies", 1).await?, 1);
        assert_eq!(
            table()
                .select(["title", "id", "copies"])
                .find::<(String, i64, u64)>(key)
                .await?,
            Some(("Beta".into(), 1, 1))
        );
        assert_eq!(table().min::<String>("title").await?.as_deref(), Some("Alpha"));
        assert_eq!(table().max::<String>("title").await?.as_deref(), Some("Gamma"));
        assert_eq!(
            table()
                .order_by("title")
                .offset(1)
                .limit(1)
                .pluck::<String>("title")
                .await?,
            ["Beta"]
        );
        assert_eq!(table().filter(col("id").is_in([1, 3])).delete().await?, 2);
        assert_eq!(table().count().await?, 1);
        db.schema().drop("books").await?;
        assert!(!db.schema().has_table("books").await?);
        books(&db).await?;
        assert_eq!(table().insert_get_id(values! { title: "Recreated" }, "id").await?, 1);
        Ok(())
    }

    #[tokio::test]
    async fn compound_index_bounds_and_repeated_ids_match_a_scan() -> laravel::Result<()> {
        let db = memory()?;
        db.schema()
            .create("items", |table| {
                table.id();
                table.big_integer("rank").nullable();
                table.big_integer("seq");
                table.unique(["rank", "seq"]);
            })
            .await?;
        db.table("items")
            .insert(
                (0..300_i64)
                    .map(|seq| {
                        let rank = (seq % 10 != 0).then_some(seq % 4);
                        values! { id: seq + 1, rank: rank, seq: seq }
                    })
                    .collect::<Vec<_>>(),
            )
            .await?;
        let rows = db.table("items").order_by("seq");
        let scan = db
            .query("SELECT VALUE seq FROM items WITH NOINDEX WHERE rank IS NOT NONE AND rank < 2 ORDER BY seq")
            .select_as::<i64>()
            .await?;
        assert_eq!(rows.clone().filter(col("rank").lt(2)).pluck::<i64>("seq").await?, scan);
        assert_eq!(
            rows.clone()
                .filter(col("rank").is_in([0, 1, 0]))
                .pluck::<i64>("seq")
                .await?,
            scan
        );
        for n in [255, 256, 257] {
            let mut ids = (1..=n).rev().collect::<Vec<i64>>();
            ids.extend([1, 1, 2, 401]);
            assert_eq!(
                rows.clone().filter(col("id").is_in(ids)).pluck::<i64>("id").await?,
                (1..=n).collect::<Vec<_>>()
            );
        }

        // Recheck eligibility at deletion time. A row changed after
        // selection must survive even when it was in this batch.
        let page = rows
            .clone()
            .filter(col("rank").lt(2))
            .limit(10)
            .pluck::<i64>("id")
            .await?;
        db.table("items")
            .filter(col("id").eq(page[0]))
            .update(values! { rank: 5 })
            .await?;
        assert_eq!(
            db.table("items")
                .filter(col("id").is_in(&page))
                .filter(col("rank").lt(2))
                .delete()
                .await?,
            9
        );
        assert!(db.table("items").filter(col("id").eq(page[0])).exists().await?);
        Ok(())
    }

    #[tokio::test]
    async fn count_and_returning_never_mistake_suppressed_output_for_zero_changes() -> laravel::Result<()> {
        let db = memory()?;
        db.query("CREATE logs:1; CREATE logs:2").statement().await?;
        assert!(db.query("DELETE logs RETURN NONE").delete().await.is_err());
        assert!(
            db.query("UPDATE logs SET active = true RETURN NONE")
                .update()
                .await
                .is_err()
        );
        assert_eq!(db.table("logs").count().await?, 2);
        assert_eq!(db.query("DELETE logs:1; // comment").delete().await?, 1);
        assert_eq!(db.query("DELETE logs:1").delete().await?, 0);
        let row = db.query("DELETE ONLY logs:2").delete_returning().await?.unwrap();
        assert_eq!(row.try_get::<RecordId>("id")?, RecordId::new("logs", 2));
        assert!(db.query("BEGIN; CREATE logs:3").statement().await.is_err());
        assert_eq!(db.table("logs").count().await?, 0);
        db.query("CREATE logs:4 RETURN NONE").statement().await?;
        assert_eq!(db.table("logs").count().await?, 1);
        Ok(())
    }

    #[tokio::test]
    async fn schema_errors_are_atomic_and_alter_requires_a_table() -> laravel::Result<()> {
        let db = memory()?;
        // The database rejects the second definition after the table,
        // sequence and first field have already been defined.
        let failed = db
            .schema()
            .create("books", |table| {
                table.id();
                table.string("title");
                table.integer("title");
            })
            .await;
        assert!(failed.is_err());
        assert!(!db.schema().has_table("books").await?);
        assert!(
            db.schema()
                .alter("books", |table| {
                    table.string("title");
                })
                .await
                .is_err()
        );
        assert!(!db.schema().has_table("books").await?);
        books(&db).await?;
        db.query("DEFINE SEQUENCE manual_id_seq START 70").statement().await?;
        db.schema()
            .create("manual", |table| {
                table.string("title");
            })
            .await?;
        db.schema().drop("manual").await?;
        assert_eq!(
            db.query("RETURN sequence::nextval('manual_id_seq')")
                .scalar::<i64>()
                .await?,
            Some(70)
        );
        Ok(())
    }

    #[tokio::test]
    async fn nested_transactions_are_rejected_without_poisoning_the_parent() -> laravel::Result<()> {
        let db = memory()?;
        books(&db).await?;
        let called = Arc::new(AtomicBool::new(false));
        let flag = called.clone();
        db.transaction(async |tx| {
            tx.after_commit(move || async move {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            })
            .await?;
            assert!(tx.begin().await.is_err());
            assert!(db.begin().await.is_err());
            db.table("books").insert(values! { title: "inside" }).await?;
            assert_eq!(
                tx.query("SELECT VALUE title FROM books")
                    .scalar::<String>()
                    .await?
                    .as_deref(),
                Some("inside")
            );
            assert_eq!(db.clone().outside_transaction().table("books").count().await?, 0);
            assert!(!called.load(Ordering::SeqCst));
            Ok(())
        })
        .await?;
        assert!(called.load(Ordering::SeqCst));
        let mut tx = db.begin().await?;
        tx.query("DELETE books").delete().await?;
        tx.rollback().await?;
        assert_eq!(db.table("books").count().await?, 1);
        Ok(())
    }

    #[tokio::test]
    async fn cursors_preserve_shapes_and_report_the_original_failure() -> laravel::Result<()> {
        cursor_results(&memory()?).await
    }

    #[tokio::test]
    async fn a_dropped_provisional_cursor_cannot_confirm_a_transaction() -> laravel::Result<()> {
        let db = memory()?;
        db.query("CREATE amounts:1 SET amount = 1").statement().await?;
        let mut tx = db.begin().await?;
        tx.query("UPDATE amounts:1 SET amount = 2").update().await?;
        let mut stream = tx.query("SELECT * FROM amounts").cursor();
        assert!(stream.try_next().await?.is_some());
        drop(stream);
        assert!(tx.commit().await.is_err());
        assert_eq!(db.table("amounts").value::<i64>("amount").await?, Some(1));

        db.transaction(async |tx| {
            tx.query("UPDATE amounts:1 SET amount = 3").update().await?;
            let rows = tx
                .query("SELECT VALUE amount FROM amounts")
                .cursor_as::<i64>()
                .try_collect::<Vec<_>>()
                .await?;
            assert_eq!(rows, [3]);
            Ok(())
        })
        .await?;
        assert_eq!(db.table("amounts").value::<i64>("amount").await?, Some(3));
        Ok(())
    }

    #[tokio::test]
    async fn abandoned_transaction_and_cursor_release_the_only_lease() -> laravel::Result<()> {
        let mut config = ConnectionConfig::new("surreal+mem://test/main");
        config.max_connections = 1;
        let db = connect(config)?;
        books(&db).await?;
        db.table("books").insert(values! { title: "kept" }).await?;
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            db.transaction(async |_| {
                assert!(db.server_version().await?.starts_with("4."));
                Ok(())
            }),
        )
        .await??;
        let mut tx = db.begin().await?;
        tx.query("DELETE books").delete().await?;
        drop(tx);
        let mut cursor = db.query("SELECT VALUE title FROM books").cursor_as::<String>();
        assert_eq!(cursor.try_next().await?.as_deref(), Some("kept"));
        drop(cursor);
        assert_eq!(db.table("books").count().await?, 1);
        Ok(())
    }

    #[tokio::test]
    async fn transaction_retries_only_a_confirmed_write_conflict() -> laravel::Result<()> {
        use std::sync::atomic::AtomicUsize;
        let db = memory()?;
        db.query("CREATE counts:1 SET n = 0").statement().await?;
        let attempts = AtomicUsize::new(0);
        let committed = Arc::new(AtomicUsize::new(0));
        db.transaction_with_attempts(3, async |tx| {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst);
            let committed = Arc::clone(&committed);
            tx.after_commit(move || async move {
                committed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await?;
            tx.query("UPDATE counts:1 SET n += 1").update().await?;
            if attempt == 0 {
                db.clone()
                    .outside_transaction()
                    .query("UPDATE counts:1 SET n += 10")
                    .update()
                    .await?;
            }
            Ok(())
        })
        .await?;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(committed.load(Ordering::SeqCst), 1);
        assert_eq!(db.table("counts").value::<i64>("n").await?, Some(11));

        let err = db
            .transaction_with_attempts(3, async |tx| {
                attempts.fetch_add(1, Ordering::SeqCst);
                tx.query("THROW 'TransactionConflict -32009'").statement().await?;
                Ok(())
            })
            .await
            .unwrap_err();
        assert!(format!("{err:?}").contains("TransactionConflict"), "{err:?}");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        Ok(())
    }

    #[tokio::test]
    async fn query_failures_do_not_echo_conflicting_values_or_sql_literals() -> laravel::Result<()> {
        redacted_errors(&memory()?).await
    }

    #[tokio::test]
    async fn batch_and_unique_errors_surface_with_the_primary_cause() -> laravel::Result<()> {
        let db = memory()?;
        books(&db).await?;
        let error = db
            .query("BEGIN; CREATE books SET title = 'x'; THROW 'stop'; COMMIT; RETURN 2")
            .select_result_sets()
            .await
            .unwrap_err();
        assert!(format!("{error:?}").contains("stop"), "{error:?}");
        assert_eq!(db.table("books").count().await?, 0);
        db.table("books").insert(values! { title: "test" }).await?;
        let error = db.table("books").insert(values! { title: "test" }).await.unwrap_err();
        assert!(
            error
                .downcast_ref::<DatabaseError>()
                .is_some_and(DatabaseError::is_unique_violation),
            "{error:?}"
        );
        assert_eq!(db.table("books").insert_or_ignore(values! { title: "test" }).await?, 0);
        Ok(())
    }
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

mod server {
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
                indexed_neighbors(&connect(ConnectionConfig::new(endpoint.to_string()))?, index).await?;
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

    // Drop exactly one reply after the server has performed the operation. Unlike
    // stopping the server, this leaves the original data available for inspection.
    struct LostReply {
        connection: Connection,
        armed: Arc<std::sync::atomic::AtomicBool>,
        listener: tokio::task::JoinHandle<()>,
    }

    impl LostReply {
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
            let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let cut = Arc::clone(&armed);
            let listener = tokio::spawn(async move {
                while let Ok((mut downstream, _)) = listener.accept().await {
                    let Ok(mut upstream) = TcpStream::connect((host.as_str(), port)).await else {
                        break;
                    };
                    let cut = Arc::clone(&cut);
                    tokio::spawn(async move {
                        let (mut client, mut reply) = downstream.split();
                        let (mut server, mut request) = upstream.split();
                        let responses = async {
                            let mut buf = [0; 8192];
                            while let Ok(n) = server.read(&mut buf).await {
                                if n == 0
                                    || cut.swap(false, Ordering::SeqCst)
                                    || reply.write_all(&buf[..n]).await.is_err()
                                {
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
                armed,
                listener,
            })
        }

        fn lose_next_reply(&self) {
            self.armed.store(true, Ordering::SeqCst);
        }
    }

    impl Drop for LostReply {
        fn drop(&mut self) {
            self.listener.abort();
        }
    }

    #[tokio::test]
    #[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
    async fn websocket_lost_write_and_commit_replies_are_never_replayed() -> laravel::Result<()> {
        use tokio::time::{Duration, timeout};
        let url = url()?;
        let proxy = LostReply::start(&url).await?;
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
        let proxy = LostReply::start(&url).await?;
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
        assert!(reader.table("catalog").count().await? > 0);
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

    #[tokio::test]
    #[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
    async fn materialized_views_enforce_their_own_record_permissions() -> laravel::Result<()> {
        let mut url = url()?;
        let admin = connect(ConnectionConfig::new(url.to_string()))?;
        let (ns, database) = url.path().trim_start_matches('/').split_once('/').unwrap();
        let code = laravel::str::uuid7().to_string();
        admin
            .query(
                "DEFINE TABLE readers PERMISSIONS NONE;
             CREATE readers:one SET passcode = $_p1;
             DEFINE ACCESS catalog ON DATABASE TYPE RECORD SIGNIN (SELECT * FROM readers WHERE passcode = $code);
             DEFINE TABLE books PERMISSIONS NONE;
             CREATE books:1 SET owner = readers:one, title = 'Atlas';
             CREATE books:2 SET owner = readers:two, title = 'Ocean';
             DEFINE TABLE my_books AS SELECT owner, title FROM books PERMISSIONS FOR select WHERE owner = $auth.id;
             DEFINE TABLE all_books AS SELECT title FROM books PERMISSIONS NONE",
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
        let reader = connect(ConnectionConfig::new(url.to_string()).password_provider(move |_| {
            let token = token.clone();
            async move { Ok(token) }
        }))?;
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
             DEFINE TABLE IF NOT EXISTS catalog SCHEMALESS PERMISSIONS NONE"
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
        db.table("catalog").count().await?;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let error = db.table("catalog").count().await.unwrap_err();
        assert!(db::is_lost_connection(&error), "{error:?}");
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        db.table("catalog").count().await?;
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        admin.query("REMOVE USER token_reader ON DATABASE").statement().await?;
        Ok(())
    }

    async fn rpc_round_trip(db: &Connection) -> laravel::Result<()> {
        native_mutations(db).await?;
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
}

#[cfg(feature = "database-surrealdb-mem")]
mod application {
    use super::*;
    use laravel::Application;
    use laravel::config::Env;
    use laravel::model::model;
    use laravel::testing::MakesConsoleRequests;

    db::migrations!(fn books = "tests/fixtures/migrations/surrealdb");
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
        Application::configure()
            .replace_env(Env::from_iter([
                ("APP_BASE_PATH", path.to_str().unwrap()),
                ("APP_ENV", "testing"),
                ("DB_CONNECTION", "primary"),
                ("DATABASE_URL", "surreal+mem://test/main"),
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
                    let result = db.transaction(async |_tx| {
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
                }).await;
                    assert!(result.is_err(), "a partially applied group cannot commit");
                    assert_eq!(Edition::query().count().await?, 0);
                }

                let winner =
                    Edition::first_or_create(Edition::title.eq("Contested"), Edition::create().copies(2)).await?;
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

    async fn add_copy(book_id: i64) -> laravel::Result<Option<Book>> {
        db::transaction_with_attempts(3, async |tx| {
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
        })
        .await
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
        database.query("DEFINE PARAM $private_value VALUE 'excluded param'; DEFINE TABLE titles AS SELECT title FROM books PERMISSIONS NONE").statement().await?;
        original.command("schema:dump").await.assert_successful();
        let path = root.path().join("database/schema/primary-schema.surql");
        let dump = std::fs::read_to_string(path)?;
        assert!(dump.starts_with("-- SurrealDB compatibility 4\n"));
        assert!(!dump.contains("excluded"));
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
        copy.command("migrate:fresh").await.assert_successful();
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
            include_bytes!("fixtures/schema-surrealdb/primary-schema.surql")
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
}
