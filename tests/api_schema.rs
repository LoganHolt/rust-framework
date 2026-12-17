use laravel::api::Schemas;
use laravel::validation::{Sometimes, Validate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[test]
fn requests_publish_static_rules_without_calling_application_code() -> laravel::Result<()> {
    fn choice() -> &'static str {
        panic!("constructed a rule during export")
    }

    #[laravel::input]
    struct Contact {
        #[validate(required, email)]
        email: Option<String>,
    }

    #[laravel::input]
    #[validate(anyone)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct EditProject {
        /// The name shown on the dashboard.
        #[validate(required, min_length(2), max_length(80).message("Choose a shorter name."))]
        display_name: Sometimes<String>,
        #[validate(max_length(200))]
        summary: Sometimes<Option<String>>,
        #[validate(required, max_items(3))]
        contacts: Vec<Contact>,
        #[validate(each(required, max_length(10)), min_items(1), distinct)]
        tags: Vec<String>,
        #[validate(one_of([choice()]))]
        category: String,
        #[serde(default)]
        #[validate(between(-5, 10))]
        priority: i32,
    }

    let mut schemas = Schemas::default();
    let input = schemas.input::<EditProject>()?;
    let schema = schemas.resolve(&input)?;
    assert_eq!(schema["required"], json!(["contacts", "tags", "category"]));
    assert_eq!(schema["additionalProperties"], false);
    let fields = &schema["properties"];
    assert_eq!(
        fields["displayName"],
        json!({
            "type": "string", "minLength": 2, "maxLength": 80, "description": "The name shown on the dashboard."
        })
    );
    assert_eq!(
        fields["summary"],
        json!({"anyOf": [{"type": "string", "maxLength": 200}, {"type": "null"}]})
    );
    assert_eq!(fields["category"], json!({"type": "string"}));
    assert_eq!(
        fields["tags"],
        json!({"type": "array", "items": {"type": "string", "minLength": 1, "maxLength": 10}, "minItems": 1, "uniqueItems": true})
    );
    assert_eq!(
        fields["priority"],
        json!({"type": "integer", "minimum": -5, "maximum": 10})
    );
    assert_eq!(fields["contacts"]["minItems"], 1);
    assert_eq!(fields["contacts"]["maxItems"], 3);
    assert_eq!(
        schemas.resolve(&fields["contacts"]["items"])?,
        &json!({
            "type": "object", "properties": {"email": {"type": "string", "format": "email", "minLength": 1}}, "required": ["email"]
        })
    );
    Ok(())
}

#[test]
fn query_parameters_keep_literal_defaults_and_never_run_fallbacks() -> laravel::Result<()> {
    fn limit() -> u32 {
        panic!("called a default function during export")
    }

    #[derive(Serialize, Deserialize, laravel::Enum, laravel::ApiSchema)]
    #[serde(rename_all = "snake_case")]
    enum Status {
        InProgress,
        Archived,
    }

    #[laravel::query]
    struct Search {
        #[serde(rename = "q")]
        term: String,
        status: Option<Status>,
        #[default = 25]
        #[validate(required, min_value(1), max_value(100))]
        page_size: u32,
        #[default = limit()]
        limit: u32,
        #[serde(default = "limit")]
        offset: u32,
        #[default]
        #[validate(one_of(["name", "date"]))]
        sort: String,
    }

    let mut schemas = Schemas::default();
    let input = schemas.input::<Search>()?;
    let schema = schemas.resolve(&input)?;
    assert_eq!(schema["required"], json!(["q"]));
    let fields = &schema["properties"];
    assert_eq!(
        fields["page_size"],
        json!({"type": "integer", "default": 25, "minimum": 1, "maximum": 100})
    );
    assert!(fields["limit"].get("default").is_none());
    assert!(fields["offset"].get("default").is_none());
    assert_eq!(fields["sort"]["enum"], json!(["name", "date"]));
    assert_eq!(
        schemas.resolve(&fields["status"]["anyOf"][0])?["enum"],
        json!(["in_progress", "archived"])
    );
    Ok(())
}

