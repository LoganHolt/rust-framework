use axum::extract::FromRequestParts;
use laravel::api::{Schemas, document};
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::model::{BelongsTo, HasMany, model};
use laravel::pagination::{CursorPaginator, Paginator, SimplePaginator};
use laravel::testing::prelude::*;
use serde::{Deserialize, Serialize};

use crate::support::{on_each_database, statements};

#[derive(Clone, Debug, Serialize, Deserialize, Enum, laravel::ApiSchema)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Active,
    Archived,
}

#[model]
pub struct Project {
    pub id: u64,
    pub team_id: i64,
    pub owner_id: Option<u64>,
    pub display_name: String,
    pub status: Status,
    #[belongs_to]
    pub owner: BelongsTo<Option<Owner>>,
    #[has_many(filter = Invoice::sent.eq(true))]
    pub invoices: HasMany<Invoice>,
}

#[model]
pub struct Owner {
    pub id: u64,
    pub name: String,
    pub email: String,
}

#[model]
pub struct Invoice {
    pub id: i64,
    pub project_id: u64,
    pub team_id: i64,
    pub sent: bool,
    pub paid: bool,
    #[belongs_to]
    pub project: BelongsTo<Project>,
}

#[laravel::resource(model = Owner)]
struct OwnerResource {
    name: String,
}

#[laravel::resource(model = Invoice)]
struct InvoiceResource {
    id: i64,
    #[include]
    project: ProjectSummary,
}

#[laravel::resource(model = Project)]
struct ProjectSummary {
    id: u64,
}

#[laravel::resource(model = Project)]
#[serde(rename_all = "camelCase")]
struct ProjectResource {
    #[filterable]
    id: u64,
    #[filterable]
    owner_id: Option<u64>,
    #[sortable]
    #[filterable]
    display_name: String,
    #[filterable]
    status: Status,
    #[include]
    owner: Option<OwnerResource>,
    #[include(limit = 2)]
    #[serde(rename = "bills")]
    invoices: Vec<InvoiceResource>,
}

#[laravel::endpoint]
async fn index(query: ApiQuery<ProjectResource>) -> laravel::Result<Json<Paginator<ProjectResource>>> {
    let query = query
        .constrain(ProjectResource::invoices, Invoice::team_id.eq(1))
        .constrain(ProjectResource::invoices, Invoice::paid.eq(false));
    let projects = Project::query()
        .filter(Project::team_id.eq(1))
        .apply(query)
        .paginate(2)
        .await?;

    Ok(Json(projects))
}

#[laravel::endpoint]
async fn show(project: Project) -> Json<ProjectResource> {
    Json(ProjectResource::from(project))
}

#[laravel::endpoint]
async fn show_with_includes(
    project: Project,
    query: ApiIncludes<ProjectResource>,
) -> laravel::Result<Json<ProjectResource>> {
    let query = query
        .constrain(ProjectResource::invoices, Invoice::team_id.eq(1))
        .constrain(ProjectResource::invoices, Invoice::paid.eq(false));
    Ok(Json(query.load(project).await?))
}

#[laravel::endpoint]
async fn simple_index(query: ApiQuery<ProjectResource>) -> laravel::Result<Json<SimplePaginator<ProjectResource>>> {
    let projects = Project::query()
        .filter(Project::team_id.eq(1))
        .apply(query)
        .simple_paginate(2)
        .await?;
    Ok(Json(projects))
}

#[laravel::endpoint]
async fn cursor_index(query: ApiQuery<ProjectResource>) -> laravel::Result<Json<CursorPaginator<ProjectResource>>> {
    let projects = Project::query()
        .filter(Project::team_id.eq(1))
        .apply(query)
        .cursor_paginate(2)
        .await?;
    Ok(Json(projects))
}

#[laravel::endpoint]
async fn show_by_owner(project: Project) -> Json<ProjectResource> {
    Json(ProjectResource::from(project))
}

#[laravel::endpoint]
async fn show_by_name(project: Project) -> Json<ProjectResource> {
    Json(ProjectResource::from(project))
}

async fn preview(query: ApiQuery<ProjectResource>) -> laravel::Result<Json<Vec<ProjectResource>>> {
    if query.includes(ProjectResource::invoices) {
        return Err(laravel::abort(403));
    }

    Ok(Json(
        Project::query()
            .filter(Project::team_id.eq(1))
            .with_where(Project::owner, Owner::id.ne(7))
            .apply(query)
            .get()
            .await?,
    ))
}

