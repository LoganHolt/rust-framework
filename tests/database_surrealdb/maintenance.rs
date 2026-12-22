//! Fail between pages, then resume from the remaining eligible records.

use super::*;
use std::time::Duration;

const BUDGET: Duration = Duration::from_secs(10);

async fn maintenance(db: &Connection) -> laravel::Result<()> {
    db.query(
        "DEFINE TABLE drafts SCHEMALESS;
         DEFINE EVENT audit_deletion ON drafts WHEN $event = 'DELETE' THEN {
             CREATE changes SET draft = $before.id;
             CREATE changes SET draft = $before.id;
         };
         DEFINE EVENT stop_deletion ON drafts WHEN $event = 'DELETE' AND $before.id = drafts:4 THEN {
             THROW 'pause pruning';
         };
         FOR $n IN 1..=7 { CREATE type::record('drafts', $n) SET expired = true; };",
    )
    .statement()
    .await?;

    let expired = db.table("drafts").filter(col("expired").eq(true));
    assert!(expired.delete_in_batches(0, BUDGET).await.is_err());
    assert!(expired.delete_in_batches(2, Duration::ZERO).await.is_err());
    assert!(
        expired
            .clone()
            .order_by("id")
            .delete_in_batches(2, BUDGET)
            .await
            .is_err()
    );
    assert_eq!(expired.count().await?, 7);

    // The second batch rolls back, including any events on its first record.
    assert!(expired.delete_in_batches(2, BUDGET).await.is_err());
    assert_eq!(db.table("changes").count().await?, 4);
    assert_eq!(
        expired.clone().order_by("id").pluck::<i64>("id").await?,
        [3, 4, 5, 6, 7]
    );

    db.query("REMOVE EVENT stop_deletion ON drafts; UPDATE drafts:5 SET expired = false")
        .statement()
        .await?;
    assert_eq!(expired.clone().limit(3).delete_in_batches(2, BUDGET).await?, 3);
    assert_eq!(expired.pluck::<i64>("id").await?, [7]);
    assert_eq!(expired.delete_in_batches(2, BUDGET).await?, 1);
    assert_eq!(expired.delete_in_batches(2, BUDGET).await?, 0);
    assert_eq!(db.table("drafts").pluck::<i64>("id").await?, [5]);
    assert_eq!(db.table("changes").count().await?, 12);
    Ok(())
}

#[cfg(feature = "database-surrealdb-mem")]
#[tokio::test]
async fn interrupted_batches_resume_without_repeating_events() -> laravel::Result<()> {
    let db = connect(ConnectionConfig::new("surreal+mem://test/main"))?;
    maintenance(&db).await
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn interrupted_batches_resume_over_rpc() -> laravel::Result<()> {
    for scheme in ["surreal+ws", "surreal+http"] {
        let mut endpoint = crate::support::surreal_url("prune")?;
        endpoint.set_scheme(scheme).unwrap();
        let db = connect(ConnectionConfig::new(endpoint.to_string()))?;
        maintenance(&db).await?;
        db.close().await;
    }
    Ok(())
}

#[cfg(feature = "database-surrealdb-mem")]
#[tokio::test]
async fn a_timed_out_prune_does_not_keep_the_only_lease() -> laravel::Result<()> {
    let db = connect(ConnectionConfig::new("surreal+mem://test/main").max_connections(1))?;
    db.query("CREATE drafts:1 SET expired = true").statement().await?;
    let tx = db.begin().await?;
    let expired = db.table("drafts").filter(col("expired").eq(true));
    let error = expired
        .delete_in_batches(1, Duration::from_millis(25))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("timed out deleting batches"), "{error:?}");
    tx.rollback().await?;
    assert_eq!(expired.delete_in_batches(1, BUDGET).await?, 1);
    Ok(())
}
