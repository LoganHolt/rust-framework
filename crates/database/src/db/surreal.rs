//! Bind and decode objects that use the SurrealDB SDK's field names and native types.

use std::borrow::Borrow;
use std::fmt;
use std::sync::Arc;

use surrealdb::types::{SurrealValue, Value as Native};

use super::{
    FromRow, Nullable, Row, Value,
    driver::{DriverRow, surreal::SurrealRow},
};

impl Row {
    pub(super) fn surreal(&self) -> crate::Result<&SurrealRow> {
        match &self.0 {
            DriverRow::SurrealDb(inner) => Ok(inner),
            #[cfg(any(
                feature = "database-postgres",
                feature = "database-mysql",
                feature = "database-sqlite"
            ))]
            _ => Err(crate::error::fail(
                "native SurrealDB values require a SurrealDB connection",
            )),
        }
    }
}

/// Bind a value or decode an entire row using the SurrealDB SDK's `SurrealValue` implementation.
///
/// Use this when a struct already maps to a SurrealDB object with native record links.
/// Field names follow `#[surreal(rename = "...")]` on the struct. A `SELECT VALUE` query
/// decodes the selected value itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Surreal<T>(pub T);

impl<T: SurrealValue> FromRow for Surreal<T> {
    fn from_row(row: &Row) -> crate::Result<Self> {
        row.surreal()?.decode_native().map(Self)
    }
}

impl<T: SurrealValue> Nullable for Surreal<T> {
    fn null() -> Value<'static> {
        Value::Surreal(None)
    }
}

impl<T: SurrealValue> From<Surreal<T>> for Value<'_> {
    fn from(value: Surreal<T>) -> Self {
        match value.0.into_value() {
            Native::None => Self::Surreal(None),
            // Erase the SDK type here so application futures stay within rustc's recursion limit...
            value => Self::Surreal(Some(EncodedSurreal(Arc::new(value)))),
        }
    }
}

impl<T: SurrealValue + Clone> From<&Surreal<T>> for Value<'_> {
    fn from(value: &Surreal<T>) -> Self {
        value.clone().into()
    }
}

impl<T: SurrealValue + Clone> From<&&Surreal<T>> for Value<'_> {
    fn from(value: &&Surreal<T>) -> Self {
        (*value).into()
    }
}

/// Bind an elapsed time as a native SurrealDB `duration`.
impl From<std::time::Duration> for Value<'_> {
    fn from(elapsed: std::time::Duration) -> Self {
        let native = Native::Duration(surrealdb::types::Duration::from_std(elapsed));
        Self::Surreal(Some(EncodedSurreal(Arc::new(native))))
    }
}

impl Nullable for std::time::Duration {
    fn null() -> Value<'static> {
        Value::Surreal(None)
    }
}

/// Read a native SurrealDB `duration` column. The SQL drivers have no such type.
impl super::Decode for std::time::Duration {
    fn decode(row: &Row, index: usize) -> crate::Result<Self> {
        row.surreal()?.decode_duration(index)
    }
}

/// A native SurrealDB value, encoded by [`Surreal`].
#[derive(Clone)]
pub struct EncodedSurreal(Arc<dyn Borrow<Native> + Send + Sync>);

impl EncodedSurreal {
    pub(super) fn value(&self) -> &Native {
        self.0.as_ref().borrow()
    }
}

impl fmt::Debug for EncodedSurreal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodedSurreal").finish_non_exhaustive()
    }
}

impl PartialEq for EncodedSurreal {
    fn eq(&self, other: &Self) -> bool {
        self.value() == other.value()
    }
}

#[cfg(all(test, feature = "database-surrealdb-mem"))]
mod tests {
    use super::*;
    use crate::config::database::{ConnectionConfig, Database};
    use crate::db::DatabaseManager;
    use surrealdb::types::RecordId;

    #[derive(Clone, Debug, PartialEq, SurrealValue)]
    struct Edition {
        #[surreal(rename = "relatedBooks")]
        related: Vec<RecordId>,
        title: String,
    }

    #[tokio::test]
    async fn sdk_objects_keep_their_field_names_and_record_links() -> crate::Result<()> {
        let db = DatabaseManager::new(&Database::default(), std::env::temp_dir())
            .connect(ConnectionConfig::new("surreal+mem://test/library"))?;
        let book = Surreal(Edition {
            related: vec![RecordId::new("books", 1_i64), RecordId::new("books", "1")],
            title: "Collected works".into(),
        });
        db.query("CREATE editions:1 CONTENT $edition")
            .bind_named("edition", &book)
            .statement()
            .await?;
        let row = db
            .query("SELECT title, relatedBooks FROM ONLY editions:1")
            .select_one_as::<Surreal<Edition>>()
            .await?
            .unwrap();
        assert_eq!(row, book);

        let edition = db
            .query("SELECT VALUE { title: title, relatedBooks: relatedBooks } FROM ONLY editions:1")
            .select_one_as::<Surreal<Edition>>()
            .await?;
        assert_eq!(edition.as_ref(), Some(&book));

        let links = db
            .query("SELECT VALUE relatedBooks FROM ONLY editions:1")
            .select_one_as::<Surreal<Vec<RecordId>>>()
            .await?;
        assert_eq!(links, Some(Surreal(book.0.related)));

        let title = db
            .query("RETURN 'Collected works'")
            .select_one_as::<Surreal<String>>()
            .await?;
        assert_eq!(title, Some(Surreal(book.0.title)));

        let err = db
            .query("RETURN { title: 'private', relatedBooks: ['untyped'] }")
            .select_as::<Surreal<Edition>>()
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Edition"));
        assert!(!err.to_string().contains("private"));
        Ok(())
    }
}
