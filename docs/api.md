# Building APIs

- [Introduction](#introduction)
- [Your first endpoint](#your-first-endpoint)
- [Writing resources](#writing-resources)
    - [Returning a model](#returning-a-model)
    - [Creating a record](#creating-a-record)
- [Authenticating requests](#authenticating-requests)
- [Listing resources](#listing-resources)
    - [Filtering and sorting](#filtering-and-sorting)
    - [Including relationships](#including-relationships)
    - [Authorizing an include](#authorizing-an-include)
- [Documenting your API](#documenting-your-api)
    - [Describing an endpoint](#describing-an-endpoint)
    - [Describing your data](#describing-your-data)
    - [Exporting an OpenAPI document](#exporting-an-openapi-document)
    - [Publishing with Mintlify](#publishing-with-mintlify)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

When you build an API, you get to decide which parts of your application you share with other developers. For example, a client who lists their projects might need each project's name and its outstanding invoices. They probably don't need the notes your team keeps about the account.

Laravel's resources let you choose the fields to return and the relationships a client may request. Once you're ready to share an endpoint, Laravel can also describe it in an [OpenAPI](https://www.openapis.org/) document. Documentation sites and client generators use this file to show developers how to call your API and what to expect in return.

<a name="your-first-endpoint"></a>
## Your first endpoint

Let's start with an endpoint that tells a client which currencies your application accepts. In `src/http/handlers/billing.rs`, write a [handler](handlers.md) that returns the currency codes as JSON:

```rust
use laravel::prelude::*;

/// List supported currencies
///
/// Use one of these currency codes when you create an invoice.
#[laravel::endpoint]
pub async fn currencies() -> Json<Vec<String>> {
    Json(vec!["USD".into(), "EUR".into()])
}
```

Declare `pub mod billing;` in `src/http/handlers/mod.rs`. Then, register the route in `src/routes/api.rs`. Laravel adds the `/api` prefix to routes in this file, so a client may now make a `GET` request to `/api/currencies`:

```rust
use laravel::prelude::*;

use crate::http::handlers::billing;

pub fn routes(route: &mut Router) {
    route.get("/currencies", billing::currencies);
}
```

To try your endpoint, start your application as usual. Then, in another terminal, run the `api:docs` command to open the reference in [Scalar](https://scalar.com/):

```shell
cargo run -- api:docs
```

The `api:docs` command runs a separate local server (requiring `APP_ENV=local`) rather than adding a documentation route to your application, so restart the command whenever you change an endpoint to see the updated reference.

Laravel uses the first paragraph of the handler's doc comment as the page title and the remaining paragraphs as the description, while the route supplies the HTTP method and URL and the return type (`Json<Vec<String>>`) tells clients to expect an array of strings.

The `#[laravel::endpoint]` attribute only adds a handler's routes to the documentation. You may leave it off routes you don't want to publish. To prevent a client from calling a route, use [authentication](#authenticating-requests) and [authorization](authorization.md).

<a name="writing-resources"></a>
## Writing resources

Often, the JSON you want to return doesn't come straight from a database table. For example, you may want to tell a client how many invoices they have left to pay and how much they owe. Define a resource with the fields you'd like to return:

```rust
#[laravel::resource]
pub struct Balance {
    pub unpaid_invoices: u32,
    /// The outstanding balance in cents.
    pub amount: i64,
}
```

You can now return `Json(Balance { unpaid_invoices: 2, amount: 12500 })` from a handler. Laravel serializes the resource as a JSON object and includes each field's doc comment in the API reference.

<a name="returning-a-model"></a>
### Returning a model

If the fields you want already exist on a [model](models.md), you don't have to copy each one yourself. Suppose your application has a `Project` model with an ID, a name, a team ID, and some internal notes. Tell Laravel which model the resource represents and list only the fields your clients need:

```rust
use laravel::prelude::*;

use crate::models::{Project, User};
use crate::policies::ProjectPolicy;

#[laravel::resource(model = Project)]
pub struct ProjectResource {
    pub id: i64,
    pub name: String,
}

/// Get a project
#[laravel::endpoint(response(403, "You can't view this project."))]
pub async fn show(
    Authenticated(user): Authenticated<User>,
    project: Project,
) -> laravel::Result<Json<ProjectResource>> {
    user.authorize(ProjectPolicy::view, &project).await?;

    Ok(Json(ProjectResource::from(project)))
}
```

For a route like `/projects/{project}`, [route model binding](models.md#route-model-binding) finds the project or returns a `404` response. If the route binds a different column, such as `/projects/{project:slug}`, Laravel uses that column's type in the OpenAPI document as well. Once the policy allows the user to view the project, `ProjectResource::from` copies its `id` and `name`. Adding a column to the model later won't add it to the response.

Sometimes a client needs a value your model doesn't store directly, such as a formatted label or a derived flag. Keep `model = Project` and add `#[from(...)]` with a closure or function that borrows the model:

```rust
#[laravel::resource(model = Project)]
pub struct ProjectResource {
    pub id: i64,
    pub name: String,
    #[from(|project| format!("prj_{}", project.id))]
    pub public_id: String,
}
```

Laravel computes each `#[from(...)]` field before copying the remaining columns, so you can read fields from the model even when the resource also returns them directly. Computed fields aren't database columns, so you can't combine `#[from(...)]` with `#[filterable]`, `#[sortable]`, or `#[include]`.

<a name="creating-a-record"></a>
### Creating a record

Clients don't always send the same fields they receive. When creating a project, the client supplies a name, the application chooses the team, and the database assigns the ID. Describe the client's part with a [validated input](validation.md) and return the new project with a `201 Created` status:

```rust
use laravel::http::Created;
use laravel::model::create;
use serde_json::json;

#[laravel::input(fills = Project)]
#[validate(authenticated)]
pub struct NewProject {
    /// The project name shown on the dashboard.
    #[validate(required, max_length(80))]
    pub name: String,
}

/// Create a project
///
/// The project belongs to your current team.
#[laravel::endpoint(example = json!({ "name": "Atlas" }))]
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<NewProject>,
) -> laravel::Result<Created<ProjectResource>> {
    let project = create!(Project { team_id: user.team_id, ..input }).await?;

    Ok(Created(ProjectResource::from(project)))
}
```

If the client sends malformed JSON, Laravel returns a `400` response. If the JSON is valid but the name is missing, empty, or longer than 80 characters, Laravel returns a `422` response with the validation errors. The same rules tell clients that `name` is required and how long it may be. If you raise the limit, change the rule and export the document again.

<a name="authenticating-requests"></a>
## Authenticating requests

To accept API tokens, define a [request guard](authentication.md#request-guards) and annotate its `RequestGuard` implementation with `#[laravel::security(bearer)]` so the API explorer sends the token in the `Authorization` header:

```rust
use laravel::auth::RequestGuard;

#[laravel::security(bearer)]
impl RequestGuard for ApiTokens {
    // ...
}
```

If your guard reads an API key from a custom header instead, use `#[laravel::security(api_key, header = "X-API-Key")]`.

The attribute only describes how clients send a credential; to require it on your routes, attach the guard with `Authenticate::via`. Here, all three project handlers in `src/http/handlers/projects.rs` receive the user that `ApiTokens` finds:

```rust
use laravel::auth::Authenticate;
use laravel::prelude::*;

use crate::http::guards::ApiTokens;
use crate::http::handlers::projects;

pub fn routes(route: &mut Router) {
    route.middleware(Authenticate::via::<ApiTokens>()).group(|route| {
        route.get("/projects", projects::index);
        route.get("/projects/{project}", projects::show);
        route.post("/projects", projects::store);
    });
}
```

When a client omits the bearer token or sends an invalid one, `Authenticate` returns a `401` response. If you accept [more than one guard](authentication.md#fallback-guards), annotate each one and Laravel will list them as alternatives in the reference. When you use `.optional()`, remember that a handler asking for `Authenticated<User>` still requires a user.

<a name="listing-resources"></a>
## Listing resources

For a few custom parameters, such as the dates on a report, use a [query string input](requests.md#query-string-input). Laravel documents each field of `Query<T>` as a separate parameter. If a client sends an invalid value for a field with a default, Laravel uses the default. If a required field is missing or invalid, Laravel returns a `400` response.

When clients want to search and sort a list of models, you may let them choose from the fields on your resource instead.

<a name="filtering-and-sorting"></a>
### Filtering and sorting

Suppose your dashboard shows all of a team's projects, but your mobile app only needs the active ones. Rather than write a second endpoint, let clients ask for projects by status and choose the order they appear in. Once you've added a `status` column to `Project`, mark the fields clients may filter and sort on `ProjectResource`:

```rust
#[laravel::resource(model = Project)]
pub struct ProjectResource {
    pub id: i64,
    #[sortable]
    pub name: String,
    #[filterable]
    pub status: String,
}
```

Next, take an `ApiQuery<ProjectResource>` argument in the `index` handler. Start with the projects the user may see, then apply the client's choices to that query:

```rust
use laravel::pagination::Paginator;

/// List projects
#[laravel::endpoint]
pub async fn index(
    Authenticated(user): Authenticated<User>,
    query: ApiQuery<ProjectResource>,
) -> laravel::Result<Json<Paginator<ProjectResource>>> {
    let projects = Project::query()
        .filter(Project::team_id.eq(user.team_id))
        .apply(query)
        .paginate(25)
        .await?;

    Ok(Json(projects))
}
```

Now a client can request the second page of active projects, in reverse alphabetical order:

```http
GET /api/projects?filter[status]=active&sort=-name&page=2
```

Each filter looks for an exact match, and clients may sort by one field at a time (omitting the leading `-` for ascending order). The model's primary key breaks ties, and sending an unknown filter or sort field returns a `400` response.

The [paginator](pagination.md#converting-results-to-json) includes the matching resources under `data`, alongside the total number of matches and links to the other pages. You may also call `simple_paginate` to return a `SimplePaginator<ProjectResource>` without a total count, or `cursor_paginate` to return a `CursorPaginator<ProjectResource>` that uses a `cursor` query parameter instead of `page`. For a short list that doesn't need pagination, call `get()` instead and return `Json<Vec<ProjectResource>>`. When you only need the first matching resource, call `first()` or `first_or_fail()`.

<a name="including-relationships"></a>
### Including relationships

Most clients won't need a list of invoices every time they request a project. To let a client ask for them when it does, define an `InvoiceResource` and add an `#[include]` field named after the project's `invoices` [relationship](model-relationships.md):

```rust
use crate::models::Invoice;

#[laravel::resource(model = Invoice)]
pub struct InvoiceResource {
    pub id: i64,
    pub amount: i64,
}

#[laravel::resource(model = Project)]
pub struct ProjectResource {
    pub id: i64,
    #[sortable]
    pub name: String,
    #[filterable]
    pub status: String,
    #[include]
    pub invoices: Vec<InvoiceResource>,
}
```

When a client requests `/api/projects?include=invoices`, Laravel eager loads the invoices for the page of projects together. Here's one project from the response:

```json
{
    "id": 42,
    "name": "Atlas",
    "status": "active",
    "invoices": [{ "id": 7, "amount": 12500 }]
}
```

A project with no invoices has an empty `invoices` array. If the client doesn't request invoices, Laravel omits the field altogether, even if you loaded the invoices for some other reason. For a single related record, use its resource type instead of a `Vec`. If the relationship is nullable, use `Option<OwnerResource>` so a requested but missing owner appears as `null`.

Clients may request several direct relationships by separating their names with commas, such as `?include=owner,invoices`, when both fields allow it.

By default, Laravel allows up to 100 invoices per project. You may set a smaller limit with `#[include(limit = 10)]`. If any project on the page exceeds the limit, Laravel returns a `400` response for the whole page rather than sending a partial list. For a long invoice history, give invoices their own paginated route.

When a `show` endpoint already receives a bound model, clients may still want to request related records with `?include=invoices`. Take an `ApiIncludes<ProjectResource>` argument instead of `ApiQuery<ProjectResource>`, then call `load` to fetch only the requested relationships onto that model:

```rust
/// Get a project
#[laravel::endpoint(response(403, "You can't view this project."))]
pub async fn show(
    Authenticated(user): Authenticated<User>,
    project: Project,
    query: ApiIncludes<ProjectResource>,
) -> laravel::Result<Json<ProjectResource>> {
    user.authorize(ProjectPolicy::view, &project).await?;

    let project = query.load(project).await?;

    Ok(Json(project))
}
```

Because `ApiIncludes` accepts only `include`, Laravel documents only the `include` parameter on `/projects/{project}` and rejects `filter` or `sort` parameters with a `400` response. When the client leaves `include` out, `load` runs no extra queries.

<a name="authorizing-an-include"></a>
### Authorizing an include

Suppose everyone on the team may list projects, but only the people who manage billing may view invoices. Even then, they should only see invoices you've issued. Check the user's permission when the client asks for invoices, then use `constrain` to leave drafts out of the response:

```rust
use laravel::pagination::Paginator;

use crate::policies::BillingPolicy;

/// List projects
#[laravel::endpoint(response(403, "You can't view invoices for this team."))]
pub async fn index(
    Authenticated(user): Authenticated<User>,
    query: ApiQuery<ProjectResource>,
) -> laravel::Result<Json<Paginator<ProjectResource>>> {
    if query.includes(ProjectResource::invoices) {
        user.authorize(BillingPolicy::view, ()).await?;
    }

    let query = query.constrain(
        ProjectResource::invoices,
        Invoice::issued_at.is_not_null(),
    );

    let projects = Project::query()
        .filter(Project::team_id.eq(user.team_id))
        .apply(query)
        .paginate(25)
        .await?;

    Ok(Json(projects))
}
```

While `filter` limits which projects appear in the response, `constrain` applies only to the invoices Laravel loads for those projects, so a project with only draft invoices still appears with an empty `invoices` array when requested.

The `#[include]` attribute doesn't check permissions. If another endpoint accepts `ApiQuery` or `ApiIncludes` for the same resource, call `includes` and `constrain` there too, or use a resource without the `invoices` field.

<a name="documenting-your-api"></a>
## Documenting your API

<a name="describing-an-endpoint"></a>
### Describing an endpoint

Laravel groups endpoints by their handler module. For example, `projects::store` appears under **Projects** with the operation ID `createProject`. Many client generators use this ID as a method name. If you plan to move the handler or publish an SDK, you may give the operation a permanent ID and group with `id` and `tag`.

The return type describes the successful response. For example, `Json<T>` returns `200`, `Created<T>` returns `201`, and `NoContent` returns `204` without a body. Laravel also documents errors that may occur before it calls your handler, such as the `404` for a missing model.

To document a decision your handler makes, add a `response` to the attribute. For example, if `store` rejects a duplicate name and returns a `ProjectConflict` resource, describe the conflict alongside the example request:

```rust
#[laravel::endpoint(
    id = "createProject",
    tag = "Projects",
    example = json!({ "name": "Atlas" }),
    response(
        409,
        ProjectConflict,
        "The team already has a project by that name.",
    ),
)]
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<NewProject>,
) -> laravel::Result<Created<ProjectResource>> {
    // ...
}
```

You may omit the response type to supply a description alone. If you build a response by hand or return `Json<Value>`, specify the successful response too, as in `response(200, ProjectResource, "The requested project.")`. An explicit success response replaces the response Laravel would infer from your handler's return type, and these descriptions never change what your handler actually returns.

When you add an `example`, Laravel checks it against the handler's request body type during export. If you rename a field or change its type without updating the example, `api:export` fails rather than publishing a stale example.

<a name="describing-your-data"></a>
### Describing your data

Laravel describes the fields on `#[laravel::input]`, `#[laravel::query]`, and `#[laravel::resource]` structs for you. If you already have a type that serializes to JSON, derive `ApiSchema` to include it in an endpoint. For example, a client should be able to see the status values it may send, spelled as they appear in JSON:

```rust
use laravel::ApiSchema;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, ApiSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    OnHold,
    Archived,
}
```

An input and a response may have different shapes even when they share a Rust type. For example, a field with a default may be omitted from the request but always appear in a response, so Laravel describes each direction separately. Rules that depend on the current user or a database lookup still run when a request arrives; explain those requirements in the field's doc comment.

<a name="exporting-an-openapi-document"></a>
### Exporting an OpenAPI document

Laravel uses your application's name and URL for the reference by default. To give the API a different name or point the explorer at a sandbox where developers can try requests, set these values in `.env`:

```ini
API_TITLE="Projects API"
API_VERSION=1.0.0
API_SERVER=https://sandbox.example.com
```

Omit the `/api` prefix from `API_SERVER` because your routes already include it. To generate an OpenAPI 3.1 document, run the following command from your application directory:

```shell
cargo run -- api:export --output docs/openapi.json
```

Laravel writes a single file with the schemas it references. You can give the file to a client generator or commit it alongside your documentation. If two handlers use the same operation ID, the export fails so you can give each one a distinct name.

<a name="publishing-with-mintlify"></a>
### Publishing with Mintlify

A developer making their first request needs to know where to get a token. You can write those instructions yourself and let [Mintlify](https://www.mintlify.com/docs/api-playground/organize-endpoints) generate the reference for each endpoint. In your Mintlify project, put `openapi.json` beside `docs.json` and write the guide in `api/authentication.mdx`. Then, add both to the navigation in `docs.json`:

```json
{
    "navigation": {
        "groups": [
            { "group": "Getting started", "pages": ["api/authentication"] },
            { "group": "API reference", "openapi": "openapi.json" }
        ]
    }
}
```

As you add endpoints, export `openapi.json` again. Your guide and navigation stay as you wrote them.

<a name="testing"></a>
## Testing

When you publish an API, the fields you leave out matter as much as the ones you return. Use `assert_exact_json` to catch a change that exposes an extra field. You can also inspect the document Laravel builds for your test application without writing it to disk:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn clients_can_discover_the_supported_currencies(app: Application) {
    app.get("/api/currencies")
        .await
        .assert_ok()
        .assert_exact_json(json!(["USD", "EUR"]));

    let spec = laravel::api::document().unwrap();
    let endpoint = &spec["paths"]["/api/currencies"]["get"];

    assert_eq!(endpoint["summary"], "List supported currencies");
}
```
