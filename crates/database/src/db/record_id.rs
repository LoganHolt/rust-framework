//! Typed, table-qualified SurrealDB record identities.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Bound;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use surrealdb::types::{
    Array, Datetime, Number, Object, RecordId as NativeId, RecordIdKey, RecordIdKeyRange, ToSql, Value as Native,
};
use uuid::Uuid;

use super::{Decode, Nullable, Row, Value};
use crate::error::fail;

/// A SurrealDB record identity. A UUID and its string representation are distinct keys.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct RecordId {
    table: String,
    key: RecordKey,
}

/// The key of a [`RecordId`] within its table.
///
/// A compound key gives a record a composite identity, such as `readings:['north', 3]`.
/// A range key selects every record between two keys, such as `readings:['north', 1]..['north', 9]`.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum RecordKey {
    /// A signed integer.
    Number(i64),
    /// A string, including ULIDs.
    String(String),
    /// A native UUID.
    Uuid(Uuid),
    /// An ordered list of parts. SurrealDB sorts records by each part in turn.
    Array(Vec<RecordKeyPart>),
    /// Named parts. SurrealDB orders the names alphabetically.
    Object(BTreeMap<String, RecordKeyPart>),
    /// Every key between two bounds. Use it as a query target, not as a stored identity.
    Range(Box<RecordKeyRange>),
}

/// One part of a compound [`RecordKey`].
///
/// Floats, decimals and durations are not supported here because they have no exact equality.
/// Bind such a key with the SDK's own record ID in [`Surreal`](super::Surreal) instead.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum RecordKeyPart {
    /// A boolean.
    Bool(bool),
    /// A signed integer.
    Number(i64),
    /// A string.
    String(String),
    /// A native UUID.
    Uuid(Uuid),
    /// An instant, stored as a native datetime.
    Timestamp(Timestamp),
    /// A link to another record.
    Record(RecordId),
    /// A nested list of parts.
    Array(Vec<Self>),
    /// Nested named parts.
    Object(BTreeMap<String, Self>),
}

/// The bounds of a [`RecordKey::Range`]. Either end may be open.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct RecordKeyRange {
    /// The first key in the range.
    pub start: Bound<RecordKey>,
    /// The last key in the range.
    pub end: Bound<RecordKey>,
}

impl RecordKeyRange {
    /// A range between two bounds.
    #[must_use]
    pub const fn new(start: Bound<RecordKey>, end: Bound<RecordKey>) -> Self {
        Self { start, end }
    }
}

fn unsupported_key_part() -> crate::Error {
    fail(
        "a compound record key may hold booleans, integers, strings, UUIDs, datetimes, record links, lists and objects",
    )
}

fn datetime_out_of_range() -> crate::Error {
    fail("a record key datetime is outside the range SurrealDB stores")
}

impl RecordKeyPart {
    fn native(&self) -> crate::Result<Native> {
        Ok(match self {
            Self::Bool(flag) => Native::Bool(*flag),
            Self::Number(number) => Native::Number(Number::Int(*number)),
            Self::String(text) => Native::String(text.clone()),
            Self::Uuid(uuid) => Native::Uuid((*uuid).into()),
            Self::Timestamp(instant) => {
                let datetime =
                    Datetime::from_timestamp(instant.as_second(), instant.subsec_nanosecond().unsigned_abs())
                        .ok_or_else(datetime_out_of_range)?;
                Native::Datetime(datetime)
            }
            Self::Record(id) => Native::RecordId(id.native()?),
            Self::Array(parts) => Native::Array(native_array(parts)?),
            Self::Object(parts) => Native::Object(native_object(parts)?),
        })
    }

    fn from_native(value: &Native) -> crate::Result<Self> {
        Ok(match value {
            Native::Bool(flag) => Self::Bool(*flag),
            Native::Number(
                Number::Float(_) | Number::F32(_) | Number::F16(_) | Number::Decimal(_) | Number::BigDecimal(_),
            ) => return Err(unsupported_key_part()),
            Native::Number(number) => Self::Number(number.to_int().ok_or_else(unsupported_key_part)?),
            Native::String(text) => Self::String(text.clone()),
            Native::Uuid(uuid) => Self::Uuid(uuid.into_inner()),
            Native::Datetime(datetime) => {
                let instant = datetime.into_inner();
                Self::Timestamp(Timestamp::new(
                    instant.timestamp(),
                    instant.timestamp_subsec_nanos() as i32,
                )?)
            }
            Native::RecordId(id) => Self::Record(RecordId::from_native(id)?),
            Native::Array(parts) => Self::Array(parts_from_native_array(parts)?),
            Native::Object(parts) => Self::Object(parts_from_native_object(parts)?),
            _ => return Err(unsupported_key_part()),
        })
    }
}

fn native_array(parts: &[RecordKeyPart]) -> crate::Result<Array> {
    let values = parts
        .iter()
        .map(RecordKeyPart::native)
        .collect::<crate::Result<Vec<_>>>()?;
    Ok(Array::from(values))
}

