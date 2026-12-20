//! Directed edges with bound record identities, on the same query path as inserts.

use super::Values;
use super::compile::Statement;
use super::execute::require_row;
use crate::Result;
use crate::db::{__query_default_connection, Connection, Query, RecordId, Row, Transaction};

/// Connect two SurrealDB records through a named edge and return the saved edge.
/// Reusing the edge ID with the same endpoints updates its attributes.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db::{self, RecordId, values};
///
/// let reader = RecordId::new("readers", 1);
/// let book = RecordId::new("books", 7);
/// let review = RecordId::new("reviews", "first");
/// let row = db::relate(&reader, &review, &book, values! { stars: 5 }).await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails on other drivers, if the attributes set `id`, `in` or `out`,
/// or if the database rejects the edge.
#[track_caller]
pub fn relate(
    from: &RecordId,
    edge: &RecordId,
    to: &RecordId,
    attributes: Values,
) -> impl Future<Output = Result<Row>> + use<> {
    insert(__query_default_connection(), from, edge, to, attributes)
}

impl Connection {
    /// [Relate](relate) two SurrealDB records on this connection.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`relate`].
    #[track_caller]
    pub fn relate(
        &self,
        from: &RecordId,
        edge: &RecordId,
        to: &RecordId,
        attributes: Values,
    ) -> impl Future<Output = Result<Row>> + use<> {
        insert(self.query(""), from, edge, to, attributes)
    }
}

impl Transaction<'_> {
    /// [Relate](relate) two SurrealDB records in this transaction.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`relate`].
    #[track_caller]
    pub fn relate<'a>(
        &'a mut self,
        from: &RecordId,
        edge: &RecordId,
        to: &RecordId,
        attributes: Values,
    ) -> impl Future<Output = Result<Row>> + use<'a> {
        insert(self.query(""), from, edge, to, attributes)
    }
}

#[track_caller]
#[expect(
    clippy::needless_pass_by_value,
    reason = "callers pass inline values! just as they do for an update"
)]
fn insert<'a>(
    query: Query<'a>,
    from: &RecordId,
    edge: &RecordId,
    to: &RecordId,
    attributes: Values,
) -> impl Future<Output = Result<Row>> + use<'a> {
    let query = query.compile(Statement::Relate {
        from,
        edge,
        to,
        attributes: &attributes,
    });
    require_row(query.insert_returning())
}
