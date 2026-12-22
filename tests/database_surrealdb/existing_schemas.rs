//! Schemas written outside Laravel: clauses the schema builder doesn't generate must still work
//! through the builder, raw SurrealQL, and a schema dump.

use super::*;
use laravel::Application;
use laravel::config::Env;
use laravel::db::{RecordKey, RecordKeyPart, RecordKeyRange};
use laravel::testing::MakesConsoleRequests as _;
use std::collections::BTreeMap;
use std::ops::Bound;
use std::time::Duration;

fn memory() -> laravel::Result<Connection> {
    connect(ConnectionConfig::new("surreal+mem://test/main"))
}

#[tokio::test]
async fn the_builder_reads_and_writes_a_schemaless_table() -> laravel::Result<()> {
    let db = memory()?;
    db.query("DEFINE TABLE notes SCHEMALESS").statement().await?;
    db.table("notes")
        .insert(values! { title: "First", pages: 3_i64 })
        .await?;
    db.table("notes")
        .filter(col("title").eq("First"))
        .update(values! { pages: 4_i64 })
        .await?;
    assert_eq!(db.table("notes").pluck::<i64>("pages").await?, [4]);
    Ok(())
}

#[tokio::test]
async fn builder_writes_leave_computed_fields_to_the_database() -> laravel::Result<()> {
    let db = memory()?;
    db.query(
        "DEFINE TABLE books SCHEMAFULL;
         DEFINE FIELD title ON books TYPE string;
         DEFINE FIELD shout ON books COMPUTED string::uppercase(title);
         DEFINE FIELD edits ON books TYPE int DEFAULT ALWAYS 1;",
    )
    .statement()
    .await?;
    db.table("books").insert(values! { title: "Rust" }).await?;
    assert_eq!(db.table("books").pluck::<String>("shout").await?, ["RUST"]);
    assert_eq!(db.table("books").pluck::<i64>("edits").await?, [1]);

    db.table("books").update(values! { title: "Go" }).await?;
    assert_eq!(db.table("books").pluck::<String>("shout").await?, ["GO"]);
    // SurrealDB ignores a write to a computed field, so the stored title still decides it.
    db.table("books").update(values! { shout: "quiet" }).await?;
    assert_eq!(db.table("books").pluck::<String>("shout").await?, ["GO"]);

    // `DEFAULT ALWAYS` applies again when an update clears the field.
    db.query("UPDATE books SET edits = NONE").statement().await?;
    assert_eq!(db.table("books").pluck::<i64>("edits").await?, [1]);
    Ok(())
}

#[tokio::test]
async fn native_statements_without_a_builder_form_run_as_written() -> laravel::Result<()> {
    let db = memory()?;
    db.query(
        "DEFINE TABLE readers SCHEMAFULL;
         DEFINE FIELD name ON readers TYPE string;
         DEFINE FIELD secret ON readers TYPE string;
         DEFINE TABLE follows TYPE RELATION IN readers OUT readers ENFORCED;
         DEFINE FUNCTION fn::greet($name: string) { RETURN 'Hello ' + $name; };
         CREATE readers:1 SET name = 'Ada', secret = 'a';
         CREATE readers:2 SET name = 'Lin', secret = 'b';
         CREATE readers:3 SET name = 'Sam', secret = 'c';
         INSERT RELATION INTO follows [
             { in: readers:1, out: readers:2 }, { in: readers:2, out: readers:3 }
         ] RETURN NONE;",
    )
    .statement()
    .await?;

    let omitted = db
        .query("SELECT * OMIT secret FROM readers:1 TIMEOUT 5s")
        .select_one()
        .await?
        .unwrap();
    assert_eq!(omitted.try_get::<String>("name")?, "Ada");
    assert!(omitted.try_get::<String>("secret").is_err());

    let name = "Ada";
    assert_eq!(
        db::query!(db, "RETURN fn::greet({name})").scalar::<String>().await?,
        Some("Hello Ada".to_owned())
    );
    assert_eq!(
        db.query("SELECT VALUE name FROM readers WITH NOINDEX WHERE name = 'Lin'")
            .scalar::<String>()
            .await?,
        Some("Lin".to_owned())
    );
    let two_steps_away = db
        .query("SELECT VALUE name FROM readers:1.{2}->follows->readers")
        .select()
        .await?;
    assert_eq!(two_steps_away.len(), 1);
    assert!(!db.query("EXPLAIN SELECT * FROM readers:1").select().await?.is_empty());

    db.query("ALTER TABLE readers COMMENT 'People who read'")
        .statement()
        .await?;
    Ok(())
}

