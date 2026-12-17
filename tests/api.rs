use laravel::api::document;
use laravel::auth::{Authenticatable, Authenticate, RememberToken, RequestGuard};
use laravel::hash::PasswordHash;
use laravel::http::{Created, NoContent};
use laravel::testing::prelude::*;
use serde_json::Value;

#[derive(Clone, Authenticatable)]
struct User {
    id: i64,
    password: Option<PasswordHash>,
    remember_token: Option<RememberToken>,
}

struct Tokens;

#[laravel::security(bearer, name = "apiToken")]
impl RequestGuard for Tokens {
    type User = User;

    async fn user(&self, request: &mut Request) -> laravel::Result<Option<User>> {
        Ok((request.bearer_token() == Some("test-token")).then_some(User {
            id: 42,
            password: None,
            remember_token: None,
        }))
    }
}

mod projects {
    use super::*;

    #[laravel::input]
    #[validate(authenticated)]
    pub struct NewProject {
        /// The name shown on the dashboard.
        #[validate(required, max_length(5))]
        name: String,
    }

    #[derive(serde::Serialize, laravel::ApiSchema)]
    pub struct ProjectResource {
        owner: i64,
        name: String,
    }

    /// Create a project
    ///
    /// The caller owns the new project.
    #[laravel::endpoint(example = json!({"name": "Atlas"}), response(403, "Cannot create projects"))]
    pub async fn store(
        Authenticated(user): Authenticated<User>,
        Valid(project): Valid<NewProject>,
    ) -> laravel::Result<Created<ProjectResource>> {
        Ok(Created(ProjectResource {
            owner: user.id,
            name: project.name,
        }))
    }

    #[laravel::query]
    pub struct Filters {
        #[default = 20]
        #[validate(min_value(1), max_value(100))]
        limit: u32,
    }

    #[laravel::endpoint(id = "listTeamProjects", tag = "Teams")]
    pub async fn index(Params(team): Params<u64>, Query(filters): Query<Filters>) -> Json<Vec<u64>> {
        Json(vec![team, u64::from(filters.limit)])
    }

    #[laravel::endpoint]
    pub async fn destroy(_id: laravel::http::RequestId) -> NoContent {
        NoContent
    }
}

fn application(routes: impl FnOnce(&mut Router) + 'static) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("API_TITLE", "Projects API")
        .with_env("API_VERSION", "2.0")
        .with_env("API_SERVER", "https://example.com")
        .with_services(|app| {
            app.instance(Tokens);
        })
        .with_routing(move |routing, _| {
            routing.api_prefix("/v2").api(routes);
        })
        .create()
}