#[test]
fn input_and_output_use_their_own_serde_names_omissions_and_nullability() -> laravel::Result<()> {
    #[derive(Deserialize, Serialize, laravel::ApiSchema)]
    #[serde(rename_all(serialize = "kebab-case", deserialize = "snake_case"))]
    enum Status {
        #[serde(alias = "queued")]
        OnHold,
        #[serde(rename = "open")]
        Active,
    }

    #[derive(Deserialize, Serialize, laravel::ApiSchema)]
    #[serde(rename_all(serialize = "camelCase", deserialize = "kebab-case"))]
    struct Project {
        project_status: Status,
        #[serde(rename(serialize = "cost", deserialize = "price"))]
        value: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        manager: Option<Option<String>>,
        #[serde(skip_deserializing)]
        id: i64,
        #[serde(skip_serializing)]
        token: String,
    }

    let project: Project = serde_json::from_value(json!({"project-status":"queued", "token":"secret"}))?;
    assert_eq!(project.token, "secret");
    assert_eq!(
        serde_json::to_value(project)?,
        json!({"projectStatus":"on-hold", "cost":null, "id":0})
    );

    let mut schemas = Schemas::default();
    let input = schemas.input::<Project>()?;
    let output = schemas.output::<Project>()?;
    let request = schemas.resolve(&input)?;
    let response = schemas.resolve(&output)?;
    assert_eq!(request["required"], json!(["project-status", "token"]));
    assert!(request["properties"].get("id").is_none());
    assert!(request["properties"].get("price").is_some());
    assert_eq!(response["required"], json!(["projectStatus", "cost", "id"]));
    let fields = &response["properties"];
    assert!(fields.get("token").is_none());
    assert_eq!(
        fields["cost"],
        json!({"anyOf": [{"type": "integer"}, {"type": "null"}]})
    );
    assert_eq!(fields["owner"], json!({"type": "string"}));
    assert_eq!(
        fields["manager"],
        json!({"anyOf": [{"type": "string"}, {"type": "null"}]})
    );
    let definitions = schemas.into_definitions();
    assert_eq!(definitions["StatusInput"]["enum"], json!(["on_hold", "queued", "open"]));
    assert_eq!(definitions["Status"]["enum"], json!(["on-hold", "open"]));
    Ok(())
}

#[test]
fn tuples_preserve_parameter_order_and_recursive_types_share_one_definition() -> laravel::Result<()> {
    #[derive(Serialize, laravel::ApiSchema)]
    struct Folder {
        children: Vec<Folder>,
    }

    let mut schemas = Schemas::default();
    let parameters = schemas.input::<(u64, String)>()?;
    assert_eq!(
        schemas.resolve(&parameters)?,
        &json!({
            "type":"array", "minItems":2, "maxItems":2, "prefixItems":[{"type":"integer", "minimum":0, "maximum":u64::MAX}, {"type":"string"}]
        })
    );
    let folder = schemas.output::<Folder>()?;
    assert_eq!(folder, json!({"$ref":"#/components/schemas/Folder"}));
    assert_eq!(schemas.resolve(&folder)?["properties"]["children"]["items"], folder);
    assert_eq!(schemas.into_definitions().len(), 1);
    Ok(())
}

#[test]
fn unsupported_inputs_still_decode_and_fail_only_when_exported() {
    #[derive(Deserialize, Validate)]
    struct Legacy {
        label: String,
    }

    #[laravel::input]
    struct Request {
        nested: Legacy,
    }

    let input: Request = serde_json::from_value(json!({"nested":{"label":"ok"}})).unwrap();
    assert_eq!(input.nested.label, "ok");

    let mut schemas = Schemas::default();
    for _ in 0..2 {
        let error = schemas.input::<Request>().unwrap_err().to_string();
        assert!(
            error.contains("Request.nested") && error.contains("ApiSchema") && error.contains("Legacy"),
            "{error}"
        );
    }
    assert!(
        schemas
            .output::<Value>()
            .unwrap_err()
            .to_string()
            .contains("serde_json::Value")
    );
    assert!(schemas.into_definitions().is_empty());
}

#[test]
fn conflicting_schema_names_cannot_overwrite_a_definition() -> laravel::Result<()> {
    mod old {
        #[derive(serde::Serialize, laravel::ApiSchema)]
        pub struct Project {
            pub old_name: String,
        }
    }
    #[derive(Serialize, laravel::ApiSchema)]
    struct Project {
        name: String,
    }

    let mut schemas = Schemas::default();
    let original = schemas.output::<old::Project>()?;
    let error = schemas.output::<Project>().unwrap_err().to_string();
    assert!(error.contains("old::Project") && error.contains("rename"), "{error}");
    assert_eq!(schemas.resolve(&original)?["required"], json!(["old_name"]));
    Ok(())
}
