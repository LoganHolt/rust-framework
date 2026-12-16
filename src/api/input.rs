use serde_json::json;

use super::{ApiSchema, Operation};
use crate::auth::{Auth, Authenticatable, Authenticated};
use crate::config::Section;
use crate::container::Inject;
use crate::http::{Json, Query, QueryInput, Request};
use crate::routing::{Bound, Params, RouteInfoInternals, RouteModel};
use crate::session::Session;
use crate::validation::{Valid, ValidRequest, ValidatesRequest};
use crate::{Error, Result};

#[diagnostic::on_unimplemented(message = "`{Self}` doesn't describe an API handler argument")]
pub trait Argument<K = ()> {
    fn describe(_: &mut Operation<'_>) -> Result<()> {
        Ok(())
    }
}

impl Argument for Request {}
impl Argument for Session {}
impl<T: ?Sized> Argument for Inject<T> {}
impl<T> Argument for Section<T> {}
impl<T: Authenticatable> Argument for Auth<T> {}
impl<T> Argument for Option<Authenticated<T>> {}

impl<T> Argument for Authenticated<T> {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        op.authenticated = true;
        Ok(())
    }
}

impl<T: ApiSchema + ValidatesRequest> Argument for Valid<T> {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        Json::<T>::describe(op)
    }
}

impl<T: ApiSchema + ValidatesRequest> Argument for ValidRequest<T> {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        Json::<T>::describe(op)
    }
}

impl<T: ApiSchema> Argument for Json<T> {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        op.body = Some(json!({
            "required": true,
            "content": {"application/json": {"schema": op.schemas.input::<T>()?}},
        }));
        op.status(400, "Invalid JSON body");
        op.responses.insert("422".into(), json!({
            "description": "Validation failed",
            "content": {"application/json": {"schema": {
                "type": "object", "required": ["message", "errors"],
                "properties": {
                    "message": {"type": "string"},
                    "errors": {"type": "object", "additionalProperties": {"type": "array", "items": {"type": "string"}}},
                },
            }}},
        }));
        Ok(())
    }
}

impl<T: ApiSchema + QueryInput> Argument for Query<T> {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        let schema = op.schemas.input::<T>()?;
        let schema = op.schemas.resolve(&schema)?.clone();
        let required = schema["required"].as_array();
        let properties = schema["properties"]
            .as_object()
            .ok_or_else(|| Error::msg("a query needs an object schema"))?;
        for (name, field) in properties {
            let required = required.is_some_and(|fields| fields.iter().any(|field| field == name));
            op.parameter(name, required, field.clone())?;
            if required {
                op.status(400, "Invalid query parameters");
            }
        }
        Ok(())
    }
}

impl<T: ApiSchema> Argument for Params<T> {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        let schema = op.schemas.input::<T>()?;
        let params = op.schemas.resolve(&schema)?;
        for (index, param) in op.route.placeholders().enumerate() {
            let field = match (params.get("properties"), params.get("prefixItems")) {
                (Some(fields), _) => fields.get(param.name),
                (_, Some(items)) => items.get(index),
                _ => Some(&schema),
            };
            if let Some(field) = field {
                op.path.insert(param.name.to_owned(), field.clone());
            }
        }
        op.status(404, "Not found");
        Ok(())
    }
}

#[derive(Debug)]
pub struct ModelBinding;

impl<T: RouteModel<Key: ApiSchema>> Argument<ModelBinding> for T {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        Bound::<T>::describe(op)
    }
}

impl<T: RouteModel<Key: ApiSchema>> Argument for Bound<T> {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        if let Some(parameter) = op.route.placeholders().find(|p| p.name == T::PARAMETER) {
            let schema = match parameter.field {
                Some(_) => json!({"type": "string"}),
                None => op.schemas.input::<T::Key>()?,
            };
            #[cfg(feature = "database")]
            let schema = column_schema::<T>(schema)?;
            op.path.insert(parameter.name.to_owned(), schema);
        }
        op.status(404, "Not found");
        Ok(())
    }
}

#[cfg(feature = "database")]
fn column_schema<T: 'static>(mut schema: serde_json::Value) -> Result<serde_json::Value> {
    if schema["maximum"].as_u64() == Some(u64::MAX)
        && let Some(binding) = inventory::iter::<crate::model::__RouteBinding>
            .into_iter()
            .find(|binding| (binding.matches_extractor)(std::any::TypeId::of::<T>()))
    {
        schema["maximum"] = json!(crate::model::unsigned_max(binding.connection)?);
    }
    Ok(schema)
}

#[cfg(feature = "database")]
impl<T: super::Resource + ApiSchema> Argument for super::ApiQuery<T> {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        if !T::INCLUDES.is_empty() {
            op.schemas.expanded = Some(std::any::type_name::<T>());
        }
        if !T::FILTERS.is_empty() {
            let schema = op.schemas.output::<T>()?;
            for field in T::FILTERS {
                let property = op.schemas.resolve(&schema)?["properties"]
                    .get(field)
                    .ok_or_else(|| Error::msg(format!("no public schema for filter `{field}`")))?;
                op.parameter(
                    &format!("filter[{field}]"),
                    false,
                    column_schema::<T::Model>(property.clone())?,
                )?;
            }
        }
        if !T::SORTS.is_empty() {
            let sorts: Vec<_> = T::SORTS
                .iter()
                .flat_map(|name| [name.to_string(), format!("-{name}")])
                .collect();
            op.parameter("sort", false, json!({"type":"string", "enum": sorts}))?;
        }
        if !T::INCLUDES.is_empty() {
            op.parameter(
                "include",
                false,
                json!({
                    "type": "array", "minItems": 1, "uniqueItems": true,
                    "items": {"type": "string", "enum": T::INCLUDES},
                }),
            )?;
            op.query["include"]["explode"] = json!(false);
        }
        op.status(400, "Invalid resource query");
        Ok(())
    }
}
