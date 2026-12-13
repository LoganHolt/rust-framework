//! Model Context Protocol servers, which let AI clients such as Claude, Cursor, and ChatGPT call
//! your application's tools, read its resources, and use its prompts.
//!
//! A server is a module. Its `#[mcp::server]` function configures it, and it owns every
//! `#[mcp::tool]`, `#[mcp::prompt]`, `#[mcp::resource]`, and `#[mcp::app]` function in that module
//! and the modules below it. A tool's parameters are its input, and doc comments are the
//! descriptions the model reads:
//!
//! ```no_run
//! use laravel::mcp::{self, Server};
//!
//! /// This server provides weather information and forecasts.
//! #[mcp::server]
//! pub fn server(server: &mut Server) {
//!     server.version("1.0.0");
//! }
//!
//! /// Fetches the current weather for a location.
//! #[mcp::tool(read_only)]
//! pub async fn current_weather(
//!     /// The location to get the weather for.
//!     #[validate(max_length(100))]
//!     location: String,
//! ) -> String {
//!     format!("It's sunny in {location}.")
//! }
//! ```
//!
//! Register servers in `src/routes/mcp.rs` with [`Servers`], from
//! [`with_services`](crate::foundation::ApplicationBuilder::with_services). The [MCP guide](https://github.com/laravel/rust-framework/blob/0.x/docs/mcp.md)
//! covers resources, prompts, apps, skills, authentication, and testing.
//!
//! This module needs the `mcp` feature.

#[doc(inline)]
pub use laravel_mcp::mcp::*;

use crate::container::{Container, Registrar};
use crate::foundation::ServiceProvider;

/// The servers of `src/routes/mcp.rs`: `web` serves one over HTTP, and `local` over stdio with
/// `mcp:start`.
///
/// ```no_run
/// use laravel::mcp::Servers;
/// # mod weather { #[laravel::mcp::server] pub fn server(server: &mut laravel::mcp::Server) {} }
///
/// pub fn routes(servers: &mut Servers) {
///     servers.web("/mcp/weather", weather::server);
///     servers.local("weather", weather::server);
/// }
///
/// laravel::Application::configure().with_services(|app| {
///     routes(&mut Servers::new(app));
/// });
/// ```
#[derive(Debug)]
pub struct Servers<'a> {
    app: &'a mut Registrar,
}

impl<'a> Servers<'a> {
    /// The servers that `app` registers, from `with_services` or a provider's `register`.
    pub fn new(app: &'a mut Registrar) -> Self {
        Self { app }
    }

    /// Serves `server` over Streamable HTTP at `path`, as a `POST`, `GET`, and `DELETE` route
    /// without a middleware group. Add authentication to the server it returns.
    pub fn web<F: Function<M>, M>(&mut self, path: &str, server: F) -> WebServer<'_> {
        self.app.builder::<Registry>().__web(path, &server);
        WebServer::__new(self.app.routing(), path, &server)
    }

    /// Serves `server` over stdio when `laravel mcp:start <name>` runs, for clients that start
    /// the application themselves.
    pub fn local<F: Function<M>, M>(&mut self, name: &str, server: F) -> &mut Self {
        self.app.builder::<Registry>().__local(name, &server);
        self
    }
}

pub(crate) struct McpServiceProvider;

impl ServiceProvider for McpServiceProvider {
    fn config(&self, config: &mut crate::config::Config, env: &crate::config::Env) {
        config.set(config::Mcp::from_env(env));
    }

    fn register(&self, app: &mut Registrar) {
        app.builder::<Registry>();
        __register_commands(app.commands());
    }

    async fn boot(&self, app: &Container) -> crate::Result<()> {
        let registry = app.resolve::<Registry>().await?;
        __check(&registry, app.config())
            .map_err(|problems| crate::error::fail(format!("the application's MCP servers are invalid:\n{problems}")))
    }
}
