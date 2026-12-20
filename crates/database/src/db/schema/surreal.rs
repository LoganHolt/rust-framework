//! Commit schema changes on the writer before waiting for online indexes.

use std::panic::Location;
use std::time::Duration;

use serde_json::Value;
use tokio::time::{sleep, timeout};

use super::{AssertSqlSafe, Connection, Step};
use crate::Result;
use crate::db::SqlSafeStr as _;
use crate::error::{ErrorInternals as _, fail};

#[derive(Debug)]
pub(crate) struct IndexBuild {
    pub(super) name: String,
    pub(super) table: String,
    pub(super) columns: Vec<String>,
    pub(super) unique: bool,
}

/// Keep standalone schema changes atomic over HTTP as well as WebSocket.
/// Concurrent index builds can abort each other's transactions, even in
/// separate databases. Retry the entire change only on a confirmed conflict.
pub(super) async fn run(connection: &Connection, location: &'static Location<'static>, steps: Vec<Step>) -> Result<()> {
    if steps.is_empty() {
        return Ok(());
    }
    let mut batch = String::from("BEGIN TRANSACTION;\n");
    let mut builds = Vec::new();
    for step in steps {
        let sql = match step {
            Step::Sql(sql) => sql,
            Step::SurrealIndex { sql, build } => {
                builds.push(build);
                sql
            }
            Step::Sqlite(_) => unreachable!("SurrealDB never rebuilds SQLite tables"),
        };
        batch.push_str(&sql);
        batch.push_str(";\n");
    }
    batch.push_str("COMMIT TRANSACTION;");
    let sql = AssertSqlSafe(batch).into_sql_str();
    let (attempts, retryable) = connection.retry_policy(12);
    let mut attempt = 1;
    loop {
        match connection.query(sql.clone()).at(location).statement().await {
            Err(error) if attempt < attempts && retryable(&error) => {
                // Stagger builders that otherwise collide again on every attempt.
                let window = 4_u32 << attempt.min(7);
                let delay = 1 + getrandom::u32().unwrap_or(window / 2) % window;
                tokio::time::sleep(std::time::Duration::from_millis(delay.into())).await;
                attempt += 1;
            }
            result => {
                result?;
                break;
            }
        }
    }
    // From here on the definitions are committed. Never replay them if
    // polling fails or an online build encounters an invalid row.
    for build in builds {
        build.wait(connection, location).await.map_err(|e| e.at(location))?;
    }
    Ok(())
}

impl IndexBuild {
    async fn wait(&self, connection: &Connection, location: &'static Location<'static>) -> Result<()> {
        let operation = async {
            let mut delay = Duration::from_millis(10);
            loop {
                let row = connection
                    .query("INFO FOR INDEX $_p1 ON TABLE $_p2")
                    .bind(&self.name)
                    .bind(&self.table)
                    .at(location)
                    .use_write_connection()
                    .select_one()
                    .await?
                    .ok_or_else(|| fail("missing SurrealDB index metadata"))?;
                let state: Value = row.try_get("building")?;
                if self.ready(&state)? {
                    // Verify the definition too. A dropped or replaced index
                    // must not make a migration appear to have succeeded.
                    let indexes = connection.schema().indexes(&self.table).await?;
                    if !indexes.iter().any(|index| {
                        index.name == self.name && index.columns == self.columns && index.unique == self.unique
                    }) {
                        return Err(fail(format!(
                            "the definition of SurrealDB index `{}` changed during the build",
                            self.name
                        )));
                    }
                    return Ok(());
                }
                sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(1));
            }
        };
        timeout(Duration::from_secs(300), operation).await.map_err(|_| {
            fail(format!(
                "timed out waiting for SurrealDB index `{}` on `{}`. Check its status before trying again",
                self.name, self.table
            ))
        })?
    }

    fn ready(&self, state: &Value) -> Result<bool> {
        match state["status"].as_str() {
            Some("ready") => Ok(state["pending"].as_u64().unwrap_or(0) == 0
                && state["armed_shards"].as_u64().unwrap_or(0) == 0
                && state["compacting"] != true),
            Some("started" | "cleaning" | "indexing") => Ok(false),
            // The server's error text can contain the conflicting record and value.
            Some("error" | "aborted") => Err(fail(format!(
                "SurrealDB could not build index `{}` on `{}`. Inspect it with INFO FOR INDEX before rebuilding",
                self.name, self.table
            ))),
            _ => Err(fail("unknown SurrealDB index build status")),
        }
    }
}