fn app(connection: ConnectionConfig) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/projects", index);
                route.get("/projects/simple", simple_index);
                route.get("/projects/cursor", cursor_index);
                route.get("/projects/{project}", show);
                route.get("/projects/{project}/details", show_with_includes);
                route.get("/projects/by-owner/{project:owner_id}", show_by_owner);
                route.get("/projects/by-name/{project:display_name}", show_by_name);
                route.get("/preview", preview);
            });
        })
        .create()
}

async fn seed() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    for statement in [
        "CREATE TABLE projects (id BIGINT PRIMARY KEY, team_id BIGINT, owner_id BIGINT, display_name TEXT, status TEXT)",
        "CREATE TABLE owners (id BIGINT PRIMARY KEY, name TEXT, email TEXT)",
        "CREATE TABLE invoices (id BIGINT PRIMARY KEY, project_id BIGINT, team_id BIGINT, sent BOOLEAN, paid BOOLEAN)",
        "INSERT INTO owners VALUES (7, 'Sam', 'sam@example.com')",
        "INSERT INTO projects VALUES (1, 1, 7, 'Zephyr', 'active'), (2, 1, NULL, 'Zephyr', 'active'),
          (3, 1, 7, 'Atlas', 'active'), (4, 1, 7, 'Archive', 'archived'), (5, 2, 7, 'Zephyr', 'active')",
        "INSERT INTO invoices VALUES (1, 1, 1, true, false), (2, 1, 2, true, false), (3, 1, 1, false, false),
          (4, 1, 1, true, true), (5, 1, 1, true, false), (6, 2, 2, true, false), (7, 3, 1, true, false)",
    ] {
        connection.query(statement).statement().await?;
    }

    Ok(())
}

on_each_database! {
    scoped_pages_load_only_requested_fields_and_keep_filters_in_links => "api_projects",
    collections_are_bounded_per_parent_and_never_truncated => "api_collections",
    filters_and_route_keys_respect_the_database_integer_range => "api_keys",
}

async fn filters_and_route_keys_respect_the_database_integer_range(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        seed().await?;
        let unsigned = matches!(
            db::default_connection()?.driver(),
            db::Driver::MySql | db::Driver::MariaDb
        );
        let maximum = if unsigned { u64::MAX } else { i64::MAX as u64 };
        let spec = document()?;
        let filters = spec["paths"]["/projects"]["get"]["parameters"].as_array().unwrap();
        let id = filters.iter().find(|p| p["name"] == "filter[id]").unwrap();
        let owner_id = filters.iter().find(|p| p["name"] == "filter[ownerId]").unwrap();
        assert_eq!(id["schema"]["maximum"], maximum);
        assert_eq!(
            owner_id["schema"],
            json!({"type": "integer", "minimum": 0, "maximum": maximum})
        );
        assert_eq!(
            spec["paths"]["/projects/{project}"]["get"]["parameters"][0]["schema"]["maximum"],
            maximum
        );
        assert_eq!(
            spec["paths"]["/projects/by-owner/{project}"]["get"]["parameters"][0]["schema"],
            json!({"type": "integer", "minimum": 0, "maximum": maximum})
        );
        assert_eq!(
            spec["paths"]["/projects/by-name/{project}"]["get"]["parameters"][0]["schema"],
            json!({"type": "string"})
        );

        app.get(format!("/projects?filter[id]={maximum}"))
            .await
            .assert_ok()
            .assert_json_path("total", 0);
        let too_large = u128::from(maximum) + 1;
        app.get(format!("/projects?filter[id]={too_large}"))
            .header("accept", "application/json")
            .await
            .assert_bad_request()
            .assert_json_path("message", "Invalid query parameter `filter[id]`.");
        app.get(format!("/projects/{too_large}")).await.assert_not_found();
        Ok(())
    })
    .await
}

