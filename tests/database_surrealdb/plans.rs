//! Compare indexed queries and cursor pages with a scan of the same records.

use super::*;
use jiff::Timestamp;
use laravel::Application;

async fn plans(connection: ConnectionConfig) -> laravel::Result<()> {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection.time_precision(9));
        })
        .create();

    app.scope(async || {
        let db = db::default_connection()?;
        timestamp_bounds(&db).await?;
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

        let one = RecordId::new("items", 1);
        let two = RecordId::new("items", 2);
        let plan = db::query!("EXPLAIN SELECT id FROM items WHERE id = {one}")
            .scalar::<String>()
            .await?
            .unwrap();
        assert!(plan.contains("RecordIdScan"), "{plan}");
        let plan = db::query!("EXPLAIN SELECT id FROM items WHERE id INSIDE [{one}, {two}]")
            .scalar::<String>()
            .await?
            .unwrap();
        assert!(plan.contains("RecordIdScan"), "{plan}");
        assert_eq!(
            db.query("SELECT VALUE id FROM items:1..=2")
                .select_as::<RecordId>()
                .await?,
            [one, two]
        );

        let rows = db.table("items").order_by("seq");
        for (condition, scan) in [
            (
                col("rank").lt(2),
                "SELECT VALUE seq FROM items WITH NOINDEX WHERE rank IS NOT NONE AND rank < 2 ORDER BY seq",
            ),
            (
                col("rank").le(2),
                "SELECT VALUE seq FROM items WITH NOINDEX WHERE rank IS NOT NONE AND rank <= 2 ORDER BY seq",
            ),
            (
                col("rank").gt(1),
                "SELECT VALUE seq FROM items WITH NOINDEX WHERE rank IS NOT NONE AND rank > 1 ORDER BY seq",
            ),
            (
                col("rank").is_in([0, 1, 0]),
                "SELECT VALUE seq FROM items WITH NOINDEX WHERE rank IS NOT NONE AND rank IN [0,1] ORDER BY seq",
            ),
            (
                col("rank").is_not_null(),
                "SELECT VALUE seq FROM items WITH NOINDEX WHERE rank IS NOT NONE ORDER BY seq",
            ),
        ] {
            let expected = db.query(scan).select_as::<i64>().await?;
            assert_eq!(rows.clone().filter(condition).pluck::<i64>("seq").await?, expected);
        }
        for n in [255, 256, 257] {
            let mut ids = (1..=n).rev().collect::<Vec<i64>>();
            ids.extend([1, 1, 2]);
            let scan = db::query!("SELECT VALUE id FROM items WITH NOINDEX WHERE seq < {n} ORDER BY id")
                .select_as::<i64>()
                .await?;
            assert_eq!(scan, (1..=n).collect::<Vec<_>>());
            assert_eq!(
                rows.clone().filter(col("id").is_in(ids)).pluck::<i64>("id").await?,
                scan
            );
        }

        // A missing rank can't serve as a cursor. A filtered query can order by it...
        let ranked = db
            .table("items")
            .select(["rank", "id"])
            .order_by("rank")
            .order_by(col("id").desc());
        assert!(ranked.clone().cursor_paginate::<(Option<i64>, i64)>(17).await.is_err());
        let ranked = ranked.filter(col("rank").is_not_null());
        let scan = db
            .query("SELECT rank, id FROM items WITH NOINDEX WHERE rank IS NOT NONE ORDER BY rank, id DESC")
            .select_as::<(i64, i64)>()
            .await?;
        let mut page = ranked.clone().cursor_paginate::<(i64, i64)>(17).await?;
        let mut pages = vec![page.items().to_vec()];
        while let Some(cursor) = page.next_cursor() {
            assert!(pages.len() <= scan.len().div_ceil(17));
            page = ranked.clone().cursor_paginate::<(i64, i64)>(17).cursor(cursor).await?;
            pages.push(page.items().to_vec());
        }
        assert_eq!(pages.concat(), scan);
        for expected in pages.iter().rev().skip(1) {
            let cursor = page.previous_cursor().unwrap();
            page = ranked.clone().cursor_paginate::<(i64, i64)>(17).cursor(cursor).await?;
            assert_eq!(page.items(), expected);
        }
        assert_eq!(page.previous_cursor(), None);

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
    })
    .await
}

async fn timestamp_bounds(db: &Connection) -> laravel::Result<()> {
    db.schema()
        .create("releases", |table| {
            table.id();
            table.timestamp("published_at").index();
        })
        .await?;
    let cutoff: Timestamp = "2025-01-01T00:00:00Z".parse()?;
    let times: Vec<_> = [-1, 0, 0, 1, 2, 999, 1_000]
        .into_iter()
        .map(|nanos| Timestamp::from_nanosecond(cutoff.as_nanosecond() + nanos))
        .collect::<Result<_, _>>()?;
    let releases = db.table("releases");
    releases
        .clone()
        .insert(
            times
                .iter()
                .zip(1_i64..)
                .map(|(time, id)| values! { id: id, published_at: time })
                .collect::<Vec<_>>(),
        )
        .await?;

    let ordered = releases
        .select(["published_at", "id"])
        .order_by(col("published_at").desc())
        .order_by("id");
    let scan = db
        .query("SELECT published_at, id FROM releases WITH NOINDEX ORDER BY published_at DESC, id")
        .select_as::<(Timestamp, i64)>()
        .await?;
    assert_eq!(scan.iter().map(|(t, _)| *t).rev().collect::<Vec<_>>(), times);
    for &time in &times {
        let actual = ordered
            .clone()
            .filter(col("published_at").le(time))
            .get::<(Timestamp, i64)>()
            .await?;
        assert_eq!(
            actual,
            scan.iter().copied().filter(|(t, _)| *t <= time).collect::<Vec<_>>()
        );
    }

    // A cursor may fall between two writes in the same microsecond...
    let mut page = ordered.clone().cursor_paginate::<(Timestamp, i64)>(2).await?;
    for (index, expected) in scan.chunks(2).enumerate() {
        if index > 0 {
            page = ordered
                .clone()
                .cursor_paginate::<(Timestamp, i64)>(2)
                .cursor(page.next_cursor().unwrap())
                .await?;
        }
        assert_eq!(page.items(), expected);
    }
    assert_eq!(page.next_cursor(), None);
    Ok(())
}

#[cfg(feature = "database-surrealdb-mem")]
#[tokio::test]
async fn compound_index_bounds_and_repeated_ids_match_a_scan() -> laravel::Result<()> {
    plans(ConnectionConfig::new("surreal+mem://test/main")).await
}

#[tokio::test]
#[ignore = "requires a disposable 4.1 server in LARAVEL_TEST_SURREALDB_URL"]
async fn compound_index_bounds_and_repeated_ids_over_rpc() -> laravel::Result<()> {
    for scheme in ["surreal+ws", "surreal+http"] {
        let mut url = crate::support::surreal_url("plans")?;
        url.set_scheme(scheme).unwrap();
        crate::support::surreal_fixture(plans(ConnectionConfig::new(url.to_string()))).await?;
    }
    Ok(())
}
