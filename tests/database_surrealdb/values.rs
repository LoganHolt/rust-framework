//! Raw projections, comparisons and record links.

use super::*;
use futures_util::TryStreamExt as _;
use jiff::Timestamp;
use laravel::numeric::Decimal;

pub(super) async fn check(db: &Connection) -> laravel::Result<()> {
    named_bindings(db).await?;
    projections(db).await?;
    numbers(db).await?;
    vector_order(db).await?;
    extrema(db).await
}

async fn named_bindings(db: &Connection) -> laravel::Result<()> {
    let key = laravel::str::uuid7();
    let authors = vec![
        RecordId::new("authors", key),
        RecordId::new("authors", key.to_string()),
        RecordId::new("authors", 5),
    ];
    let title = "'; DELETE authors; --";
    let row = db
        .query(
            "LET $edition = $title;
         RETURN { authors: $authors, title: $edition, repeated: $title,
                  count: $title_count, literal: '$title', alias: $title_count } /* $authors */",
        )
        .bind_named("title", title)
        .bind_named("authors", &authors)
        .bind_named("title_count", u64::MAX)
        .select_one()
        .await?
        .unwrap();
    assert_eq!(row.try_get::<String>("title")?, title);
    assert_eq!(row.try_get::<String>("repeated")?, title);
    assert_eq!(row.try_get::<String>("literal")?, "$title");
    assert_eq!(row.try_get::<u64>("count")?, u64::MAX);
    assert_eq!(row.try_get::<u64>("alias")?, u64::MAX);
    assert_eq!(row.try_get::<Vec<RecordId>>("authors")?, authors);

    db.query("FOR $id IN $ids { CREATE $id };")
        .bind_named("ids", authors.as_slice())
        .statement()
        .await?;
    assert_eq!(
        db.query("SELECT * FROM authors WHERE id IN $ids")
            .bind_named("ids", authors.clone())
            .select()
            .await?
            .len(),
        3
    );
    let rows = db
        .query("SELECT VALUE id FROM authors WHERE id INSIDE $ids")
        .bind_named("ids", &authors)
        .cursor_as::<RecordId>()
        .try_collect::<Vec<_>>()
        .await?;
    assert_eq!(rows.len(), authors.len());
    assert!(authors.iter().all(|id| rows.contains(id)));
    let missing = None::<Vec<RecordId>>;
    assert_eq!(
        db::query!(db, "RETURN {missing} IS NONE").scalar::<bool>().await?,
        Some(true)
    );
    let empty = Vec::<RecordId>::new();
    assert_eq!(
        db::query!(db, "RETURN array::len({empty})").scalar::<i64>().await?,
        Some(0)
    );
    let ids = db::query!(db, "RETURN {{ keys: {authors} }}")
        .scalar::<Vec<RecordId>>()
        .await?
        .unwrap();
    assert_eq!(ids, authors);
    assert!(
        db.query("RETURN { keys: [authors:1, 'authors:2'] }")
            .scalar::<Vec<RecordId>>()
            .await
            .is_err()
    );

    for name in ["", "$id", "bad key", "_p1", "token", "access", "auth", "session"] {
        assert!(db.query("RETURN $id").bind_named(name, 1).select().await.is_err());
    }
    for query in [
        db.query("RETURN $auth").bind_named("auth", 1),
        db.query("RETURN $_p1").bind_named("_p1", 1),
        db.query("RETURN $id + $_p1").bind_named("id", 1).bind(1),
        db.query("RETURN $id + $_p1").bind(1).bind_named("id", 1),
        db.query("RETURN '$id' /* $id */").bind_named("id", 1),
    ] {
        assert!(query.select().await.is_err());
    }
    let secret = db.query("RETURN $text").bind_named("text", title);
    assert!(!format!("{secret:?}").contains(title));

    assert!(
        db.query("DELETE authors WHERE id = $id")
            .bind_named("id", &authors[0])
            .bind_named("id", &authors[1])
            .delete()
            .await
            .is_err()
    );
    assert_eq!(db.table("authors").count().await?, 3);
    Ok(())
}

