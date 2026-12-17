use std::any::type_name;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::marker::PhantomData;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::rc::Rc;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::{Error, Result};

/// The direction in which a type crosses the API boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Contract {
    /// The JSON a client sends, using Serde's deserialization names and defaults.
    Input,
    /// The JSON a client receives, using Serde's serialization names and omissions.
    Output,
}

/// Describes a type as JSON Schema for an OpenAPI document.
///
/// Derive [`ApiSchema`](derive@crate::ApiSchema) on a struct or a fieldless enum. For a type
/// with a custom wire format, implement the trait with the schema of the JSON value instead.
///
/// ```
/// use laravel::api::{ApiSchema, Contract, Schemas};
/// use serde_json::{Value, json};
///
/// struct ProductCode(String);
///
/// impl ApiSchema for ProductCode {
///     fn schema(_: &mut Schemas, _: Contract) -> laravel::Result<Value> {
///         Ok(json!({"type": "string", "pattern": "^[A-Z]{3}$"}))
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no API schema",
    note = "derive `laravel::ApiSchema` or implement it for the type's JSON representation"
)]
pub trait ApiSchema {
    #[doc(hidden)]
    const __PAGE_PARAM: Option<&'static str> = None;

    /// Returns an inline schema or a reference to a definition in `schemas`.
    ///
    /// # Errors
    ///
    /// Returns an error when the type can't describe its JSON representation.
    fn schema(schemas: &mut Schemas, contract: Contract) -> Result<Value>;
}

/// The schema definitions used by one OpenAPI document.
///
/// ```
/// use laravel::api::Schemas;
///
/// #[laravel::query]
/// struct Search {
///     #[default = 1]
///     page: u32,
/// }
///
/// let mut schemas = Schemas::default();
/// let search = schemas.input::<Search>()?;
/// let parameters = schemas.resolve(&search)?;
/// assert_eq!(parameters["properties"]["page"]["default"], 1);
/// assert!(schemas.into_definitions().contains_key("SearchInput"));
/// # Ok::<_, laravel::Error>(())
/// ```
#[derive(Debug, Default)]
pub struct Schemas {
    definitions: BTreeMap<String, Definition>,
    pub(super) expanded: Option<&'static str>,
}

#[derive(Debug)]
struct Definition {
    owner: &'static str,
    contract: Contract,
    order: usize,
    schema: Value,
}

const PREFIX: &str = "#/components/schemas/";

impl Schemas {
    /// Returns the schema for a request body or a set of parameters.
    ///
    /// # Errors
    ///
    /// Returns an error for unsupported fields or conflicting definition names.
    pub fn input<T: ApiSchema + ?Sized>(&mut self) -> Result<Value> {
        T::schema(self, Contract::Input)
    }

    /// Returns the schema for a response body. A model resource describes the fields
    /// returned by `From`. Endpoints accepting `ApiQuery` also describe requested relationships.
    ///
    /// # Errors
    ///
    /// Returns an error for unsupported fields or conflicting definition names.
    pub fn output<T: ApiSchema + ?Sized>(&mut self) -> Result<Value> {
        T::schema(self, Contract::Output)
    }

    /// Follows local references to the schema they name. Returns inline schemas unchanged.
    ///
    /// # Errors
    ///
    /// Returns an error if a reference is external, missing, or circular.
    pub fn resolve<'a>(&'a self, mut schema: &'a Value) -> Result<&'a Value> {
        for _ in 0..=self.definitions.len() {
            let Some(reference) = schema.get("$ref") else {
                return Ok(schema);
            };
            let definition = reference
                .as_str()
                .and_then(|path| path.strip_prefix(PREFIX))
                .and_then(|name| self.definitions.get(name))
                .ok_or_else(|| Error::msg(format!("unknown API schema reference `{reference}`")))?;
            schema = &definition.schema;
        }
        Err(Error::msg("circular API schema reference"))
    }

    /// Returns the named schemas for `components.schemas`, sorted by name.
    pub fn into_definitions(self) -> Map<String, Value> {
        self.definitions
            .into_iter()
            .map(|(name, definition)| (name, definition.schema))
            .collect()
    }