fn native_object(parts: &BTreeMap<String, RecordKeyPart>) -> crate::Result<Object> {
    let mut fields = BTreeMap::new();
    for (name, part) in parts {
        fields.insert(name.clone(), part.native()?);
    }
    Ok(Object::from(fields))
}

fn parts_from_native_array(parts: &Array) -> crate::Result<Vec<RecordKeyPart>> {
    parts.iter().map(RecordKeyPart::from_native).collect()
}

fn parts_from_native_object(parts: &Object) -> crate::Result<BTreeMap<String, RecordKeyPart>> {
    let mut fields = BTreeMap::new();
    for (name, value) in parts.iter() {
        fields.insert(name.clone(), RecordKeyPart::from_native(value)?);
    }
    Ok(fields)
}

fn native_bound(bound: &Bound<RecordKey>) -> crate::Result<Bound<RecordIdKey>> {
    Ok(match bound {
        Bound::Included(key) => Bound::Included(key.native()?),
        Bound::Excluded(key) => Bound::Excluded(key.native()?),
        Bound::Unbounded => Bound::Unbounded,
    })
}

fn bound_from_native(bound: Bound<&RecordIdKey>) -> crate::Result<Bound<RecordKey>> {
    Ok(match bound {
        Bound::Included(key) => Bound::Included(RecordKey::from_native(key)?),
        Bound::Excluded(key) => Bound::Excluded(RecordKey::from_native(key)?),
        Bound::Unbounded => Bound::Unbounded,
    })
}

impl RecordKey {
    fn native(&self) -> crate::Result<RecordIdKey> {
        Ok(match self {
            Self::Number(number) => RecordIdKey::Number(*number),
            Self::String(text) => RecordIdKey::String(text.clone()),
            Self::Uuid(uuid) => RecordIdKey::Uuid((*uuid).into()),
            Self::Array(parts) => RecordIdKey::Array(native_array(parts)?),
            Self::Object(parts) => RecordIdKey::Object(native_object(parts)?),
            Self::Range(range) => RecordIdKey::Range(Box::new(RecordIdKeyRange {
                start: native_bound(&range.start)?,
                end: native_bound(&range.end)?,
            })),
        })
    }

    fn from_native(key: &RecordIdKey) -> crate::Result<Self> {
        Ok(match key {
            RecordIdKey::Number(number) => Self::Number(*number),
            RecordIdKey::String(text) => Self::String(text.clone()),
            RecordIdKey::Uuid(uuid) => Self::Uuid(uuid.into_inner()),
            RecordIdKey::Array(parts) => Self::Array(parts_from_native_array(parts)?),
            RecordIdKey::Object(parts) => Self::Object(parts_from_native_object(parts)?),
            RecordIdKey::Range(range) => Self::Range(Box::new(RecordKeyRange {
                start: bound_from_native(range.start())?,
                end: bound_from_native(range.end())?,
            })),
        })
    }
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

    /// The SDK's form of this identity. Fails only for a key datetime SurrealDB cannot store.
    pub(crate) fn native(&self) -> crate::Result<NativeId> {
        Ok(NativeId::new(self.table.clone(), self.key.native()?))
    }

    pub(crate) fn from_native(id: &NativeId) -> crate::Result<Self> {
        Ok(Self::new(id.table.as_str(), RecordKey::from_native(&id.key)?))
    }
}

impl fmt::Display for RecordId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let native = self.native().map_err(|_| fmt::Error)?;
        f.write_str(&native.to_sql())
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

impl From<Vec<RecordKeyPart>> for RecordKey {
    fn from(parts: Vec<RecordKeyPart>) -> Self {
        Self::Array(parts)
    }
}

impl From<BTreeMap<String, RecordKeyPart>> for RecordKey {
    fn from(parts: BTreeMap<String, RecordKeyPart>) -> Self {
        Self::Object(parts)
    }
}

impl From<RecordKeyRange> for RecordKey {
    fn from(range: RecordKeyRange) -> Self {
        Self::Range(Box::new(range))
    }
}

impl From<bool> for RecordKeyPart {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for RecordKeyPart {
    fn from(value: i64) -> Self {
        Self::Number(value)
    }
}

impl From<i32> for RecordKeyPart {
    fn from(value: i32) -> Self {
        Self::Number(i64::from(value))
    }
}

impl From<String> for RecordKeyPart {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for RecordKeyPart {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<Uuid> for RecordKeyPart {
    fn from(value: Uuid) -> Self {
        Self::Uuid(value)
    }
}

impl From<Timestamp> for RecordKeyPart {
    fn from(value: Timestamp) -> Self {
        Self::Timestamp(value)
    }
}

impl From<RecordId> for RecordKeyPart {
    fn from(value: RecordId) -> Self {
        Self::Record(value)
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
        row.surreal()?.decode_record_id(index)
    }
}

impl Decode for Vec<RecordId> {
    fn decode(row: &Row, index: usize) -> crate::Result<Self> {
        row.surreal()?.decode_record_ids(index)
    }
}
