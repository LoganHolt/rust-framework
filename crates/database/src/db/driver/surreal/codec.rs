//! Keep native SurrealDB values all the way to the row decoder. JSON is opt-in.

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use serde_json::Value as Json;
use surrealdb::types::{self, Datetime, Number, RecordIdKey, SurrealValue, Value as Native};
use uuid::Uuid;

use crate::db::driver::{DatabaseError, DriverRow};
use crate::db::{RecordId, Value, temporal};
use crate::error::fail;
use crate::numeric::Decimal;

fn encode_error(_: impl std::fmt::Display) -> DatabaseError {
    DatabaseError::Encode("value cannot be encoded as the requested SurrealDB type".into())
}

pub(super) fn encode(value: &Value<'_>, precision: u8) -> Result<Native, DatabaseError> {
    Ok(match value {
        Value::Boolean(Some(v)) => Native::Bool(*v),
        Value::SmallInteger(Some(v)) => Native::Number(Number::I16(*v)),
        Value::Integer(Some(v)) => Native::Number(Number::I32(*v)),
        Value::BigInteger(Some(v)) => Native::Number(Number::Int(*v)),
        Value::UnsignedInteger(Some(v)) => Native::Number(Number::U64(*v)),
        Value::Real(Some(v)) => Native::Number(Number::F32(*v)),
        Value::Double(Some(v)) => Native::Number(Number::Float(*v)),
        Value::Text(Some(v)) => Native::String(v.to_string()),
        Value::Binary(Some(v)) => Native::Bytes(v.to_vec().into()),
        Value::Uuid(Some(v)) => Native::Uuid((*v).into()),
        Value::Ulid(Some(v)) => Native::String(v.to_string()),
        Value::RecordId(Some(v)) => Native::RecordId(v.native().map_err(encode_error)?),
        Value::Surreal(Some(value)) => value.value().clone(),
        Value::RecordIds(Some(ids)) => {
            let links = ids
                .iter()
                .map(|id| id.native().map(Native::RecordId))
                .collect::<crate::Result<Vec<_>>>()
                .map_err(encode_error)?;
            Native::Array(links.into())
        }
        Value::Json(Some(_)) => encode_json(value.to_json_value().map_err(encode_error)?),
        Value::Decimal(Some(v)) => {
            let s = v.to_string();
            Native::Number(match types::Decimal::from_str_exact(&s) {
                Ok(small) => Number::Decimal(small),
                Err(_) => Number::BigDecimal(Box::new(s.parse().map_err(encode_error)?)),
            })
        }
        Value::Date(Some(v)) => Native::Date(v.to_string().parse().map_err(encode_error)?),
        Value::Time(Some(v)) => {
            let nanos = temporal::truncated(v.subsec_nanosecond().unsigned_abs(), precision);
            let time = v.with().subsec_nanosecond(nanos as i32).build().map_err(encode_error)?;
            Native::Time(time.to_string().parse().map_err(encode_error)?)
        }
        Value::DateTime(Some(v)) => {
            let nanos = temporal::truncated(v.subsec_nanosecond().unsigned_abs(), precision);
            let dt = v.with().subsec_nanosecond(nanos as i32).build().map_err(encode_error)?;
            Native::Timestamp(dt.to_string().parse().map_err(encode_error)?)
        }
        Value::Timestamp(Some(v)) => {
            let nanos = temporal::truncate_timestamp(*v, precision).as_nanosecond();
            let instant = Datetime::from_timestamp(
                nanos.div_euclid(1_000_000_000) as i64,
                nanos.rem_euclid(1_000_000_000) as u32,
            )
            .ok_or_else(|| DatabaseError::Encode("timestamp out of range".into()))?;
            Native::Datetime(instant)
        }
        Value::Vector(Some(v)) => {
            if v.is_empty() || v.iter().any(|x| !x.is_finite()) {
                return Err(DatabaseError::Encode(
                    "SurrealDB vectors require at least one finite element and no non-finite elements".into(),
                ));
            }
            Native::Array(v.iter().map(|&x| Native::Number(Number::F32(x))).collect())
        }
        _ if value.is_null() => Native::None,
        _ => return Err(DatabaseError::Encode("unsupported SurrealDB parameter".into())),
    })
}

// The SDK encodes unsigned JSON integers above i64::MAX as decimals,
// which it reads back as strings. Keep them as unsigned integers.
fn encode_json(value: Json) -> Native {
    match value {
        Json::Array(items) => Native::Array(items.into_iter().map(encode_json).collect()),
        Json::Object(fields) => Native::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key, encode_json(value)))
                .collect(),
        ),
        Json::Number(ref number) if !number.is_i64() => match number.as_u64() {
            Some(n) => Native::Number(Number::U64(n)),
            None => value.into_value(),
        },
        _ => value.into_value(),
    }
}

/// An owned projection. SurrealDB stores field names in key order. Recover the caller's
/// explicit order before positional reads, then append any wildcard fields in key order.
#[derive(Debug)]
pub(crate) struct SurrealRow {
    fields: Vec<(String, Native)>,
    scalar: bool,
}