#[tokio::test]
async fn a_registered_endpoint_describes_the_request_and_response_it_serves() {
    let app = application(|route| {
        route.middleware(Authenticate::via::<Tokens>()).group(|route| {
            route.post("/projects", projects::store);
        });
        route.get("/internal", async || "private");
    });
    let spec = app.scope(async || document()).await.unwrap();
    assert_eq!(spec["info"], json!({"title": "Projects API", "version": "2.0"}));
    assert_eq!(spec["servers"][0]["url"], "https://example.com");
    assert_eq!(spec["paths"].as_object().unwrap().len(), 1);
    let store = &spec["paths"]["/v2/projects"]["post"];
    assert_eq!(store["operationId"], "createProject");
    assert_eq!(store["summary"], "Create a project");
    assert_eq!(store["description"], "The caller owns the new project.");
    assert_eq!(store["security"], json!([{"apiToken": []}]));
    assert_eq!(spec["components"]["securitySchemes"]["apiToken"]["scheme"], "bearer");
    let body = &store["requestBody"]["content"]["application/json"];
    let input = spec
        .pointer(body["schema"]["$ref"].as_str().unwrap().trim_start_matches('#'))
        .unwrap();
    assert_eq!(input["required"], json!(["name"]));
    assert_eq!(input["properties"]["name"]["minLength"], 1);
    assert_eq!(input["properties"]["name"]["maxLength"], 5);
    assert_eq!(store["responses"]["403"]["description"], "Cannot create projects");
    assert!(store["responses"].get("400").is_some());
    assert!(store["responses"].get("401").is_some());
    assert!(store["responses"].get("422").is_some());
    assert_eq!(
        store["responses"]["201"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/ProjectResource"
    );

    app.post("/v2/projects")
        .json(&body["example"])
        .await
        .assert_unauthorized();
    let post = || app.post("/v2/projects").header("authorization", "Bearer test-token");
    post()
        .json(&body["example"])
        .await
        .assert_created()
        .assert_exact_json(json!({"owner": 42, "name":"Atlas"}));
    post()
        .header("content-type", "application/json")
        .body("{")
        .await
        .assert_bad_request();
    for name in ["", "Atlas!"] {
        post()
            .json(json!({"name": name}))
            .await
            .assert_unprocessable()
            .assert_json_count_at("errors.name", 1);
    }
}

#[tokio::test]
async fn parameters_follow_the_route_and_query_defaults() {
    let app = application(|route| {
        route.get("/teams/{team}/projects", projects::index);
        route.delete("/projects/{project}", projects::destroy);
    });
    let spec = app.scope(async || document()).await.unwrap();
    let paths = &spec["paths"];
    let list = &paths["/v2/teams/{team}/projects"]["get"];
    assert_eq!(list["tags"], json!(["Teams"]));
    assert_eq!(list["operationId"], "listTeamProjects");
    assert_eq!(list["parameters"][0]["name"], "team");
    assert_eq!(list["parameters"][0]["schema"]["type"], "integer");
    assert_eq!(list["parameters"][1]["schema"]["default"], 20);
    assert_eq!(list["parameters"][1]["required"], false);
    assert_eq!(spec["components"]["schemas"], json!({}));
    assert!(list["responses"].get("400").is_none());
    assert!(paths["/v2/teams/{team}/projects"].get("head").is_none());
    let delete = &paths["/v2/projects/{project}"]["delete"];
    assert_eq!(delete["responses"]["204"], json!({"description": "No content"}));

    app.get("/v2/teams/7/projects?limit=0")
        .await
        .assert_exact_json(json!([7, 20]));
}

#[tokio::test]
async fn optional_paths_and_credentials_describe_each_client_choice() {
    #[laravel::endpoint(response(200, u32, "Number of visits"))]
    async fn visits() -> Json<Value> {
        Json(json!(0))
    }

    #[laravel::endpoint(response(200, laravel::pagination::Paginator<u32>, "Paged visits"))]
    async fn paged_visits() -> laravel::http::Response {
        Json(json!({})).into_response()
    }

    #[laravel::endpoint(response(200, laravel::pagination::SimplePaginator<u32>, "Simple paged visits"))]
    async fn simple_visits() -> laravel::http::Response {
        Json(json!({})).into_response()
    }

    let app = application(|route| {
        route
            .get("/visits/{month?}", visits)
            .middleware(Authenticate::via::<Tokens>().or_session().optional());
        route.get("/visits-paged", paged_visits);
        route.get("/visits-simple", simple_visits);
    });
    let spec = app.scope(async || document()).await.unwrap();
    let monthly = &spec["paths"]["/v2/visits/{month}"]["get"];
    let all = &spec["paths"]["/v2/visits"]["get"];
    let paged = &spec["paths"]["/v2/visits-paged"]["get"];
    let simple = &spec["paths"]["/v2/visits-simple"]["get"];
    assert_eq!(paged["parameters"][0]["name"], "page");
    assert_eq!(paged["parameters"][0]["schema"]["default"], 1);
    assert_eq!(simple["parameters"][0]["name"], "page");
    let simple_props = &simple["responses"]["200"]["content"]["application/json"]["schema"]["properties"];
    assert!(simple_props.get("current_page_url").is_some());
    assert!(simple_props.get("total").is_none());
    assert_eq!(monthly["parameters"][0]["required"], true);
    assert!(all.get("parameters").is_none());
    assert_ne!(monthly["operationId"], all["operationId"]);
    assert_eq!(all["security"], json!([{"apiToken": []}, {"session": []}, {}]));
    assert!(all["responses"].get("401").is_none());
    assert_eq!(
        all["responses"]["200"]["content"]["application/json"]["schema"]["type"],
        "integer"
    );
}

#[tokio::test]
async fn an_ambiguous_client_method_or_opaque_response_fails_export() {
    #[laravel::endpoint(id = "deleteProject")]
    async fn purge() -> NoContent {
        NoContent
    }

    let app = application(|route| {
        route.delete("/projects", projects::destroy);
        route.delete("/archive", purge);
    });
    let error = app.scope(async || document()).await.unwrap_err();
    assert!(error.to_string().contains("deleteProject"), "{error}");

    #[laravel::endpoint]
    async fn opaque() -> Json<Value> {
        Json(json!({}))
    }

    let app = application(|route| {
        route.get("/opaque", opaque);
    });
    let error = app.scope(async || document()).await.unwrap_err();
    assert!(error.to_string().contains("/opaque"), "{error}");
}

#[tokio::test]
async fn invalid_examples_fail_export() {
    #[laravel::input]
    #[validate(anyone)]
    struct UpdateProject {
        title: laravel::validation::Sometimes<String>,
    }

    #[laravel::endpoint(example = json!({}))]
    async fn missing_required(_body: Valid<projects::NewProject>) -> NoContent {
        NoContent
    }

    #[laravel::endpoint(example = json!({"name": 42}))]
    async fn wrong_type(_body: Json<projects::NewProject>) -> NoContent {
        NoContent
    }

    #[laravel::endpoint(example = json!({"name": "Atlas"}))]
    async fn renamed_optional_field(_body: Valid<UpdateProject>) -> NoContent {
        NoContent
    }

    #[laravel::endpoint(example = json!({"title": "Atlas"}))]
    async fn valid_patch(_body: Valid<UpdateProject>) -> NoContent {
        NoContent
    }

    let missing = application(|route| {
        route.post("/missing", missing_required);
    })
    .scope(async || document())
    .await
    .unwrap_err();
    assert!(missing.to_string().contains("missing field"), "{missing}");

    let wrong = application(|route| {
        route.post("/wrong", wrong_type);
    })
    .scope(async || document())
    .await
    .unwrap_err();
    assert!(wrong.to_string().contains("invalid type"), "{wrong}");

    let unknown = application(|route| {
        route.patch("/unknown", renamed_optional_field);
    })
    .scope(async || document())
    .await
    .unwrap_err();
    assert!(unknown.to_string().contains("unknown field `name`"), "{unknown}");

    let spec = application(|route| {
        route.patch("/valid", valid_patch);
    })
    .scope(async || document())
    .await
    .unwrap();
    assert_eq!(
        spec["paths"]["/v2/valid"]["patch"]["requestBody"]["content"]["application/json"]["example"],
        json!({"title": "Atlas"})
    );
}
