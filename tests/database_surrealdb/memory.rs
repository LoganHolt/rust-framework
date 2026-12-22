//! Embedded query, schema, and transaction contracts.

use super::*;
use futures_util::TryStreamExt as _;
use laravel::db::DatabaseError;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn memory() -> laravel::Result<Connection> {
    connect(ConnectionConfig::new("surreal+mem://test/main"))
}

#[tokio::test]
async fn embedded_connections_refuse_a_password_provider() -> laravel::Result<()> {
    let config = ConnectionConfig::new("surreal+mem://test/main")
        .password_provider(|_| async { panic!("embedded connections have no password") });
    let error = connect(config)?.query("RETURN true").select().await.unwrap_err();
    assert!(error.to_string().contains("password provider"), "{error}");
    Ok(())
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
async fn raw_projections_and_comparisons_keep_their_types() -> laravel::Result<()> {
    values::check(&memory()?).await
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