impl SurrealRow {
    pub(super) fn wrap(value: Native, projection: &[String], scalar: bool) -> DriverRow {
        let (fields, scalar) = match value {
            Native::Object(mut object) if !scalar => {
                let mut fields = Vec::with_capacity(object.len());
                for name in projection {
                    if let Some(entry) = object.remove_entry(name.as_str()) {
                        fields.push(entry);
                    }
                }
                fields.extend(object);
                (fields, false)
            }
            value => {
                let name = projection.first().cloned().unwrap_or_else(|| "value".into());
                (vec![(name, value)], true)
            }
        };
        DriverRow::SurrealDb(Self { fields, scalar })
    }

    pub(crate) fn len(&self) -> usize {
        self.fields.len()
    }

    pub(crate) fn column_names(&self) -> Vec<&str> {
        self.fields.iter().map(|(name, _)| name.as_str()).collect()
    }

    pub(crate) fn column_index(&self, name: &str) -> Result<usize, DatabaseError> {
        self.fields
            .iter()
            .position(|(key, _)| key == name)
            .ok_or_else(|| DatabaseError::ColumnNotFound(name.to_owned()))
    }

    pub(crate) fn check_position(&self, index: usize) -> Result<usize, DatabaseError> {
        (index < self.len())
            .then_some(index)
            .ok_or_else(|| DatabaseError::ColumnNotFound(index.to_string()))
    }

    pub(crate) fn is_null(&self, index: usize) -> Result<bool, DatabaseError> {
        Ok(matches!(
            self.fields[self.check_position(index)?].1,
            Native::None | Native::Null
        ))
    }

    fn get(&self, index: usize) -> &Native {
        &self.fields[index].1
    }

    pub(crate) fn decode_native<T: SurrealValue>(&self) -> crate::Result<T> {
        let value = if self.scalar {
            self.get(0).clone()
        } else {
            Native::Object(self.fields.iter().cloned().collect())
        };
        T::from_value(value).map_err(|_| {
            fail(format!(
                "could not decode the SurrealDB row as `{}`",
                std::any::type_name::<T>()
            ))
        })
    }

    pub(crate) fn decode_record_id(&self, index: usize) -> crate::Result<RecordId> {
        record_id(self.get(index))
    }

    pub(crate) fn decode_record_ids(&self, index: usize) -> crate::Result<Vec<RecordId>> {
        let Native::Array(items) = self.get(index) else {
            return Err(fail("expected a list of record IDs"));
        };
        items.iter().map(record_id).collect()
    }

    pub(crate) fn decode_string(&self, index: usize) -> crate::Result<String> {
        match self.get(index) {
            Native::String(s) => Ok(s.clone()),
            Native::RecordId(id) if let RecordIdKey::String(key) = &id.key => Ok(key.clone()),
            _ => Err(fail("expected a string or a string record key")),
        }
    }

    pub(crate) fn decode_uuid(&self, index: usize) -> crate::Result<Uuid> {
        match self.get(index) {
            Native::Uuid(uuid) => Ok(uuid.into_inner()),
            Native::RecordId(id) if let RecordIdKey::Uuid(uuid) = &id.key => Ok(uuid.into_inner()),
            _ => Err(fail("expected a UUID or a UUID record key")),
        }
    }

    pub(crate) fn decode_bool(&self, index: usize) -> crate::Result<bool> {
        match self.get(index) {
            Native::Bool(v) => Ok(*v),
            _ => Err(fail("expected a boolean")),
        }
    }

    pub(crate) fn decode_i64(&self, index: usize) -> crate::Result<i64> {
        match self.get(index) {
            Native::RecordId(id) if let RecordIdKey::Number(n) = &id.key => Ok(*n),
            Native::Number(Number::U64(n)) => Ok(i64::try_from(*n)?),
            Native::Number(Number::Float(_) | Number::F32(_) | Number::F16(_)) => Err(fail("expected an integer")),
            Native::Number(Number::Decimal(_) | Number::BigDecimal(_)) => {
                let decimal = self.decode_decimal(index)?;
                if !decimal.is_integer() {
                    return Err(fail("expected a whole number"));
                }
                decimal
                    .to_i64()
                    .ok_or_else(|| fail("number is outside the range of i64"))
            }
            Native::Number(n) => n.to_int().ok_or_else(|| fail("expected a signed integer")),
            _ => Err(fail("expected an integer or a numeric record key")),
        }
    }

    pub(crate) fn decode_u64(&self, index: usize) -> crate::Result<u64> {
        match self.get(index) {
            Native::Number(Number::U64(n)) => Ok(*n),
            Native::Number(Number::Decimal(d)) => Ok(d.normalize().to_string().parse()?),
            Native::Number(Number::BigDecimal(d)) => d.to_u64().ok_or_else(|| fail("expected an unsigned integer")),
            _ => Ok(self.decode_i64(index)?.try_into()?),
        }
    }