const DEFINES_GREET_FUNCTION: &str = "LET $info = (INFO FOR DB); RETURN $info.functions.greet IS NOT NONE";
const DEFINES_READERS_ACCESS: &str = "LET $info = (INFO FOR DB); RETURN $info.accesses.readers IS NOT NONE";

/// Whether a probe of `INFO FOR DB`, one of the constants above, finds its definition.
async fn database_defines(db: &Connection, probe: &'static str) -> laravel::Result<bool> {
    Ok(db.query(probe).scalar::<bool>().await? == Some(true))
}

#[tokio::test]
async fn a_schema_dump_restores_clauses_the_builder_never_wrote() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let app = |database: &str| {
        Application::configure()
            .replace_env(Env::from_iter([
                ("APP_ENV", "testing"),
                ("APP_BASE_PATH", root.path().to_str().unwrap()),
                ("DB_CONNECTION", "primary"),
                ("DATABASE_URL", database),
            ]))
            .create()
    };
    let source_app = app("surreal+mem://dump/source");
    let restored_app = app("surreal+mem://dump/restored");
    let source = source_app.resolve::<DatabaseManager>().await.default_connection()?;
    let restored = restored_app.resolve::<DatabaseManager>().await.default_connection()?;

    source
        .query(
            "DEFINE TABLE notes SCHEMALESS;
             DEFINE TABLE audits SCHEMAFULL;
             DEFINE FIELD title ON audits TYPE string;
             DEFINE TABLE books SCHEMAFULL;
             DEFINE FIELD title ON books TYPE string;
             DEFINE FIELD shout ON books COMPUTED string::uppercase(title);
             DEFINE FIELD edits ON books TYPE int DEFAULT ALWAYS 1;
             DEFINE FIELD loan ON books TYPE option<duration>;
             DEFINE FUNCTION fn::greet($name: string) { RETURN 'Hello ' + $name; };
             DEFINE EVENT audit ON books WHEN $event = 'CREATE' THEN (CREATE audits SET title = $after.title);
             DEFINE ACCESS readers ON DATABASE TYPE RECORD SIGNIN (SELECT * FROM books);",
        )
        .statement()
        .await?;
    source_app
        .command("schema:dump --without-migration-data")
        .await
        .assert_successful();
    restored_app.command("migrate --schema-only").await.assert_successful();

    restored
        .query("CREATE books SET title = 'Rust', loan = 2w; CREATE notes SET anything = true;")
        .statement()
        .await?;
    assert_eq!(restored.table("books").pluck::<String>("shout").await?, ["RUST"]);
    assert_eq!(restored.table("books").pluck::<i64>("edits").await?, [1]);
    assert_eq!(restored.table("audits").pluck::<String>("title").await?, ["Rust"]);
    assert_eq!(restored.table("notes").count().await?, 1);
    assert!(database_defines(&restored, DEFINES_GREET_FUNCTION).await?);
    // Access definitions hold signing keys, so a schema dump leaves them to the operator.
    assert!(database_defines(&source, DEFINES_READERS_ACCESS).await?);
    assert!(!database_defines(&restored, DEFINES_READERS_ACCESS).await?);
    Ok(())
}

/// The key of one reading: the station it came from, then its sequence number.
fn reading_key(station: &str, sequence: i64) -> RecordKey {
    vec![RecordKeyPart::from(station), RecordKeyPart::from(sequence)].into()
}

#[tokio::test]
async fn compound_record_keys_round_trip_without_losing_their_parts() -> laravel::Result<()> {
    let db = memory()?;
    let station = RecordId::new("stations", laravel::str::uuid7());
    let list_key = RecordId::new(
        "readings",
        vec![
            RecordKeyPart::from("north"),
            RecordKeyPart::from(3),
            RecordKeyPart::from(true),
            RecordKeyPart::from(station.clone()),
            RecordKeyPart::from(jiff::Timestamp::from_second(1_700_000_000)?),
        ],
    );
    let named_key = RecordId::new(
        "readings",
        BTreeMap::from([
            ("station".to_owned(), RecordKeyPart::from("north")),
            ("sequence".to_owned(), RecordKeyPart::from(4)),
        ]),
    );
    for id in [&list_key, &named_key] {
        db.query("CREATE $id SET level = 1")
            .bind_named("id", id)
            .statement()
            .await?;
        let stored = db
            .query("SELECT VALUE id FROM ONLY $id")
            .bind_named("id", id)
            .scalar::<RecordId>()
            .await?;
        assert_eq!(stored.as_ref(), Some(id));
        assert_eq!(serde_json::from_str::<RecordId>(&serde_json::to_string(id)?)?, *id);
    }
    assert_eq!(
        RecordId::new("readings", reading_key("north", 3)).to_string(),
        "readings:['north', 3]"
    );

    // A float has no exact equality, so it is refused instead of being rounded into a key.
    assert!(
        db.query("RETURN readings:[1.5]").scalar::<RecordId>().await.is_err(),
        "a float key part must not decode"
    );
    Ok(())
}

