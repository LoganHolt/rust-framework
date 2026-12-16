use serde_json::{Map, Value, json};

use crate::routing::{SecurityRequirement, SecurityScheme};
use crate::{Error, Result};

#[derive(Default)]
pub(super) struct Security {
    pub schemes: Map<String, Value>,
}

impl Security {
    pub fn requirements(&mut self, guards: &[SecurityRequirement], authenticated: bool) -> Result<Vec<Value>> {
        if guards.is_empty() {
            return if authenticated {
                Ok(vec![json!({ (self.register(&SecurityScheme::Session)?): [] })])
            } else {
                Ok(Vec::new())
            };
        }

        // Each OpenAPI object requires all its schemes. Separate objects are alternatives...
        let mut options = vec![json!({})];
        for guard in guards {
            let mut next = Vec::new();
            for scheme in &guard.alternatives {
                let name = self.register(scheme)?;
                for option in &options {
                    let mut combined = option.clone();
                    combined[name] = json!([]);
                    if !next.contains(&combined) {
                        next.push(combined);
                    }
                }
            }
            if guard.optional {
                next.extend(options);
            }
            options = next;
        }
        if authenticated {
            options.retain(|option| option.as_object().is_some_and(|o| !o.is_empty()));
        }

        Ok(options)
    }

    fn register(&mut self, scheme: &SecurityScheme) -> Result<&'static str> {
        let (name, definition) = match *scheme {
            SecurityScheme::Bearer { name } => (name, json!({"type": "http", "scheme": "bearer"})),
            SecurityScheme::ApiKey { name, header } => {
                (name, json!({"type": "apiKey", "in": "header", "name": header}))
            }
            SecurityScheme::Session => (
                "session",
                json!({"type": "apiKey", "in": "cookie", "name": crate::config().session.cookie}),
            ),
            SecurityScheme::Unknown(guard) => {
                return Err(Error::msg(format!(
                    "describe the `{guard}` request guard with `#[laravel::security]`"
                )));
            }
        };
        if self.schemes.entry(name).or_insert(definition.clone()) != &definition {
            return Err(Error::msg(format!("multiple security schemes use the name `{name}`")));
        }

        Ok(name)
    }
}
