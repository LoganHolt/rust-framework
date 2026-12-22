//! Bind query parameters using the SDK's native types on both transports.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Bound;

use surrealdb::types::{self, Number, RecordIdKey, SurrealValue, Value as Native};

use crate::db::Value;
use crate::db::driver::{DatabaseError, Parameters};

use super::codec::encode;

pub(super) fn parameters<'a>(
    sql: &'a str,
    params: &Parameters,
    precision: u8,
    remote: bool,
) -> Result<(Cow<'a, str>, types::Object), DatabaseError> {
    let mut vars = types::Object::with_capacity(params.len());
    if !params.names.is_empty() {
        if params.names.len() != params.len() {
            return Err(DatabaseError::Encode("cannot mix named and positional bindings".into()));
        }
        crate::db::surrealql::validate_names(sql, &params.names)?;
    }
    let mut casts = HashMap::new();
    for (index, value) in params.iter().enumerate() {
        let name = params
            .names
            .get(index)
            .cloned()
            .unwrap_or_else(|| format!("_p{}", index + 1));
        let mut native = encode(value, precision)?;
        if remote && let Some(expression) = wire_expression(&name, value, &mut native) {
            casts.insert(name.clone(), expression);
        }
        if vars.insert(name, native).is_some() {
            return Err(DatabaseError::Encode("duplicate SurrealQL parameter".into()));
        }
    }
    let sql = if casts.is_empty() {
        Cow::Borrowed(sql)
    } else {
        Cow::Owned(crate::db::surrealql::cast_parameters(sql, &casts)?)
    };
    Ok((sql, vars))
}

// The 4.1 SDK accepts cbor.2 replies but normally sends plain CBOR requests.
// Cast the affected types on the server, keeping values and object keys bound.
fn wire_type(value: &Native) -> Option<&'static str> {
    Some(match value {
        Native::Number(Number::I8(_)) => "i8",
        Native::Number(Number::I16(_)) => "i16",
        Native::Number(Number::I32(_)) => "i32",
        Native::Number(Number::U8(_)) => "u8",
        Native::Number(Number::U16(_)) => "u16",
        Native::Number(Number::U32(_)) => "u32",
        Native::Number(Number::U64(_)) => "u64",
        Native::Number(Number::F16(_)) => "f16",
        Native::Number(Number::F32(_)) => "f32",
        Native::Number(Number::BigDecimal(_)) => "bigdecimal",
        Native::Date(_) => "date",
        Native::Time(_) => "time",
        Native::Timestamp(_) => "timestamp",
        Native::Interval(_) => "interval",
        _ => return None,
    })
}

fn needs_cast(value: &Native) -> bool {
    match value {
        Native::Object(values) => values.values().any(needs_cast),
        Native::Array(values) => values.iter().any(needs_cast),
        Native::Set(values) => values.iter().any(needs_cast),
        Native::RecordId(id) => match &id.key {
            RecordIdKey::Array(items) => items.iter().any(needs_cast),
            RecordIdKey::Object(items) => items.values().any(needs_cast),
            RecordIdKey::Range(bounds) => needs_cast(&bounds.as_ref().clone().into_value()),
            _ => false,
        },
        Native::Range(range) => [range.start(), range.end()].iter().any(|bound| match bound {
            Bound::Included(v) | Bound::Excluded(v) => needs_cast(v),
            Bound::Unbounded => false,
        }),
        _ => wire_type(value).is_some(),
    }
}

fn cast(value: &mut Native, parameter: &str) -> String {
    let Some(kind) = wire_type(value) else {
        return parameter.to_owned();
    };
    match value {
        Native::Date(v) => *value = Native::String(v.to_string()),
        Native::Time(v) => *value = Native::String(v.to_string()),
        Native::Timestamp(v) => *value = Native::String(v.to_string()),
        Native::Interval(v) => *value = Native::String(v.to_string()),
        Native::Number(Number::BigDecimal(v)) => *value = Native::String(v.to_string()),
        _ => {}
    }
    format!("(<{kind}>{parameter})")
}

