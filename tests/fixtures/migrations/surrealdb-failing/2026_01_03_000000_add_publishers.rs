use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("books", |table| {
            table.string("publisher").nullable();
        })
        .await?;
    tx.query("THROW 'migration stopped'").statement().await?;
    Ok(())
}
