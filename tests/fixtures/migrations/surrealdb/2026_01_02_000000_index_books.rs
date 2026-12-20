use laravel::db::Connection;

pub async fn migrate(db: &Connection) -> laravel::Result<()> {
    db.schema()
        .alter("books", |table| {
            table.unique("title");
        })
        .await
}
