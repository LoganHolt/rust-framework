use serde_json::{Map, Value, json};

use super::input::Argument;
use super::output::Output;
use super::security::Security;
use super::{ApiSchema, Schemas};
use crate::routing::{RouteInfo, RouteInfoInternals};
use crate::str::Str;
use crate::{Error, Result};

#[derive(Debug)]
pub struct Operation<'a> {
    pub(super) route: &'a RouteInfo,
    pub(super) schemas: &'a mut Schemas,
    pub(super) authenticated: bool,
    pub(super) body: Option<Value>,
    pub(super) path: Map<String, Value>,
    pub(super) query: Map<String, Value>,
    pub(super) responses: Map<String, Value>,
    id: String,
    tag: String,
}

impl<'a> Operation<'a> {
    pub(super) fn new(route: &'a RouteInfo, schemas: &'a mut Schemas) -> Self {
        let mut parts = route.handler.rsplit("::");
        let action = parts.next().unwrap();
        let resource = parts.next().unwrap_or("api");
        let name = resource.singular().studly();
        let id = match action {
            "index" => format!("list{}", resource.studly()),
            "show" => format!("get{name}"),
            "store" => format!("create{name}"),
            "update" => format!("update{name}"),
            "destroy" => format!("delete{name}"),
            _ => action.camel(),
        };

        Self {
            route,
            schemas,
            id,
            tag: resource.headline(),
            authenticated: false,
            body: None,
            path: Map::new(),
            query: Map::new(),
            responses: Map::new(),
        }
    }

    pub fn id(&mut self, id: &str) {
        self.id = id.into();
    }

    pub fn tag(&mut self, tag: &str) {
        self.tag = tag.into();
    }

    pub fn argument<T: Argument<K>, K>(&mut self) -> Result<()> {
        T::describe(self)
    }

    pub fn example(&mut self, example: Value) -> Result<()> {
        let body = self
            .body
            .as_mut()
            .ok_or_else(|| Error::msg("`example` needs a request body"))?;
        body["content"]["application/json"]["example"] = example;
        Ok(())
    }

    pub fn output<T: Output>(&mut self) -> Result<()> {
        T::describe(self)
    }

    pub fn json<T: ApiSchema>(&mut self, status: u16, description: &str) -> Result<()> {
        if T::PAGINATED && (200..300).contains(&status) && !self.query.contains_key("page") {
            self.parameter("page", false, json!({"type": "integer", "minimum": 1, "default": 1}))?;
        }
        let schema = self.schemas.output::<T>()?;
        self.responses.insert(
            status.to_string(),
            json!({
                "description": description,
                "content": {"application/json": {"schema": schema}},
            }),
        );
        Ok(())
    }

    pub fn status(&mut self, status: u16, description: &str) {
        self.responses
            .insert(status.to_string(), json!({"description": description}));
    }

    pub(super) fn parameter(&mut self, name: &str, required: bool, schema: Value) -> Result<()> {
        let mut parameter = json!({"in": "query", "name": name, "required": required});
        if let Some(description) = schema.get("description") {
            parameter["description"] = description.clone();
        }
        parameter["schema"] = schema;
        if self.query.insert(name.to_owned(), parameter).is_some() {
            return Err(Error::msg(format!("two arguments read the `{name}` query parameter")));
        }
        Ok(())
    }

    pub(super) fn finish(mut self, docs: &[&str], security: &mut Security) -> Result<(String, Value)> {
        let docs = docs
            .iter()
            .map(|line| line.strip_prefix(' ').unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n");
        let (summary, description) = docs.trim().split_once("\n\n").unwrap_or((docs.trim(), ""));
        let mut spec = json!({"tags": [self.tag]});
        spec["summary"] = Value::String(if summary.is_empty() {
            self.id.headline()
        } else {
            summary.replace('\n', " ")
        });
        if !description.is_empty() {
            spec["description"] = Value::String(description.trim().to_owned());
        }

        let options = security.requirements(self.route.security(), self.authenticated)?;
        if !options.is_empty() {
            if !options.iter().any(|o| o == &json!({})) {
                self.responses
                    .entry("401")
                    .or_insert_with(|| json!({"description": "Unauthenticated"}));
            }
            spec["security"] = Value::Array(options);
        }

        let mut parameters = Vec::new();
        for param in self.route.placeholders() {
            let schema = self.path.remove(param.name).unwrap_or_else(|| json!({"type":"string"}));
            parameters.push(json!({"in":"path", "name":param.name, "required":true, "schema":schema}));
        }
        parameters.extend(self.query.into_values());
        if !parameters.is_empty() {
            spec["parameters"] = Value::Array(parameters);
        }
        if let Some(body) = self.body {
            spec["requestBody"] = body;
        }
        spec["responses"] = Value::Object(self.responses);
        Ok((self.id, spec))
    }
}