async fn scoped_pages_load_only_requested_fields_and_keep_filters_in_links(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        seed().await?;
        let path = "/projects?filter%5Bstatus%5D=active&sort=-displayName&include=owner,bills";
        let (page, sql) = statements(async || Ok(app.get(path).await.assert_ok().json())).await?;
        assert_eq!(sql.len(), 4, "count, page, owners and invoices: {sql:#?}");
        assert!(
            !sql[2].to_ascii_lowercase().contains("row_number"),
            "single-record includes must not wrap in row_number(): {}",
            sql[2]
        );
        assert_eq!(page["total"], 3);
        assert_eq!(page["last_page"], 2);
        assert_eq!(page["data"], json!([
            {"id": 1, "ownerId": 7, "displayName": "Zephyr", "status": "active", "owner": {"name": "Sam"}, "bills": [{"id": 1}, {"id": 5}]},
            {"id": 2, "ownerId": null, "displayName": "Zephyr", "status": "active", "owner": null, "bills": []}
        ]));

        let next = page["next_page_url"].as_str().unwrap();
        let (page, sql) = statements(async || Ok(app.get(next).await.assert_ok().json())).await?;
        assert_eq!(sql.len(), 4, "one parent needs the same queries as two: {sql:#?}");
        assert_eq!(page["current_page"], 2);
        assert_eq!(page["total"], 3);
        assert_eq!(page["data"], json!([
            {"id": 3, "ownerId": 7, "displayName": "Atlas", "status": "active", "owner": {"name": "Sam"}, "bills": [{"id": 7}]}
        ]));

        let page = app.get("/projects?filter[status]=active&sort=displayName").await.assert_ok().json();
        assert_eq!(page["data"][0]["id"], 3);
        app.get("/preview?filter[id]=1&filter[displayName]=Zephyr").await.assert_ok().assert_exact_json(json!([
            {"id": 1, "ownerId": 7, "displayName": "Zephyr", "status": "active"}
        ]));
        app.get("/preview?filter[id]=1&include=owner").await.assert_ok().assert_exact_json(json!([
            {"id": 1, "ownerId": 7, "displayName": "Zephyr", "status": "active", "owner": null}
        ]));
        app.get("/preview?filter[id]=1&filter[displayName]=Atlas").await.assert_ok().assert_exact_json(json!([]));

        Ok(())
    }).await
}

async fn collections_are_bounded_per_parent_and_never_truncated(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        seed().await?;
        db::query!("INSERT INTO invoices VALUES (8, 2, 1, true, false), (9, 2, 1, true, false)")
            .statement()
            .await?;
        let page = app.get("/projects?include=bills").await.assert_ok().json();
        assert_eq!(page["data"][0]["bills"], json!([{"id": 1}, {"id": 5}]));
        assert_eq!(page["data"][1]["bills"], json!([{"id": 8}, {"id": 9}]));

        db::query!("INSERT INTO invoices VALUES (10, 2, 1, true, false)")
            .statement()
            .await?;
        app.get("/projects?include=bills")
            .header("accept", "application/json")
            .await
            .assert_bad_request()
            .assert_json_path("message", "The `bills` relationship exceeds its per-record limit of 2.");
        app.get("/projects?include=bills&page=2").await.assert_ok();
        app.get("/projects").await.assert_ok();

        Ok(())
    })
    .await
}

#[tokio::test]
async fn nullable_includes_distinguish_omitted_absent_and_present() -> laravel::Result<()> {
    let app = app(ConnectionConfig::new("sqlite::memory:"));
    app.scope(async || {
        seed().await?;
        let project = Project::query()
            .with((Project::owner, Project::invoices))
            .find_or_fail(1)
            .await?;
        let plain = ProjectResource::from(project);
        assert!(plain.owner.is_none());
        assert!(plain.invoices.is_none());
        assert_eq!(
            json!(plain),
            json!({"id": 1, "ownerId": 7, "displayName": "Zephyr", "status": "active"})
        );

        let mut parts = axum::http::Request::get("/projects?include=owner")
            .body(())?
            .into_parts()
            .0;
        let query = ApiQuery::<ProjectResource>::from_request_parts(&mut parts, &()).await?;
        let rows = Project::query()
            .filter(Project::team_id.eq(1))
            .apply(query)
            .get()
            .await?;
        let owner: &Option<Option<OwnerResource>> = &rows[0].owner;
        assert_eq!(owner.as_ref().unwrap().as_ref().unwrap().name, "Sam");
        assert!(matches!(rows[1].owner, Some(None)));
        assert!(rows[1].invoices.is_none());

        let mut parts = axum::http::Request::get("/invoices?include=project")
            .body(())?
            .into_parts()
            .0;
        let query = ApiQuery::<InvoiceResource>::from_request_parts(&mut parts, &()).await?;
        let invoices = Invoice::query().filter(Invoice::id.eq(7)).apply(query).get().await?;
        assert_eq!(json!(invoices), json!([{"id": 7, "project": {"id": 3}}]));

        Ok(())
    })
    .await
}

