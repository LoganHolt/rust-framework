//! Typed, table-qualified SurrealDB record identities.

use std::fmt;

use serde::{Deserialize, Serialize};
use surrealdb::types::{RecordId as NativeId, RecordIdKey, ToSql};
use uuid::Uuid;

use super::{Decode, Nullable, Row, Value, driver::DriverRow};
use crate::error::fail;

/// A SurrealDB record identity. A UUID and its string representation are distinct keys.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct RecordId {
    table: String,
    key: RecordKey,
}

/// The scalar key of a [`RecordId`]. Compound and range IDs cannot be decoded as scalar keys.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum RecordKey {
    /// A signed integer.
    Number(i64),
    /// A string, including ULIDs.
    String(String),
    /// A native UUID.
    Uuid(Uuid),
}

impl RecordId {
    /// Build an identity, preserving the key type. Bind it as a value in a query.
    #[must_use]
    pub fn new(table: impl Into<String>, key: impl Into<RecordKey>) -> Self {
        Self {
            table: table.into(),
            key: key.into(),
        }
    }

    /// The table containing the record.
    #[must_use]
    pub fn table(&self) -> &str {
        &self.table
    }

    /// The key within its table.
    #[must_use]
    pub const fn key(&self) -> &RecordKey {
        &self.key
    }

    pub(crate) fn native(&self) -> NativeId {
        let key = match &self.key {
            RecordKey::Number(n) => RecordIdKey::Number(*n),
            RecordKey::String(s) => RecordIdKey::String(s.clone()),
            RecordKey::Uuid(id) => RecordIdKey::Uuid((*id).into()),
        };
        NativeId::new(self.table.clone(), key)
    }

    pub(crate) fn from_native(id: &NativeId) -> crate::Result<Self> {
        let key = match &id.key {
            RecordIdKey::Number(n) => RecordKey::Number(*n),
            RecordIdKey::String(s) => RecordKey::String(s.clone()),
            RecordIdKey::Uuid(uuid) => RecordKey::Uuid(uuid.into_inner()),
            _ => {
                return Err(fail(
                    "a compound or range record ID cannot be decoded as a scalar RecordId",
                ));
            }
        };
        Ok(Self::new(id.table.as_str(), key))
    }
}

impl fmt::Display for RecordId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.native().to_sql())
    }
}

impl From<i64> for RecordKey {
    fn from(value: i64) -> Self {
        Self::Number(value)
    }
}

impl From<i32> for RecordKey {
    fn from(value: i32) -> Self {
        Self::Number(i64::from(value))
    }
}

impl From<Uuid> for RecordKey {
    fn from(value: Uuid) -> Self {
        Self::Uuid(value)
    }
}

impl From<crate::str::Ulid> for RecordKey {
    fn from(value: crate::str::Ulid) -> Self {
        Self::String(value.to_string())
    }
}

impl From<String> for RecordKey {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for RecordKey {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl Nullable for RecordId {
    fn null() -> Value<'static> {
        Value::RecordId(None)
    }
}

impl From<RecordId> for Value<'_> {
    fn from(id: RecordId) -> Self {
        Self::RecordId(Some(Box::new(id)))
    }
}

impl From<&RecordId> for Value<'_> {
    fn from(id: &RecordId) -> Self {
        id.clone().into()
    }
}

impl From<&&RecordId> for Value<'_> {
    fn from(id: &&RecordId) -> Self {
        (*id).into()
    }
}

impl Decode for RecordId {
    fn decode(row: &Row, index: usize) -> crate::Result<Self> {
        match &row.0 {
            DriverRow::SurrealDb(inner) => inner.decode_record_id(index),
            #[cfg(any(
                feature = "database-postgres",
                feature = "database-mysql",
                feature = "database-sqlite"
            ))]
            _ => Err(fail("record IDs require a SurrealDB connection")),
        }
    }
}
