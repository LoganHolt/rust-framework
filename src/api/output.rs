use serde_json::{Value, json};

use super::{ApiSchema, Contract, Operation, Schemas};
use crate::http::{Created, Json, NoContent, Response};
#[cfg(feature = "database")]
use crate::pagination::CursorPaginator;
use crate::pagination::{Paginator, SimplePaginator};
use crate::{Error, Result};

#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't describe an API response",
    note = "specify the response with `#[laravel::endpoint(response(200, Resource, \"OK\"))]`"
)]
pub trait Output {
    fn describe(op: &mut Operation<'_>) -> Result<()>;
}

impl<T: Output, E> Output for Result<T, E> {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        T::describe(op)
    }
}

impl<T: ApiSchema> Output for Json<T> {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        op.json::<T>(200, "OK")
    }
}

impl<T: ApiSchema> Output for Created<T> {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        op.json::<T>(201, "Created")
    }
}

impl Output for NoContent {
    fn describe(op: &mut Operation<'_>) -> Result<()> {
        op.status(204, "No content");
        Ok(())
    }
}

impl Output for Response {
    fn describe(_: &mut Operation<'_>) -> Result<()> {
        Err(Error::msg(
            "describe the response with `#[laravel::endpoint(response(200, Resource, \"OK\"))]`",
        ))
    }
}

impl<T: ApiSchema> ApiSchema for Paginator<T> {
    const __PAGE_PARAM: Option<&'static str> = Some("page");

    fn schema(schemas: &mut Schemas, contract: Contract) -> Result<Value> {
        let number = json!({"type": "integer", "minimum": 1});
        let url = json!({"type": "string"});
        let optional_url = json!({"type": ["string", "null"]});
        let position = json!({"type": ["integer", "null"], "minimum": 1});
        let link = json!({
            "type": "object", "required": ["url", "label", "active"],
            "properties": {
                "url": optional_url, "label": {"type":"string"},
                "active": {"type":"boolean"}, "page": position,
            },
        });
        let properties = json!({
            "current_page": number,
            "data": {"type": "array", "items": T::schema(schemas, contract)?},
            "first_page_url": url, "from": position,
            "last_page": number, "last_page_url": url,
            "links": {"type": "array", "items": link},
            "next_page_url": optional_url, "path": url, "per_page": number,
            "prev_page_url": optional_url, "to": position, "total": {"type": "integer", "minimum": 0},
        });
        Ok(page_object(&properties))
    }
}

impl<T: ApiSchema> ApiSchema for SimplePaginator<T> {
    const __PAGE_PARAM: Option<&'static str> = Some("page");

    fn schema(schemas: &mut Schemas, contract: Contract) -> Result<Value> {
        let number = json!({"type": "integer", "minimum": 1});
        let url = json!({"type": "string"});
        let optional_url = json!({"type": ["string", "null"]});
        let position = json!({"type": ["integer", "null"], "minimum": 1});
        let properties = json!({
            "current_page": number,
            "current_page_url": url,
            "data": {"type": "array", "items": T::schema(schemas, contract)?},
            "first_page_url": url,
            "from": position,
            "next_page_url": optional_url,
            "path": url,
            "per_page": number,
            "prev_page_url": optional_url,
            "to": position,
        });
        Ok(page_object(&properties))
    }
}

#[cfg(feature = "database")]
impl<T: ApiSchema> ApiSchema for CursorPaginator<T> {
    const __PAGE_PARAM: Option<&'static str> = Some("cursor");

    fn schema(schemas: &mut Schemas, contract: Contract) -> Result<Value> {
        let optional_string = json!({"type": ["string", "null"]});
        let properties = json!({
            "data": {"type": "array", "items": T::schema(schemas, contract)?},
            "path": {"type": "string"},
            "per_page": {"type": "integer", "minimum": 1},
            "next_cursor": optional_string,
            "next_page_url": optional_string,
            "prev_cursor": optional_string,
            "prev_page_url": optional_string,
        });
        Ok(page_object(&properties))
    }
}

fn page_object(properties: &Value) -> Value {
    let required: Vec<_> = properties.as_object().unwrap().keys().collect();
    json!({"type": "object", "required": required, "properties": properties})
}