#[tokio::test]
async fn invalid_requests_and_denied_includes_run_no_queries() -> laravel::Result<()> {
    let app = app(ConnectionConfig::new("sqlite::memory:"));
    app.scope(async || {
        let ((), sql) = statements(async || {
            app.get("/preview?include=owner,bills").await.assert_forbidden();
            for query in [
                "filter[team_id]=2",
                "filter[status]=unknown",
                "filter[id]=1.5",
                "filter[id][gt]=1",
                "filter[id]=1&filter%5Bid%5D=2",
                "filter[displayName]=%ff",
                "filter[displayName]=%ZZ",
                "sort=display_name",
                "sort=status",
                "sort=displayName,-displayName",
                "sort=displayName&sort=displayName",
                "include=invoices",
                "include=owner,",
                "include=bills.project",
                "include=bills,bills",
                "include=",
                "page=0",
                "page=no",
                "page=1&page=2",
                "fields=id",
            ] {
                app.get(format!("/projects?{query}")).await.assert_bad_request();
            }
            Ok(())
        })
        .await?;
        assert!(sql.is_empty(), "{sql:#?}");

        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_reference_uses_the_public_names_for_queries_and_paginated_results() -> laravel::Result<()> {
    let app = app(ConnectionConfig::new("sqlite::memory:"));
    let spec = app.scope(async || document()).await?;
    let list = &spec["paths"]["/projects"]["get"];
    let params = list["parameters"].as_array().unwrap();
    let parameter = |name: &str| params.iter().find(|p| p["name"] == name).unwrap();
    assert_eq!(parameter("filter[displayName]")["schema"]["type"], "string");
    assert_eq!(
        parameter("sort")["schema"]["enum"],
        json!(["displayName", "-displayName"])
    );
    assert_eq!(
        parameter("include")["schema"]["items"]["enum"],
        json!(["owner", "bills"])
    );
    assert_eq!(parameter("include")["explode"], false);
    assert_eq!(parameter("include")["schema"]["minItems"], 1);
    assert_eq!(parameter("include")["schema"]["uniqueItems"], true);
    assert_eq!(parameter("page")["schema"]["default"], 1);

    let page = &list["responses"]["200"]["content"]["application/json"]["schema"];
    let resolve = |schema: &serde_json::Value| {
        spec.pointer(schema["$ref"].as_str().unwrap().trim_start_matches('#'))
            .unwrap()
    };
    let schema = resolve(&page["properties"]["data"]["items"]);
    assert_eq!(schema["required"], json!(["id", "ownerId", "displayName", "status"]));
    assert_eq!(schema["properties"]["owner"]["anyOf"][1], json!({"type": "null"}));
    assert_eq!(schema["properties"]["bills"]["type"], "array");
    assert_eq!(schema["properties"]["bills"]["maxItems"], 2);
    let invoice = resolve(&schema["properties"]["bills"]["items"]);
    assert!(invoice["properties"].get("project").is_none());

    let show = &spec["paths"]["/projects/{project}"]["get"];
    assert_eq!(show["parameters"][0]["schema"]["type"], "integer");
    assert!(show["responses"].get("404").is_some());
    let project = resolve(&show["responses"]["200"]["content"]["application/json"]["schema"]);
    assert!(project["properties"].get("bills").is_none());

    #[model]
    pub struct Category {
        pub id: i64,
        pub parent_id: Option<i64>,
        #[has_many(foreign_key = "parent_id")]
        pub children: HasMany<Category>,
    }

    #[laravel::resource(model = Category)]
    struct CategoryResource {
        id: i64,
        #[include]
        children: Vec<CategoryResource>,
    }

    #[laravel::endpoint]
    async fn categories(_query: ApiQuery<CategoryResource>) -> Json<Vec<CategoryResource>> {
        Json(Vec::new())
    }

    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/categories", categories);
            });
        })
        .create();
    let spec = app.scope(async || document()).await?;
    let item_ref = spec["paths"]["/categories"]["get"]["responses"]["200"]["content"]["application/json"]["schema"]
        ["items"]["$ref"]
        .as_str()
        .unwrap();
    assert_eq!(item_ref, "#/components/schemas/CategoryResourceWithIncludes");
    assert_eq!(
        spec["components"]["schemas"]["CategoryResourceWithIncludes"]["properties"]["children"]["items"]["$ref"],
        "#/components/schemas/CategoryResource"
    );
    assert!(
        spec["components"]["schemas"]["CategoryResource"]["properties"]
            .get("children")
            .is_none()
    );

    Ok(())
}

