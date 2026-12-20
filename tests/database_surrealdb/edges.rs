//! Many-to-many relations backed by directed edges.

use super::*;
use laravel::Application;
use laravel::model::{BelongsToMany, Relation, create, join_row, joined, model};

#[model]
pub struct Reader {
    pub id: i64,
    pub name: String,
    #[belongs_to_many(edge = "out")]
    pub books: BelongsToMany<Book, Review>,
}

#[model]
pub struct Book {
    pub id: i64,
    pub title: String,
    #[belongs_to_many(table = "reviews", edge = "in")]
    pub readers: BelongsToMany<Reader>,
}

#[join_row(table = "reviews")]
pub struct Review {
    #[default]
    pub stars: i64,
}

fn app(url: &str) -> Application {
    let connection = ConnectionConfig::new(url);
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .create()
}

async fn edges(url: &str, interactive: bool) -> laravel::Result<()> {
    app(url)
        .scope(async || {
            let db = db::default_connection()?;
            db.schema()
                .create("readers", |table| {
                    table.id();
                    table.string("name");
                })
                .await?;
            db.schema()
                .create("books", |table| {
                    table.id();
                    table.string("title");
                })
                .await?;
            db.schema()
                .create("reviews", |table| {
                    table.relation("readers", "books");
                    table.big_integer("stars").default(0);
                    table.unique(["in", "out"]);
                })
                .await?;

            let ann = create!(Reader { name: "Ann" }).await?;
            let sam = create!(Reader { name: "Sam" }).await?;
            let first = create!(Book { title: "First" }).await?;
            let second = create!(Book { title: "Second" }).await?;

            ann.books().attach((&first, joined!(Review { stars: 4 }))).await?;
            assert!(ann.books().attach(&first).await.is_err());
            assert!(sam.books().attach([first.id, 9999]).await.is_err());
            assert_eq!(db.table("reviews").count().await?, 1);
            second.readers().attach(&sam).await?;
            assert_eq!(ann.books().joined().find_or_fail(first.id).await?.join.stars, 4);
            assert_eq!(first.readers().get().await?[0].name, "Ann");
            assert_eq!(sam.books().get().await?[0].title, "Second");
            ann.books()
                .update_join_row(&first, joined!(Review { stars: 5 }))
                .await?;
            let ids = db
                .table("reviews")
                .filter(col("stars").eq(5))
                .select(["in", "out"])
                .sole::<(RecordId, RecordId)>()
                .await?;
            assert_eq!(
                ids,
                (RecordId::new("readers", ann.id), RecordId::new("books", first.id))
            );

            let changes = ann.books().sync([&first, &second]).await?;
            assert_eq!(changes.attached, [second.id]);
            assert!(changes.detached.is_empty());
            let books = Book::query()
                .with(Book::readers.query(|q| q.order_by(Reader::name)))
                .with_count(Book::readers)
                .order_by(Book::id)
                .get()
                .await?;
            assert_eq!(books[0].readers.count(), 1);
            assert_eq!(books[1].readers.count(), 2);
            assert_eq!(
                books[1].readers.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
                ["Ann", "Sam"]
            );
            assert_eq!(Reader::query().has(Reader::books).count().await?, 2);
            let reader = RecordId::new("readers", ann.id);
            let titles = db::query!("SELECT VALUE array::sort(->reviews->books.title) FROM ONLY {reader}")
                .select_one()
                .await?
                .unwrap()
                .try_get::<serde_json::Value>(0)?;
            assert_eq!(titles, serde_json::json!(["First", "Second"]));

            if interactive {
                let outcome: laravel::Result<()> = db
                    .transaction(async |_| {
                        assert_eq!(ann.books().detach(&second).await?, 1);
                        ann.books().attach(9999).await
                    })
                    .await;
                assert!(outcome.is_err());
                assert_eq!(ann.books().count().await?, 2);
            }
            assert_eq!(second.readers().toggle([&sam]).await?.detached, [sam.id]);
            assert_eq!(Reader::query().has(Reader::books).count().await?, 1);
            assert_eq!(ann.books().detach(&second).await?, 1);
            assert_eq!(Book::destroy([first.id]).await?, 1);
            assert_eq!(db.table("reviews").count().await?, 0);
            Ok(())
        })
        .await
}

#[cfg(feature = "database-surrealdb-mem")]
#[tokio::test]
async fn models_follow_edges_in_both_directions() -> laravel::Result<()> {
    edges("surreal+mem://test/main", true).await
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn models_follow_edges_over_rpc() -> laravel::Result<()> {
    for scheme in ["surreal+ws", "surreal+http"] {
        let mut url = crate::support::surreal_url("edges")?;
        url.set_scheme(scheme).unwrap();
        crate::support::surreal_fixture(edges(url.as_str(), scheme == "surreal+ws")).await?;
    }
    Ok(())
}

#[cfg(feature = "database-sqlite")]
#[tokio::test]
async fn an_edge_cannot_fall_back_to_an_ordinary_join() -> laravel::Result<()> {
    app("sqlite::memory:")
        .scope(async || {
            let db = db::default_connection()?;
            db.schema()
                .create("readers", |table| {
                    table.id();
                    table.string("name");
                })
                .await?;
            let reader = create!(Reader { name: "Ann" }).await?;
            let error = reader.books().attach(1).await.unwrap_err();
            assert!(error.to_string().contains("SurrealDB connection"), "{error:?}");
            assert!(reader.books().query().to_sql().is_err());
            Ok(())
        })
        .await
}