    // Path and query structs become individual parameters, so their wrappers may be unused...
    pub(super) fn referenced_by(mut self, paths: &Map<String, Value>) -> Map<String, Value> {
        let mut pending: Vec<_> = paths.values().collect();
        let mut used = HashSet::new();
        while let Some(value) = pending.pop() {
            match value {
                Value::Object(fields) => {
                    if let Some(name) = fields
                        .get("$ref")
                        .and_then(Value::as_str)
                        .and_then(|s| s.strip_prefix(PREFIX))
                        && used.insert(name.to_owned())
                        && let Some(definition) = self.definitions.get(name)
                    {
                        pending.push(&definition.schema);
                    }
                    pending.extend(fields.values());
                }
                Value::Array(items) => pending.extend(items),
                _ => {}
            }
        }
        self.definitions.retain(|name, _| used.contains(name));
        self.into_definitions()
    }
}

/// Registers a named schema from a derive, or returns a reference to an existing definition.
///
/// # Errors
///
/// Returns an error if the name is taken by another type or the definition fails to build.
pub fn define<T>(
    schemas: &mut Schemas,
    name: &str,
    contract: Contract,
    build: impl FnOnce(&mut Schemas, bool) -> Result<Value>,
) -> Result<Value> {
    let owner = type_name::<T>();
    let mut name = name.to_owned();
    let expanded = contract == Contract::Output && schemas.expanded == Some(owner);
    if contract == Contract::Input {
        name.push_str("Input");
    } else if expanded {
        name.push_str("WithIncludes");
    }
    let reference = json!({"$ref": format!("{PREFIX}{name}")});
    if let Some(existing) = schemas.definitions.get(&name) {
        if existing.owner == owner && existing.contract == contract {
            return Ok(reference);
        }
        return Err(Error::msg(format!(
            "API schema `{name}` names both `{}` and `{owner}`; rename one of the types",
            existing.owner
        )));
    }

    // Reserve the name before visiting recursive fields. A failed branch may refer back to it...
    let previous = expanded.then(|| schemas.expanded.take()).flatten();
    let order = schemas.definitions.len();
    let definition = |schema| Definition {
        owner,
        contract,
        order,
        schema,
    };
    schemas.definitions.insert(name.clone(), definition(Value::Null));
    let built = build(schemas, expanded);
    if previous.is_some() {
        schemas.expanded = previous;
    }
    match built {
        Ok(schema) => {
            schemas.definitions.insert(name, definition(schema));
            Ok(reference)
        }
        Err(error) => {
            schemas.definitions.retain(|_, definition| definition.order < order);
            Err(error)
        }
    }
}

/// Selects the schema for a field without imposing a bound on the request type.
#[derive(Debug)]
pub struct Field<T: ?Sized>(PhantomData<fn() -> T>);

impl<T: ?Sized> Field<T> {
    /// The field lookup used by the derive.
    pub const NEW: Self = Self(PhantomData);
}

impl<T: ApiSchema + ?Sized> Field<T> {
    /// Returns the schema for a field that implements `ApiSchema`.
    ///
    /// # Errors
    ///
    /// Returns the nested type's export error.
    pub fn describe(&self, schemas: &mut Schemas, contract: Contract) -> Result<Value> {
        T::schema(schemas, contract)
    }
}

/// The fallback for a field that doesn't implement `ApiSchema`.
pub trait UnknownField {
    /// Reports a field whose type has no schema.
    ///
    /// # Errors
    ///
    /// Always returns an export error naming the unsupported type.
    fn describe(&self, schemas: &mut Schemas, contract: Contract) -> Result<Value>;
}

impl<T: ?Sized> UnknownField for &Field<T> {
    fn describe(&self, _: &mut Schemas, _: Contract) -> Result<Value> {
        Err(Error::msg(format!(
            "derive or implement `laravel::ApiSchema` for `{}`",
            type_name::<T>()
        )))
    }
}

macro_rules! scalar {
    ($schema:tt => $($ty:ty),+ $(,)?) => {$(
        impl ApiSchema for $ty {
            fn schema(_: &mut Schemas, _: Contract) -> Result<Value> {
                Ok(json!($schema))
            }
        }
    )+};
}