#[test]
fn plain_resources_publish_the_json_the_handler_builds() -> laravel::Result<()> {
    #[laravel::resource]
    struct Summary {
        #[serde(rename = "openProjects")]
        open_projects: u32,
    }

    let response = Summary { open_projects: 4 };
    assert_eq!(json!(response), json!({"openProjects": 4}));
    let mut schemas = Schemas::default();
    let output = schemas.output::<Summary>()?;
    assert_eq!(schemas.resolve(&output)?["required"], json!(["openProjects"]));

    Ok(())
}

#[tokio::test]
async fn simple_and_cursor_paginators_work_with_api_query() -> laravel::Result<()> {
    let app = app(ConnectionConfig::new("sqlite::memory:"));
    app.scope(async || {
        seed().await?;
        let spec = document()?;

        let simple = &spec["paths"]["/projects/simple"]["get"];
        let simple_params = simple["parameters"].as_array().unwrap();
        assert!(simple_params.iter().any(|p| p["name"] == "page"));
        assert!(!simple_params.iter().any(|p| p["name"] == "cursor"));

        let cursor = &spec["paths"]["/projects/cursor"]["get"];
        let cursor_params = cursor["parameters"].as_array().unwrap();
        let cursor_param = cursor_params.iter().find(|p| p["name"] == "cursor").unwrap();
        assert_eq!(cursor_param["schema"]["type"], "string");
        assert!(!cursor_params.iter().any(|p| p["name"] == "page"));
        let cursor_props = &cursor["responses"]["200"]["content"]["application/json"]["schema"]["properties"];
        assert!(cursor_props.get("next_cursor").is_some());
        assert!(cursor_props.get("prev_cursor").is_some());

        let page1 = app
            .get("/projects/simple?filter[status]=active&sort=-displayName")
            .await
            .assert_ok()
            .json();
        assert_eq!(page1["data"].as_array().unwrap().len(), 2);
        let page2 = app
            .get(page1["next_page_url"].as_str().unwrap())
            .await
            .assert_ok()
            .json();
        assert_eq!(page2["data"][0]["id"], 3);
        assert!(page2["next_page_url"].is_null());

        let page1 = app
            .get("/projects/cursor?filter[status]=active&sort=-displayName&include=owner")
            .await
            .assert_ok()
            .json();
        assert_eq!(page1["data"].as_array().unwrap().len(), 2);
        assert_eq!(page1["data"][0]["owner"]["name"], "Sam");
        assert!(page1["next_cursor"].is_string());

        let page2 = app
            .get(page1["next_page_url"].as_str().unwrap())
            .await
            .assert_ok()
            .json();
        assert_eq!(page2["data"].as_array().unwrap().len(), 1);
        assert_eq!(page2["data"][0]["id"], 3);
        assert_eq!(page2["data"][0]["owner"]["name"], "Sam");
        assert!(page2["next_cursor"].is_null());

        app.get("/projects/cursor?cursor=").await.assert_bad_request();
        app.get("/projects/cursor?cursor=a&cursor=b").await.assert_bad_request();
        Ok(())
    })
    .await
}

