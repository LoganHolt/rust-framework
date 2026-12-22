use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("books", |table| {
            table.id();
            table.string("title");
            table.big_integer("copies").unsigned().default(0_i64);
            table.string("note").nullable();
            table.timestamps();
        })
        .await?;
    tx.schema()
        .create("stock_entries", |table| {
            table.id();
            table.big_integer("book_key");
        })
        .await
}
