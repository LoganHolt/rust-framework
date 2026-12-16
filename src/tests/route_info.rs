use std::any::{type_name, type_name_of_val};

use crate::Application;
use crate::auth::{Authenticatable, Authenticate, AuthenticateVia, RememberToken, RequestGuard};
use crate::config::Env;
use crate::hash::PasswordHash;
use crate::http::{Method, Request};
use crate::routing::{HandlerId, RouteInfoInternals, SecurityRequirement, SecurityScheme, resource};
use crate::testing::MakesConsoleRequests;

mod projects {
    pub async fn show() {}
    pub async fn update() {}
}

#[test]
fn registered_handlers_keep_their_methods_and_path_bindings() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api_prefix("/api/v1").api(|route| {
                route.prefix("/teams/{team:slug}").group(|route| {
                    resource!(projects);
                });
                route.on(&[Method::HEAD], "/café/{{x}}/p-{project:uuid}/{page?}", projects::show);
                route.any("/files/{*path}", projects::show);
                route.fallback(projects::show);
            });
        })
        .create();

    let mut routes = app
        .routes()
        .iter()
        .filter(|route| route.handler_id() == Some(HandlerId::of(projects::show)));
    let show = routes.next().unwrap();
    assert_eq!(show.explicit_methods(), [Method::GET]);
    assert_eq!(show.methods, ["GET", "HEAD"]);
    assert!(show.security().is_empty());
    assert_eq!(show.path_template(), "/api/v1/teams/{team}/projects/{project}");
    assert_eq!(
        show.placeholders().map(|p| (p.name, p.field)).collect::<Vec<_>>(),
        [("team", Some("slug")), ("project", None)]
    );

    let head = routes.next().unwrap();
    assert_eq!(head.explicit_methods(), [Method::HEAD]);
    assert_eq!(head.path_template(), "/api/v1/caf%C3%A9/%7Bx%7D/p-{project}/{page}");
    assert_eq!(
        head.placeholders()
            .map(|p| (p.name, p.field, p.optional))
            .collect::<Vec<_>>(),
        [("project", Some("uuid"), false), ("page", None, true)]
    );

    let files = routes.next().unwrap();
    assert_eq!(files.methods, ["ANY"]);
    assert_eq!(
        files.explicit_methods(),
        [
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS
        ]
    );
    assert_eq!(files.path_template(), "/api/v1/files/{path}");
    assert!(files.placeholders().next().unwrap().wildcard);
    assert!(routes.next().is_none());

    let update = app.routes().handled_by(projects::update).next().unwrap();
    assert_eq!(update.handler_id(), Some(HandlerId::of(projects::update)));
    assert_eq!(update.explicit_methods(), [Method::PUT, Method::PATCH]);
}

#[derive(Clone, Authenticatable)]
struct User {
    id: u64,
    password: Option<PasswordHash>,
    remember_token: Option<RememberToken>,
}

struct Tokens;
struct Keys;
struct Undescribed;

#[crate::security(bearer, name = "apiToken")]
impl RequestGuard for Tokens {
    type User = User;

    async fn user(&self, _: &mut Request) -> crate::Result<Option<User>> {
        panic!("inspecting routes must not run guards")
    }
}

#[crate::security(api_key, header = "X-API-Key")]
impl RequestGuard for Keys {
    type User = User;

    async fn user(&self, _: &mut Request) -> crate::Result<Option<User>> {
        panic!("inspecting routes must not run guards")
    }
}

impl RequestGuard for Undescribed {
    type User = User;

    async fn user(&self, _: &mut Request) -> crate::Result<Option<User>> {
        panic!("inspecting routes must not run guards")
    }
}

#[tokio::test]
async fn authentication_follows_middleware_order_exclusions_and_alternatives() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_middleware(|middleware, _| {
            middleware.append(Authenticate::via::<Undescribed>());
            middleware.api(|group| {
                group.append(Authenticate::via::<Tokens>());
            });
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route
                    .middleware(Authenticate::via::<Keys>().or::<Tokens>().optional())
                    .group(|route| {
                        route.get("/projects", projects::show);
                        route
                            .get("/other", projects::show)
                            .without_middleware::<AuthenticateVia<Tokens>>()
                            .without_middleware::<AuthenticateVia<Keys>>();
                    });
            });
            routing.web(|route| {
                route.get("/account", projects::show).middleware(Authenticate);
                route
                    .get("/profile", projects::show)
                    .middleware(Authenticate::via::<Keys>().or::<Undescribed>().or_session());
            });
        })
        .create();

    let required = |alternatives| SecurityRequirement {
        alternatives,
        optional: false,
    };
    let unknown = SecurityScheme::Unknown(type_name::<Undescribed>());
    let global = required(vec![unknown]);
    let bearer = SecurityScheme::Bearer { name: "apiToken" };
    let key = SecurityScheme::ApiKey {
        name: "apiKey",
        header: "X-API-Key",
    };

    let mut routes = app.routes().handled_by(projects::show);
    assert_eq!(
        routes.next().unwrap().security(),
        [
            global.clone(),
            required(vec![bearer]),
            SecurityRequirement {
                alternatives: vec![key, bearer],
                optional: true,
            },
        ]
    );
    assert_eq!(routes.next().unwrap().security(), std::slice::from_ref(&global));
    assert_eq!(
        routes.next().unwrap().security(),
        [global.clone(), required(vec![SecurityScheme::Session])]
    );
    assert_eq!(
        routes.next().unwrap().security(),
        [global, required(vec![key, unknown, SecurityScheme::Session])]
    );

    let result = app.command("route:list --json --path=/api/projects").await;
    result.assert_successful();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(result.output()).unwrap(),
        serde_json::json!([{
            "methods": ["GET", "HEAD"], "uri": "/api/projects", "domain": null,
            "handler": type_name_of_val(&projects::show),
            "middleware": [type_name::<AuthenticateVia<Tokens>>(), type_name::<AuthenticateVia<Keys>>()],
        }])
    );
}