scalar!({"type": "null"} => ());
scalar!({"type": "boolean"} => bool);
scalar!({"type": "integer"} => i8, i16, i32, i64, i128, isize);
scalar!({"type": "integer", "minimum": 0} => u8, u16, u32, u128);
scalar!({"type": "integer", "minimum": 0, "maximum": u64::MAX} => u64);
scalar!({"type": "integer", "minimum": 0, "maximum": usize::MAX} => usize);
scalar!({"type": "number"} => f32, f64);
scalar!({"type": "string", "minLength": 1, "maxLength": 1} => char);
scalar!({"type": "string"} => String, str, IpAddr, crate::str::Ulid, jiff::civil::Time, jiff::civil::DateTime, jiff::ZonedDateTime);
scalar!({"type": "string", "format": "ipv4"} => Ipv4Addr);
scalar!({"type": "string", "format": "ipv6"} => Ipv6Addr);
scalar!({"type": "string", "format": "uuid"} => uuid::Uuid);
scalar!({"type": "string", "format": "date"} => jiff::civil::Date);
scalar!({"type": "string", "format": "date-time"} => jiff::Timestamp);

impl ApiSchema for crate::numeric::Decimal {
    fn schema(_: &mut Schemas, contract: Contract) -> Result<Value> {
        Ok(match contract {
            Contract::Input => json!({"type": ["number", "string"]}),
            Contract::Output => json!({"type": "string"}),
        })
    }
}

impl ApiSchema for Value {
    fn schema(_: &mut Schemas, _: Contract) -> Result<Value> {
        Err(Error::msg(
            "`serde_json::Value` has no fixed JSON shape; use a type that implements `laravel::ApiSchema`",
        ))
    }
}

impl<T: ApiSchema> ApiSchema for Option<T> {
    fn schema(schemas: &mut Schemas, contract: Contract) -> Result<Value> {
        Ok(json!({"anyOf": [T::schema(schemas, contract)?, {"type": "null"}]}))
    }
}

impl<T: ApiSchema> ApiSchema for crate::validation::Sometimes<T> {
    fn schema(schemas: &mut Schemas, contract: Contract) -> Result<Value> {
        T::schema(schemas, contract)
    }
}

macro_rules! transparent {
    ($($ty:ty),+) => {$(
        impl<T: ApiSchema + ?Sized> ApiSchema for $ty {
            fn schema(schemas: &mut Schemas, contract: Contract) -> Result<Value> {
                T::schema(schemas, contract)
            }
        }
    )+};
}

transparent!(&T, Box<T>, Rc<T>, Arc<T>);

impl<T: ApiSchema + ToOwned + ?Sized> ApiSchema for Cow<'_, T> {
    fn schema(schemas: &mut Schemas, contract: Contract) -> Result<Value> {
        T::schema(schemas, contract)
    }
}

macro_rules! collection {
    ($key:literal, $kind:literal => $($ty:ty),+) => {$(
        impl<T: ApiSchema> ApiSchema for $ty {
            fn schema(schemas: &mut Schemas, contract: Contract) -> Result<Value> {
                Ok(json!({"type": $kind, $key: T::schema(schemas, contract)?}))
            }
        }
    )+};
}

collection!("items", "array" => Vec<T>, [T], VecDeque<T>, BTreeSet<T>, HashSet<T>);
collection!("additionalProperties", "object" => BTreeMap<String, T>, HashMap<String, T>);

impl<T: ApiSchema, const N: usize> ApiSchema for [T; N] {
    fn schema(schemas: &mut Schemas, contract: Contract) -> Result<Value> {
        Ok(json!({"type": "array", "items": T::schema(schemas, contract)?, "minItems": N, "maxItems": N}))
    }
}

macro_rules! tuples {
    ($head:ident $(, $tail:ident)*) => {
        impl<$head: ApiSchema, $($tail: ApiSchema),*> ApiSchema for ($head, $($tail,)*) {
            fn schema(schemas: &mut Schemas, contract: Contract) -> Result<Value> {
                let items = [$head::schema(schemas, contract)?, $($tail::schema(schemas, contract)?),*];
                Ok(json!({"type": "array", "prefixItems": items, "minItems": items.len(), "maxItems": items.len()}))
            }
        }
        tuples!($($tail),*);
    };
    () => {};
}

tuples!(A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P);