async fn projections(db: &Connection) -> laravel::Result<()> {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Detail {
        #[serde(rename = "pageCount")]
        pages: u32,
    }

    #[derive(Debug, PartialEq, db::FromRow)]
    struct Edition {
        #[db(rename = "label")]
        title: String,
        note: Option<String>,
        details: db::Json<Detail>,
    }

    let id = RecordId::new("editions", laravel::str::uuid7());
    let ids = [id.clone(), RecordId::new("editions", "second")];
    db::query!(
        db,
        "CREATE {id} SET title = 'Rust', details = {{ pageCount: 7 }};
                    CREATE editions:second SET title = 'PHP'"
    )
    .statement()
    .await?;
    let records = db::query!(
        db,
        "FOR $item IN [{...ids}] {{
             LET $edition = <record<editions>>$item;
             IF $edition.title = 'Rust' {{ UPDATE $edition SET selected = true }};
         }};
         SELECT title AS label, note, details FROM editions WHERE selected"
    )
    .select_as::<Edition>()
    .await?;
    assert_eq!(
        records,
        [Edition {
            title: "Rust".into(),
            note: None,
            details: db::Json(Detail { pages: 7 }),
        }]
    );

    let row = db::query!(db, "SELECT * FROM ONLY {id}").select_one().await?.unwrap();
    assert!(!row.column_names().contains(&"note"));
    assert!(row.try_get::<Option<String>>("note").is_err());
    assert!(row.try_get::<Option<String>>("titel").is_err());
    let row = db::query!(db, "SELECT title, note, id FROM ONLY {id}")
        .select_one()
        .await?
        .unwrap();
    assert_eq!(row.column_names(), ["title", "note", "id"]);
    assert_eq!(row.try_get::<Option<String>>(1)?, None);
    assert_eq!(row.try_get::<RecordId>("id")?, id);
    assert!(row.try_get::<RecordId>(3).is_err());
    assert_eq!(
        db.query("SELECT note FROM editions")
            .select_as::<Option<String>>()
            .await?,
        [None, None],
    );
    assert!(
        db.query("SELECT * FROM editions WHERE false")
            .select()
            .await?
            .is_empty()
    );
    Ok(())
}

async fn numbers(db: &Connection) -> laravel::Result<()> {
    let exact: Decimal = "9007199254740993".parse()?;
    let rounded = 9_007_199_254_740_992_f64;
    let wide = u64::MAX;
    let row = db::query!(
        db,
        "RETURN {{ price: {exact}, less: {rounded} < {exact}, equal: {rounded} = {exact},
                   wide: {wide}, fraction: <bigdecimal>'1.01', negative: -1 }}"
    )
    .select_one()
    .await?
    .unwrap();
    assert_eq!(row.try_get::<Decimal>("price")?, exact);
    assert!(row.try_get::<bool>("less")?);
    assert!(!row.try_get::<bool>("equal")?);
    assert_eq!(row.try_get::<u64>("wide")?, wide);
    assert!(row.try_get::<i64>("wide").is_err());
    assert!(row.try_get::<u64>("negative").is_err());
    assert!(row.try_get::<u64>("fraction").is_err());
    assert!(row.try_get::<i64>("fraction").is_err());

    let data = serde_json::json!({"counts": [0, -1, i64::MAX, wide], "label": wide.to_string()});
    let row = db
        .query("RETURN { data: $data }")
        .bind_named("data", db::Value::json(data.clone()))
        .select_one()
        .await?
        .unwrap();
    assert_eq!(row.try_get::<serde_json::Value>("data")?, data);
    Ok(())
}

async fn vector_order(db: &Connection) -> laravel::Result<()> {
    db.query(
        "CREATE documents:1 SET embedding = [1, 0];
         CREATE documents:2 SET embedding = [0, 1];
         CREATE documents:3;
         CREATE documents:4 SET embedding = NULL;
         CREATE documents:5 SET embedding = [-1, 0]",
    )
    .statement()
    .await?;
    let documents = db.table("documents");
    let query = [1.0_f32, 0.0];
    let distance = col("embedding").cosine_distance(query);
    let nearest = documents
        .clone()
        .order_by(distance.clone())
        .order_by("id")
        .pluck::<i64>("id")
        .await?;
    let farthest = documents
        .clone()
        .order_by(distance.desc())
        .order_by("id")
        .pluck::<i64>("id")
        .await?;
    assert_eq!(nearest, [1, 2, 5, 3, 4]);
    assert_eq!(farthest, [5, 2, 1, 3, 4]);
    assert_eq!(
        documents.similar_to("embedding", query, 0.0).pluck::<i64>("id").await?,
        [1, 2]
    );
    Ok(())
}

async fn extrema(db: &Connection) -> laravel::Result<()> {
    db.query(
        "CREATE releases:1 SET title = 'Rust', published = d'2025-01-02';
         CREATE releases:2 SET title = 'PHP', published = d'2026-03-01';
         CREATE releases:3 SET title = NULL, published = NULL;
         CREATE releases:4",
    )
    .statement()
    .await?;
    let releases = db.table("releases");
    for (direction, date, title) in [
        (
            "ASC",
            releases.min::<Timestamp>("published").await?,
            releases.min::<String>("title").await?,
        ),
        (
            "DESC",
            releases.max::<Timestamp>("published").await?,
            releases.max::<String>("title").await?,
        ),
    ] {
        let first = |field: &str| {
            db.query(db::AssertSqlSafe(format!(
                "SELECT VALUE {field} FROM releases WHERE {field} IS NOT NONE AND {field} IS NOT NULL
                 ORDER BY {field} {direction} LIMIT 1"
            )))
        };
        assert!(date.is_some() && title.is_some());
        assert_eq!(date, first("published").scalar::<Timestamp>().await?);
        assert_eq!(title, first("title").scalar::<String>().await?);
    }
    let missing = releases.filter(col("title").is_null());
    assert_eq!(missing.count().await?, 2);
    assert_eq!(missing.min::<Timestamp>("published").await?, None);
    assert_eq!(missing.max::<String>("title").await?, None);
    Ok(())
}