/// Bind the parts of an SDK object in one array. Only the positions and casts
/// go into the query, even when the caller supplies the field names.
fn nested(value: Native, name: &str, parts: &mut types::Array) -> String {
    match value {
        value if !needs_cast(&value) => {
            let index = parts.len();
            parts.push(value);
            format!("${name}[{index}]")
        }
        Native::RecordId(id) => {
            let table = nested(Native::String(id.table.into_string()), name, parts);
            let key = nested(id.key.into_value(), name, parts);
            format!("type::record({table}, {key})")
        }
        Native::Range(range) => {
            let start = match range.start {
                Bound::Included(v) => nested(v, name, parts),
                Bound::Excluded(v) => format!("{}>", nested(v, name, parts)),
                Bound::Unbounded => String::new(),
            };
            let end = match range.end {
                Bound::Included(v) => format!("={}", nested(v, name, parts)),
                Bound::Excluded(v) => nested(v, name, parts),
                Bound::Unbounded => String::new(),
            };
            format!("({start}..{end})")
        }
        Native::Object(object) => {
            let mut entries = Vec::with_capacity(object.len());
            for (key, value) in object {
                let key = nested(Native::String(key), name, parts);
                let value = nested(value, name, parts);
                entries.push(format!("[{key}, {value}]"));
            }
            format!("object::from_entries([{}])", entries.join(", "))
        }
        Native::Array(array) => {
            let items: Vec<_> = array.into_iter().map(|value| nested(value, name, parts)).collect();
            format!("[{}]", items.join(", "))
        }
        Native::Set(set) => {
            let array = Native::Array(set.into_iter().collect());
            format!("(<set>{})", nested(array, name, parts))
        }
        mut value => {
            let expression = cast(&mut value, &format!("${name}[{}]", parts.len()));
            parts.push(value);
            expression
        }
    }
}

fn wire_expression(name: &str, value: &Value<'_>, native: &mut Native) -> Option<String> {
    if matches!(value, Value::Vector(Some(_))) {
        return Some(format!("(<array<f32>>${name})"));
    }
    if wire_type(native).is_some() {
        return Some(cast(native, &format!("${name}")));
    }
    if matches!(value, Value::Surreal(_) | Value::Json(_)) && needs_cast(native) {
        let mut parts = types::Array::new();
        let expression = nested(std::mem::take(native), name, &mut parts);
        *native = Native::Array(parts);
        return Some(expression);
    }
    None
}

#[cfg(all(test, feature = "database-surrealdb-mem"))]
mod tests {
    use super::*;
    use crate::config::database::{ConnectionConfig, Database};
    use crate::db::{AssertSqlSafe, DatabaseManager, Surreal};
    use surrealdb::types::{Date, Interval, RecordId, Time, Timestamp};

    #[tokio::test]
    async fn nested_casts_keep_both_keys_and_values_out_of_the_query() -> crate::Result<()> {
        let day = Native::Date(Date::from_days(18_475).unwrap());
        let key = types::Array::from(vec![Native::String("paper".into()), day.clone()]);
        let id = Native::RecordId(RecordId::new("editions", key));
        let values = vec![
            id,
            day,
            Native::Time(Time::from_nanos(987_654_321).unwrap()),
            Native::Timestamp(Timestamp::from_parts(1_678_452_319, 411).unwrap()),
            Native::Interval(Interval::new(1, 3, 5)),
            Native::Number(Number::BigDecimal(Box::new(
                "123456789012345678901234567890.001".parse()?,
            ))),
            Native::None,
            Native::Null,
        ];
        let key = "reader's choice";
        let book = Native::Object([(key.into(), Native::Array(values.into()))].into_iter().collect());
        let params = Parameters {
            names: vec!["book".into()],
            values: vec![Surreal(book.clone()).into()],
        };

        let (sql, vars) = parameters("RETURN $book", &params, 9, true)?;
        for literal in [key, "editions", "paper", "1234567890"] {
            assert!(!sql.contains(literal));
        }

        let db = DatabaseManager::new(&Database::default(), std::env::temp_dir())
            .connect(ConnectionConfig::new("surreal+mem://test/library"))?;
        let result = db
            .query(AssertSqlSafe(sql.into_owned()))
            .bind_named("book", Surreal(vars.get("book").unwrap().clone()))
            .select_one_as::<Surreal<Native>>()
            .await?;
        assert_eq!(result, Some(Surreal(book)));
        Ok(())
    }
}
