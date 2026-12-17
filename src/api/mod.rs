//! Describe JSON endpoints with [`#[laravel::endpoint]`](crate::endpoint) and export their
//! [OpenAPI document](document) for documentation sites and client generators.

pub(crate) mod commands;
mod input;
mod operation;
mod output;
#[cfg(feature = "database")]
mod query;
mod schema;
mod security;

#[cfg(feature = "database")]
pub use query::{ApiIncludes, ApiQuery, ApplyQuery, Include, Resource, ResourceQuery};
pub use schema::{ApiSchema, Contract, Schemas};

#[doc(hidden)]
pub mod __private {
    use super::operation::Operation;
    pub use super::schema::{Field, UnknownField, define};
    use crate::Result;
    use crate::routing::{HandlerId, RouteHandler};
    #[cfg(feature = "database")]
    pub use laravel_database::model::__with_bounded;
    pub use serde_json::{Value, json};

    #[derive(Debug)]
    pub struct __Endpoint {
        pub handler: fn() -> HandlerId,
        pub docs: &'static [&'static str],
        pub describe: fn(&mut Operation<'_>) -> Result<()>,
    }

    inventory::collect!(__Endpoint);

    pub fn __handler<H: RouteHandler<T>, T>(handler: H) -> HandlerId {
        HandlerId::of(handler)
    }

    pub fn __compute<M, T>(model: &M, compute: impl FnOnce(&M) -> T) -> T {
        compute(model)
    }
}

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use serde_json::{Value, json};

use self::__private::__Endpoint;
use self::operation::Operation;
use self::security::Security;
use crate::context::{Context, Internals};
use crate::routing::{RouteInfo, RouteInfoInternals, RouteTable};
use crate::str::Str;
use crate::{Error, Result};

/// Build the current application's OpenAPI 3.1 document. Only registered routes whose
/// handler has `#[laravel::endpoint]` appear in the document.
///
/// ```no_run
/// # fn example() -> laravel::Result<()> {
/// let spec = laravel::api::document()?;
/// assert_eq!(spec["paths"]["/api/projects"]["get"]["operationId"], "listProjects");
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails when a route can't be described or two declarations conflict, such as two
/// handlers that specify the same operation ID.
///
/// # Panics
///
/// Panics outside an application context.
pub fn document() -> Result<Value> {
    let context = Context::expect("laravel::api::document()");
    let config = context.config();
    let endpoints: HashMap<_, _> = inventory::iter::<__Endpoint>
        .into_iter()
        .map(|endpoint| ((endpoint.handler)(), endpoint))
        .collect();
    let mut document = Document::default();

    for route in context.part::<RouteTable>().iter() {
        if let Some(endpoint) = route.handler_id().and_then(|id| endpoints.get(&id)) {
            document
                .add(route, endpoint)
                .map_err(|error| error.context(format!("can't document `{}` ({})", route.uri, route.handler)))?;
        }
    }

    Ok(json!({
        "openapi": "3.1.2",
        "info": {
            "title": config.api.title.as_ref().unwrap_or(&config.app.name),
            "version": config.api.version,
        },
        "servers": [{"url": config.api.server.as_ref().unwrap_or(&config.app.url)}],
        "paths": document.paths,
        "components": {
            "schemas": document.schemas.referenced_by(&document.paths),
            "securitySchemes": document.security.schemes,
        },
    }))
}

#[derive(Default)]
struct Document {
    paths: serde_json::Map<String, Value>,
    ids: HashSet<String>,
    schemas: Schemas,
    security: Security,
}

impl Document {
    fn add(&mut self, route: &RouteInfo, endpoint: &__Endpoint) -> Result<()> {
        self.schemas.expanded = None;
        let mut operation = Operation::new(route, &mut self.schemas);
        (endpoint.describe)(&mut operation)?;
        let (id, mut spec) = operation.finish(endpoint.docs, &mut self.security)?;
        let template = route.path_template();
        let mut path = template.as_str();
        let optional = route.placeholders().filter(|p| p.optional).count();

        for omitted in 0..=optional {
            if omitted > 0 {
                let (prefix, segment) = path.rsplit_once('/').expect("optional segment");
                let name = segment.trim_matches(['{', '}']);
                if let Some(params) = spec["parameters"].as_array_mut() {
                    params.retain(|p| p["in"] != "path" || p["name"] != name);
                    if params.is_empty()
                        && let Some(object) = spec.as_object_mut()
                    {
                        object.remove("parameters");
                    }
                }
                path = if prefix.is_empty() { "/" } else { prefix };
            }
            for method in route.explicit_methods() {
                let method = method.as_str().to_ascii_lowercase();
                let mut operation_id = id.clone();
                if route.explicit_methods().len() > 1 {
                    operation_id.push_str(&method.studly());
                }
                if omitted > 0 {
                    let _ = write!(operation_id, "Variant{omitted}");
                }
                self.insert(path, &method, operation_id, spec.clone())?;
            }
        }

        Ok(())
    }

    fn insert(&mut self, path: &str, method: &str, id: String, mut spec: Value) -> Result<()> {
        if !self.ids.insert(id.clone()) {
            return Err(Error::msg(format!(
                "duplicate operation ID `{id}`; set a unique `#[laravel::endpoint(id = \"...\")]`"
            )));
        }

        let item = self.paths.entry(path).or_insert_with(|| json!({}));
        if item.get(method).is_some() {
            return Err(Error::msg(format!("duplicate {method} operation for `{path}`")));
        }
        spec["operationId"] = Value::String(id);
        item[method] = spec;
        Ok(())
    }
}