#[tokio::test]
async fn a_range_key_selects_the_records_between_two_compound_keys() -> laravel::Result<()> {
    let db = memory()?;
    for (station, sequence) in [("north", 1), ("north", 2), ("north", 9), ("south", 1)] {
        db.query("CREATE $id")
            .bind_named("id", RecordId::new("readings", reading_key(station, sequence)))
            .statement()
            .await?;
    }
    let early_north_readings = RecordId::new(
        "readings",
        RecordKeyRange::new(
            Bound::Included(reading_key("north", 1)),
            Bound::Excluded(reading_key("north", 9)),
        ),
    );
    let found = db
        .query("SELECT VALUE id FROM $range")
        .bind_named("range", &early_north_readings)
        .select_as::<RecordId>()
        .await?;
    assert_eq!(
        found,
        [
            RecordId::new("readings", reading_key("north", 1)),
            RecordId::new("readings", reading_key("north", 2)),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn durations_bind_and_decode_as_native_values() -> laravel::Result<()> {
    let db = memory()?;
    db.query(
        "DEFINE TABLE loans SCHEMAFULL;
         DEFINE FIELD length ON loans TYPE duration;
         DEFINE FIELD grace ON loans TYPE option<duration>;",
    )
    .statement()
    .await?;
    let two_weeks = Duration::from_secs(14 * 24 * 60 * 60);
    db.table("loans")
        .insert(values! { length: two_weeks, grace: None::<Duration> })
        .await?;

    let row = db
        .query("SELECT length, grace FROM ONLY loans LIMIT 1")
        .select_one()
        .await?
        .unwrap();
    assert_eq!(row.try_get::<Duration>("length")?, two_weeks);
    assert_eq!(row.try_get::<Option<Duration>>("grace")?, None);
    assert_eq!(
        db.query("SELECT VALUE length = 2w FROM ONLY loans LIMIT 1")
            .scalar::<bool>()
            .await?,
        Some(true)
    );
    assert_eq!(db.table("loans").filter(col("length").eq(two_weeks)).count().await?, 1);
    Ok(())
}

#[tokio::test]
async fn bucket_files_are_written_and_read_through_bound_queries() -> laravel::Result<()> {
    let db = memory()?;
    db.query("DEFINE BUCKET notes BACKEND \"memory\"").statement().await?;
    let contents = "A first note";
    db::query!(db, "file::put(f\"notes:/welcome.txt\", {contents})")
        .statement()
        .await?;

    assert_eq!(
        db.query("RETURN <string> file::get(f\"notes:/welcome.txt\")")
            .scalar::<String>()
            .await?
            .as_deref(),
        Some(contents)
    );
    assert_eq!(
        db.query("RETURN file::exists(f\"notes:/missing.txt\")")
            .scalar::<bool>()
            .await?,
        Some(false)
    );
    Ok(())
}

#[tokio::test]
async fn geometry_points_bind_and_decode_as_geojson() -> laravel::Result<()> {
    let db = memory()?;
    db.query(
        "DEFINE TABLE places SCHEMAFULL;
         DEFINE FIELD spot ON places TYPE geometry<point>;
         CREATE places:1 SET spot = (10.5, 20.25)",
    )
    .statement()
    .await?;
    let stored_point = serde_json::json!({"type": "Point", "coordinates": [10.5, 20.25]});
    assert_eq!(
        db.query("SELECT VALUE spot FROM ONLY places:1")
            .scalar::<serde_json::Value>()
            .await?,
        Some(stored_point)
    );

    // A bound GeoJSON object must satisfy the typed field, longitude first.
    let moved_point = serde_json::json!({"type": "Point", "coordinates": [1.0, 2.0]});
    assert_eq!(
        db::query!(db, "UPDATE places:1 SET spot = {moved_point} RETURN VALUE spot")
            .scalar::<serde_json::Value>()
            .await?,
        Some(moved_point.clone())
    );
    assert_eq!(
        db.query("SELECT VALUE geo::distance(spot, (1.0, 2.0)) FROM ONLY places:1")
            .scalar::<f64>()
            .await?,
        Some(0.0)
    );
    Ok(())
}

#[tokio::test]
async fn an_embedded_engine_cannot_run_queries_as_a_record_user() -> laravel::Result<()> {
    let db = memory()?;
    let refused = db.as_record_user("a-token", async |_user| Ok(())).await;
    assert!(refused.is_err());
    Ok(())
}
