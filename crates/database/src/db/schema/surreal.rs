//! Commit schema changes on the writer before waiting for online indexes.

use std::panic::Location;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio::time::{sleep, timeout};

use super::{AssertSqlSafe, Change, Connection, On, Operation, Schema, Step};
use crate::Result;
use crate::db::{SqlSafeStr, SqlStr};
use crate::error::{ErrorInternals as _, fail};

#[derive(Debug, Clone)]
pub(crate) enum Definition {
    Analyzer {
        name: String,
        rules: SqlStr,
    },
    Function {
        name: String,
        arguments: SqlStr,
        body: SqlStr,
        permissions: SqlStr,
    },
    Event {
        table: String,
        name: String,
        condition: SqlStr,
        body: SqlStr,
    },
    View {
        name: String,
        query: SqlStr,
        permissions: SqlStr,
    },
    Rebuild {
        table: String,
        name: String,
        online: bool,
    },
}

impl<'a> Schema<'a> {
    /// Define a SurrealDB analyzer for use by one or more full-text indexes.
    /// Pass trusted SurrealQL, such as `"TOKENIZERS class FILTERS lowercase"`.
    #[track_caller]
    pub fn create_analyzer(self, name: impl Into<String>, rules: impl SqlSafeStr) -> Change<'a> {
        self.change(Operation::Surreal(Definition::Analyzer {
            name: name.into(),
            rules: rules.into_sql_str(),
        }))
    }

    /// Define a SurrealDB function that runs with the caller's permissions.
    ///
    /// Pass a name like `"books::label"` without `fn::`, the arguments without parentheses,
    /// the function body without braces, and an explicit permissions clause like `"NONE"`.
    /// Use a native definition for a function that needs `SECURITY DEFINER`.
    #[track_caller]
    pub fn create_function(
        self,
        name: impl Into<String>,
        arguments: impl SqlSafeStr,
        body: impl SqlSafeStr,
        permissions: impl SqlSafeStr,
    ) -> Change<'a> {
        self.change(Operation::Surreal(Definition::Function {
            name: name.into(),
            arguments: arguments.into_sql_str(),
            body: body.into_sql_str(),
            permissions: permissions.into_sql_str(),
        }))
    }

    /// Define a SurrealDB event on an existing table. Pass the `WHEN` expression
    /// and the body of the `THEN` block as trusted SurrealQL.
    #[track_caller]
    pub fn create_event(
        self,
        table: impl Into<String>,
        name: impl Into<String>,
        condition: impl SqlSafeStr,
        body: impl SqlSafeStr,
    ) -> Change<'a> {
        self.change(Operation::Surreal(Definition::Event {
            table: table.into(),
            name: name.into(),
            condition: condition.into_sql_str(),
            body: body.into_sql_str(),
        }))
    }

    /// Define a SurrealDB materialized view from a `SELECT` and explicit permissions,
    /// such as `"NONE"` or `"FOR select WHERE published"`. The view has its own
    /// permissions, independent of its source tables.
    #[track_caller]
    pub fn create_view(
        self,
        name: impl Into<String>,
        query: impl SqlSafeStr,
        permissions: impl SqlSafeStr,
    ) -> Change<'a> {
        self.change(Operation::Surreal(Definition::View {
            name: name.into(),
            query: query.into_sql_str(),
            permissions: permissions.into_sql_str(),
        }))
    }

    /// Rebuild an existing SurrealDB index synchronously.
    #[track_caller]
    pub fn rebuild_index(self, table: impl Into<String>, name: impl Into<String>) -> Change<'a> {
        self.change(Operation::Surreal(Definition::Rebuild {
            table: table.into(),
            name: name.into(),
            online: false,
        }))
    }

    /// Rebuild an existing SurrealDB index concurrently and wait for it to be ready.
    /// Call this on a connection outside a transaction.
    #[track_caller]
    pub fn rebuild_index_online(self, table: impl Into<String>, name: impl Into<String>) -> Change<'a> {
        self.change(Operation::Surreal(Definition::Rebuild {
            table: table.into(),
            name: name.into(),
            online: true,
        }))
    }

    /// Wait for an existing SurrealDB index to finish building on the writer.
    ///
    /// # Errors
    ///
    /// Fails inside a transaction, on other drivers, when the index is missing,
    /// when the build fails or the deadline expires, or if the status can't be read.
    #[track_caller]
    pub fn wait_for_index(
        self,
        table: impl Into<String>,
        name: impl Into<String>,
        within: Duration,
    ) -> BoxFuture<'a, Result<()>> {
        let build = IndexBuild {
            name: name.into(),
            table: table.into(),
            expected: None,
        };
        let location = Location::caller();
        Box::pin(async move {
            match self.on {
                On::Connection(db) if db.driver().is_surrealdb() && !db.in_transaction() => build
                    .wait(db, location, within)
                    .await
                    .map_err(|error| error.at(location)),
                _ => Err(fail("wait for a SurrealDB index on a connection outside a transaction").at(location)),
            }
        })
    }
}

#[derive(Debug)]
pub(crate) struct IndexBuild {
    pub(super) name: String,
    pub(super) table: String,
    pub(super) expected: Option<(Vec<String>, &'static str)>,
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
    connection
        .retry_transaction(12, || connection.query(sql.clone()).at(location).statement())
        .await?;
    // A failed build can't roll back the definitions, which have already committed...
    for build in builds {
        build
            .wait(connection, location, Duration::from_secs(300))
            .await
            .map_err(|e| e.at(location))?;
    }
    Ok(())
}

impl IndexBuild {
    async fn definition(&self, db: &Connection, at: &'static Location<'static>) -> Result<(Vec<String>, String)> {
        let definition = db
            .query("RETURN (INFO FOR TABLE $_p1 STRUCTURE).indexes[WHERE name = $_p2]")
            .bind(&self.table)
            .bind(&self.name)
            .at(at)
            .use_write_connection()
            .select_one()
            .await?
            .ok_or_else(|| fail(format!("missing SurrealDB index `{}` on `{}`", self.name, self.table)))?;
        let columns: Vec<String> = serde_json::from_value(definition.try_get("cols")?)?;
        let kind: String = definition.try_get("index")?;
        if let Some((fields, algorithm)) = &self.expected
            && (fields != &columns || kind.split_ascii_whitespace().next().unwrap_or_default() != *algorithm)
        {
            return Err(self.changed());
        }
        Ok((columns, kind))
    }

    fn changed(&self) -> crate::Error {
        fail(format!(
            "the definition of SurrealDB index `{}` changed during the build",
            self.name
        ))
    }

    async fn wait(
        &self,
        connection: &Connection,
        location: &'static Location<'static>,
        within: Duration,
    ) -> Result<()> {
        let operation = async {
            let expected = self.definition(connection, location).await?;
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
                    if self.definition(connection, location).await? != expected {
                        return Err(self.changed());
                    }
                    return Ok(());
                }
                sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(1));
            }
        };
        timeout(within, operation).await.map_err(|_| {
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
            // The server's error text may include the conflicting record and value...
            Some("error" | "aborted") => Err(fail(format!(
                "SurrealDB could not build index `{}` on `{}`. Inspect it with INFO FOR INDEX before rebuilding",
                self.name, self.table
            ))),
            _ => Err(fail("unknown SurrealDB index build status")),
        }
    }
}
