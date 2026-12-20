//! Delete rows in pages, checking that each row still matches before deleting it.

use std::time::Duration;

use futures_util::TryStreamExt as _;

use super::compile::Statement;
use super::{Builder, On, SourceKind, col};
use crate::Result;
use crate::db::{Connection, Decode, Row, Value};
use crate::error::ErrorInternals as _;

/// An ID we can bind again without knowing the type of the table's primary key.
struct Key(Value<'static>);

impl Decode for Key {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        row.value(&index.into()).map(Self)
    }
}

impl Builder {
    /// Delete matching rows in pages of `size` rows, in order of the table's `id` primary key.
    ///
    /// Each page reads its IDs from the writer and checks the query's filters again when
    /// deleting the rows. A `limit` caps how many IDs the query reads across all pages.
    /// Outside a transaction each page commits separately, so you can run the same query
    /// again after an interruption. Use smaller pages when deletes trigger other writes.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use std::time::Duration;
    /// use laravel::db::{self, col};
    ///
    /// let deleted = db::table("drafts")
    ///     .filter(col("expired").eq(true))
    ///     .delete_in_batches(100, Duration::from_secs(30))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when `size` or `within` is zero, the query can't delete from a single table,
    /// a page fails, or the time runs out. A write in progress when the time runs out may
    /// still reach the database.
    #[track_caller]
    pub fn delete_in_batches(&self, size: u64, within: Duration) -> impl Future<Output = Result<u64>> + use<> {
        self.clone().delete_pages(size, within, |connection, page| async move {
            connection.retry_transaction(5, || page.delete()).await
        })
    }

    /// Delete only the dependents of parents that still matched at deletion time.
    /// The page and its dependents commit together, or roll back together.
    #[track_caller]
    pub(super) fn prune_related<F: Future<Output = Result<()>> + Send>(
        self,
        related: impl Fn(Vec<String>) -> F + Copy + Send + Sync,
    ) -> impl Future<Output = Result<u64>> + Send {
        self.delete_pages(50, Duration::from_secs(30), move |connection, page| async move {
            connection
                .transaction_with_attempts(5, async |_| {
                    let ids = page
                        .prepare(Statement::Delete {
                            query: &page.select,
                            returning_ids: true,
                        })
                        .delete_returning_all_as::<String>()
                        .await?;
                    let count = ids.len() as u64;
                    if count != 0 {
                        related(ids).await?;
                    }
                    Ok(count)
                })
                .await
        })
    }

    #[track_caller]
    fn delete_pages<F: Future<Output = Result<u64>>, Run: Fn(Connection, Builder) -> F>(
        mut self,
        size: u64,
        within: Duration,
        remove: Run,
    ) -> impl Future<Output = Result<u64>> {
        let location = self.call_site();
        let connection = self.on.connection();
        async move {
            let connection = connection?;
            if size == 0 || within.is_zero() {
                return Err(crate::error::fail("a batch needs a positive size and time budget").at(location));
            }
            let limit = self.select.limit.take();
            super::compile::single_table("delete_in_batches", &self.select).map_err(|e| e.at(location))?;
            if !self.select.group_by.is_empty()
                || self.select.lock.is_some()
                || !matches!(self.select.from.0, SourceKind::Table { .. })
            {
                return Err(crate::error::fail("delete_in_batches needs an ungrouped, unlocked table").at(location));
            }
            self.on = On::Connection(connection.clone());
            self.called_at = Some(location);
            let mut candidates = self.clone().select(["id"]).use_write_connection();
            candidates.select.limit = limit;
            let mut pages = candidates.chunk_by_id::<Key>(size, "id");
            let work = async {
                let mut deleted = 0;
                while let Some(ids) = pages.try_next().await? {
                    let page = self.clone().filter(col("id").is_in(ids.into_iter().map(|key| key.0)));
                    deleted += remove(connection.clone(), page).await?;
                }
                Ok(deleted)
            };
            tokio::time::timeout(within, work)
                .await
                .map_err(|_| crate::error::fail("timed out deleting batches of rows").at(location))?
        }
    }
}