    pub(crate) fn decode_f64(&self, index: usize) -> crate::Result<f64> {
        number(self.get(index))
    }

    pub(crate) fn decode_f32(&self, index: usize) -> crate::Result<f32> {
        as_f32(self.get(index))
    }

    pub(crate) fn decode_decimal(&self, index: usize) -> crate::Result<Decimal> {
        match self.get(index) {
            Native::Number(Number::Decimal(v)) => Ok(v.to_string().parse()?),
            Native::Number(Number::BigDecimal(v)) => Ok(v.to_string().parse()?),
            Native::Number(Number::U64(n)) => Ok(n.to_string().parse()?),
            Native::Number(_) => Ok(self.decode_i64(index)?.to_string().parse()?),
            _ => Err(fail("expected a decimal")),
        }
    }

    pub(crate) fn decode_date(&self, index: usize) -> crate::Result<Date> {
        match self.get(index) {
            Native::Date(v) => Ok(v.to_string().parse()?),
            _ => Err(fail("expected a date")),
        }
    }

    pub(crate) fn decode_time(&self, index: usize) -> crate::Result<Time> {
        match self.get(index) {
            Native::Time(v) => Ok(v.to_string().parse()?),
            _ => Err(fail("expected a time")),
        }
    }

    pub(crate) fn decode_datetime(&self, index: usize) -> crate::Result<DateTime> {
        match self.get(index) {
            Native::Timestamp(v) => Ok(v.to_string().parse()?),
            Native::Datetime(_) => Ok(self
                .decode_timestamp(index)?
                .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .datetime()),
            _ => Err(fail("expected a civil date-time")),
        }
    }

    pub(crate) fn decode_timestamp(&self, index: usize) -> crate::Result<Timestamp> {
        match self.get(index) {
            Native::Datetime(v) => {
                let instant = v.into_inner();
                Ok(Timestamp::new(
                    instant.timestamp(),
                    instant.timestamp_subsec_nanos() as i32,
                )?)
            }
            _ => Err(fail("expected an instant")),
        }
    }

    pub(crate) fn decode_duration(&self, index: usize) -> crate::Result<std::time::Duration> {
        match self.get(index) {
            Native::Duration(duration) => Ok(duration.into_inner()),
            _ => Err(fail("expected a duration")),
        }
    }

    pub(crate) fn decode_bytes(&self, index: usize) -> crate::Result<Vec<u8>> {
        match self.get(index) {
            Native::Bytes(bytes) => Ok(bytes.to_vec()),
            _ => Err(fail("expected bytes")),
        }
    }

    pub(crate) fn decode_vector(&self, index: usize) -> crate::Result<Vec<f32>> {
        match self.get(index) {
            Native::Array(array) => array.iter().map(as_f32).collect(),
            _ => Err(fail("expected a vector")),
        }
    }

    pub(crate) fn decode_json<T: serde::de::DeserializeOwned>(&self, index: usize) -> crate::Result<T> {
        Ok(serde_json::from_value(self.get(index).clone().into_json_value())?)
    }

    pub(crate) fn value(&self, index: usize) -> crate::Result<Value<'static>> {
        Ok(match self.get(index) {
            Native::None => Value::Text(None),
            Native::Bool(b) => (*b).into(),
            Native::Number(Number::U64(n)) => (*n).into(),
            Native::Number(Number::Float(_) | Number::F32(_) | Number::F16(_)) => self.decode_f64(index)?.into(),
            Native::Number(Number::Decimal(_) | Number::BigDecimal(_)) => self.decode_decimal(index)?.into(),
            Native::Number(_) => self.decode_i64(index)?.into(),
            Native::String(s) => s.clone().into(),
            Native::Uuid(uuid) => uuid.into_inner().into(),
            Native::RecordId(_) => self.decode_record_id(index)?.into(),
            Native::Datetime(_) => self.decode_timestamp(index)?.into(),
            Native::Date(_) => self.decode_date(index)?.into(),
            Native::Time(_) => self.decode_time(index)?.into(),
            Native::Timestamp(_) => self.decode_datetime(index)?.into(),
            Native::Bytes(_) => self.decode_bytes(index)?.into(),
            // No SQL driver has an elapsed-time type, so a duration stays native.
            Native::Duration(_) => self.decode_duration(index)?.into(),
            value => Value::json(value.clone().into_json_value()),
        })
    }
}

fn number(value: &Native) -> crate::Result<f64> {
    if let Native::Number(n) = value
        && let Some(f) = n.to_f64()
    {
        return Ok(f);
    }
    Err(fail("expected a number"))
}

fn record_id(value: &Native) -> crate::Result<RecordId> {
    match value {
        Native::RecordId(id) => RecordId::from_native(id),
        _ => Err(fail("expected a record ID")),
    }
}

fn as_f32(value: &Native) -> crate::Result<f32> {
    let result = number(value)? as f32;
    if result.is_finite() {
        Ok(result)
    } else {
        Err(fail("expected a finite f32"))
    }
}
