//! Apply both the model's filters and the reader's permissions before ranking.

use super::*;
use laravel::Application;
use laravel::config::search::{EngineConfig, Search};
use laravel::model::model;
use laravel::search::Searchable;

#[model(searchable(embedding(dimensions = 2)))]
pub struct CatalogArticle {
    pub id: i64,
    #[search(full_text)]
    pub title: String,
    #[search(filterable)]
    pub category: String,
}

impl Searchable for CatalogArticle {}

async fn articles(db: &Connection) -> laravel::Result<()> {
    db.query(
        "DEFINE TABLE catalog_articles PERMISSIONS FOR select WHERE visible;
         DEFINE ANALYZER words TOKENIZERS class FILTERS lowercase;
         DEFINE INDEX titles ON catalog_articles FIELDS title FULLTEXT ANALYZER words BM25",
    )
    .statement()
    .await?;
    db.query(
        "CREATE catalog_articles:1 SET category = 'books', title = 'Rust', visible = true, embedding = [1, 0];
         CREATE catalog_articles:2 SET category = 'books', title = 'Rust', visible = true, embedding = [1, 0];
         CREATE catalog_articles:3 SET category = 'books', title = 'PHP', visible = true, embedding = [1, 0];
         CREATE catalog_articles:4 SET category = 'books', title = 'Rust', visible = true, embedding = NONE;
         CREATE catalog_articles:5 SET category = 'music', title = 'Rust', visible = true, embedding = [1, 0];
         CREATE catalog_articles:6 SET category = 'books', title = 'Rust', visible = false, embedding = [1, 0]",
    )
    .statement()
    .await?;
    Ok(())
}

async fn verify(reader: ConnectionConfig) -> laravel::Result<()> {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", reader);
            config.set(Search {
                engine: EngineConfig::Database,
                ..Search::default()
            });
        })
        .with_services(|app| {
            app.search().embed_with(|texts: Vec<String>| async move {
                Ok(texts.iter().map(|_| db::Vector::from(vec![1.0, 0.0])).collect())
            });
        })
        .create();

    app.scope(async || {
        let books = CatalogArticle::search("rust")
            .hybrid()
            .filter(CatalogArticle::category.eq("books"));
        let (ids, statements) = crate::support::statements(async || books.keys().await).await?;
        assert_eq!(statements.len(), 1, "{statements:?}");
        assert!(!statements[0].contains("articles") && !statements[0].contains("rust"));
        assert_eq!(ids, [2, 1, 4, 3]);
        assert_eq!(books.clone().limit(1).keys().await?, [2]);
        assert_eq!(books.weights(1.0, 2.0).keys().await?, [2, 1, 3, 4]);
        assert!(
            CatalogArticle::search("rust")
                .hybrid()
                .filter(CatalogArticle::category.eq("none"))
                .keys()
                .await?
                .is_empty()
        );
        assert_eq!(
            CatalogArticle::search("nohit")
                .hybrid()
                .filter(CatalogArticle::category.eq("books"))
                .keys()
                .await?,
            [3, 2, 1]
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn hybrid_ranking_filters_each_list_and_breaks_ties_by_key() -> laravel::Result<()> {
    for scheme in ["surreal+ws", "surreal+http"] {
        let mut url = crate::support::surreal_url("hybrid")?;
        url.set_scheme(scheme).unwrap();
        let db = connect(ConnectionConfig::new(url.to_string()))?;
        crate::support::surreal_fixture(articles(&db)).await?;
        verify(auth::reader_config(&db, url).await?).await?;
        db.close().await;
    }
    Ok(())
}