#[tokio::test]
async fn single_record_includes_and_first_load_requested_relations() -> laravel::Result<()> {
    let app = app(ConnectionConfig::new("sqlite::memory:"));
    app.scope(async || {
        seed().await?;
        let spec = document()?;
        let details = &spec["paths"]["/projects/{project}/details"]["get"];
        let params: Vec<_> = details["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(params, vec!["project", "include"]);
        assert_eq!(
            details["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ProjectResourceWithIncludes"
        );

        let (plain, sql) = statements(async || Ok(app.get("/projects/1/details").await.assert_ok().json())).await?;
        assert_eq!(sql.len(), 1, "only route binding, no relation queries: {sql:#?}");
        assert_eq!(
            plain,
            json!({"id": 1, "ownerId": 7, "displayName": "Zephyr", "status": "active"})
        );

        let (loaded, sql) = statements(async || {
            Ok(app
                .get("/projects/1/details?include=owner,bills")
                .await
                .assert_ok()
                .json())
        })
        .await?;
        assert_eq!(sql.len(), 3, "route binding, owner, and bills: {sql:#?}");
        assert_eq!(
            loaded,
            json!({
                "id": 1,
                "ownerId": 7,
                "displayName": "Zephyr",
                "status": "active",
                "owner": {"name": "Sam"},
                "bills": [{"id": 1}, {"id": 5}],
            })
        );

        let ((), sql) = statements(async || {
            for query in ["sort=displayName", "filter[status]=active", "page=1", "include=unknown"] {
                app.get(format!("/projects/1/details?{query}"))
                    .await
                    .assert_bad_request();
            }
            Ok(())
        })
        .await?;
        assert!(
            sql.iter().all(|q| !q.contains("owners") && !q.contains("invoices")),
            "invalid queries must run no relation queries: {sql:#?}"
        );

        db::query!("INSERT INTO invoices VALUES (11, 1, 1, true, false)")
            .statement()
            .await?;
        app.get("/projects/1/details?include=bills")
            .header("accept", "application/json")
            .await
            .assert_bad_request()
            .assert_json_path("message", "The `bills` relationship exceeds its per-record limit of 2.");

        let mut parts = axum::http::Request::get("/projects?include=owner")
            .body(())?
            .into_parts()
            .0;
        let query = ApiQuery::<ProjectResource>::from_request_parts(&mut parts, &()).await?;
        let found = Project::query()
            .filter(Project::id.eq(3))
            .apply(query)
            .first_or_fail()
            .await?;
        assert_eq!(found.display_name, "Atlas");
        assert_eq!(found.owner.unwrap().unwrap().name, "Sam");

        let mut parts = axum::http::Request::get("/projects").body(())?.into_parts().0;
        let query = ApiQuery::<ProjectResource>::from_request_parts(&mut parts, &()).await?;
        let missing = Project::query()
            .filter(Project::id.eq(999))
            .apply(query)
            .first()
            .await?;
        assert!(missing.is_none());

        Ok(())
    })
    .await
}

#[tokio::test]
async fn computed_fields_and_unknown_route_binding_columns_behave_as_declared() -> laravel::Result<()> {
    #[laravel::resource(model = Project)]
    #[serde(rename_all = "camelCase")]
    struct DetailedProject {
        id: u64,
        display_name: String,
        #[from(|project| format!("{}:{}", project.id, project.display_name))]
        label: String,
        #[from(Self::is_active)]
        active: bool,
    }

    impl DetailedProject {
        fn is_active(project: &Project) -> bool {
            matches!(project.status, Status::Active)
        }
    }

    let app = app(ConnectionConfig::new("sqlite::memory:"));
    app.scope(async || {
        seed().await?;
        let project = Project::find_or_fail(3).await?;
        let resource = DetailedProject::from(project);
        assert_eq!(
            json!(resource),
            json!({"id": 3, "displayName": "Atlas", "label": "3:Atlas", "active": true})
        );

        let mut schemas = Schemas::default();
        let output = schemas.output::<DetailedProject>()?;
        let resolved = schemas.resolve(&output)?;
        assert_eq!(resolved["required"], json!(["id", "displayName", "label", "active"]));
        assert_eq!(resolved["properties"]["label"]["type"], "string");
        assert_eq!(resolved["properties"]["active"]["type"], "boolean");
        Ok::<_, laravel::Error>(())
    })
    .await?;

    #[laravel::endpoint]
    async fn bad_binding(_project: Project) -> laravel::http::NoContent {
        laravel::http::NoContent
    }

    let bad = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/projects/{project:nonexistent}", bad_binding);
            });
        })
        .create();
    let error = bad.scope(async || document()).await.unwrap_err();
    assert!(error.to_string().contains("no `nonexistent` field"), "{error}");

    Ok(())
}
