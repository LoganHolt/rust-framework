//! Export the current application's OpenAPI document or explore it locally with Scalar.

use std::net::Ipv4Addr;
use std::path::PathBuf;

use axum::Router;
use axum::body::Bytes;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::{Next, from_fn};
use axum::response::Html;
use axum::routing::get;
use serde_json::json;
use tokio::net::TcpListener;

use crate::ErrorContext as _;
use crate::console::markup::clean;
use crate::console::{Commands, Console, ConsoleInternals as _, clap};

pub(crate) fn register(commands: &mut Commands) {
    commands.add::<Export>().add::<Docs>();
}

/// Export the application's OpenAPI document as JSON.
#[derive(clap::Parser)]
#[command(name = "api:export")]
struct Export {
    /// The file to write. Relative paths start at the application's base path.
    #[arg(long, value_name = "PATH")]
    output: PathBuf,
}

#[crate::console::command]
impl Export {
    async fn handle(self, console: &mut Console) -> crate::Result<()> {
        let mut json = serde_json::to_vec_pretty(&super::document()?)?;
        json.push(b'\n');

        let path = crate::config().app.base_path.join(&self.output);
        if let Some(directory) = path.parent().filter(|directory| !directory.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(directory)
                .await
                .with_context(|| format!("failed to create `{}`", directory.display()))?;
        }

        tokio::fs::write(&path, json)
            .await
            .with_context(|| format!("failed to write `{}`", path.display()))?;

        console.success(format!(
            "OpenAPI document written to `{}`.",
            clean(&self.output.to_string_lossy())
        ));
        Ok(())
    }
}

/// Explore the application's API locally with Scalar.
#[derive(clap::Parser)]
#[command(name = "api:docs")]
struct Docs {
    /// The loopback port to listen on. Use 0 for an available port.
    #[arg(long, value_name = "PORT", default_value_t = 0)]
    port: u16,
}

#[crate::console::command(long_running)]
impl Docs {
    async fn handle(self, console: &mut Console) -> crate::Result<u8> {
        if !crate::config().app.env.is_local() {
            console.error("the `api:docs` command requires `APP_ENV=local`");
            return Ok(1);
        }
        if console.is_captured() {
            console.error("the `api:docs` command requires the application's binary");
            return Ok(1);
        }

        let document = Bytes::from(serde_json::to_vec(&super::document()?)?);
        let shutdown = console.trap_shutdown()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, self.port))
            .await
            .with_context(|| format!("failed to listen on `127.0.0.1:{}`", self.port))?;
        let address = listener.local_addr()?;
        let router = explorer(address.to_string(), document)?;

        let url = format!("http://{address}");
        console.info(format!("Scalar running at `{url}`. Press Ctrl+C to stop."));
        if console.is_interactive() && open::that_detached(&url).is_err() {
            console.warn(format!("Couldn't open the browser. Visit `{url}` to explore the API."));
        }

        let stopping = shutdown.clone();
        let server = axum::serve(listener, router).with_graceful_shutdown(async move { stopping.wait().await });
        let grace = crate::config().server.shutdown_timeout;
        let deadline = async {
            shutdown.wait().await;
            tokio::time::sleep(*grace).await;
        };
        tokio::select! {
            result = server => result?,
            () = deadline => console.warn(format!("Stopped with work still in progress after {grace}.")),
        }

        Ok(0)
    }
}

fn explorer(host: String, document: Bytes) -> crate::Result<Router> {
    let script = scalar_api_reference::get_asset("scalar.js")
        .ok_or_else(|| crate::Error::msg("couldn't load Scalar's JavaScript bundle"))?;
    let page = scalar_api_reference::scalar_html(
        &json!({
            "url": "/openapi.json",
            "agent": { "disabled": true },
            "hideClientButton": true,
            "showDeveloperTools": "never",
            "telemetry": false,
            "withDefaultFonts": false,
        }),
        Some("/scalar.js"),
    );

    let script = ([(header::CONTENT_TYPE, "text/javascript")], Bytes::from(script));
    let document = ([(header::CONTENT_TYPE, "application/json")], document);

    Ok(Router::new()
        .route("/", get(Html(page)))
        .route("/scalar.js", get(script))
        .route("/openapi.json", get(document))
        .route("/favicon.ico", get(StatusCode::NO_CONTENT))
        .layer(from_fn(move |request: Request, next: Next| {
            // A domain that resolves to loopback mustn't gain same-origin access to the document...
            let local = request
                .headers()
                .get(header::HOST)
                .is_some_and(|value| value == host.as_str() || value == "127.0.0.1");
            async move {
                if !local {
                    return Err(StatusCode::FORBIDDEN);
                }
                Ok(next.run(request).await)
            }
        })))
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt as _;

    use super::*;

    #[tokio::test]
    async fn scalar_and_its_document_are_served_from_the_loopback_origin() {
        let host = "127.0.0.1:8080";
        let document = Bytes::from_static(br#"{"openapi":"3.1.2","info":{"title":"</script>"}}"#);
        let router = explorer(host.to_owned(), document.clone()).unwrap();
        let get = async |host: &str, path: &str| {
            let request = Request::get(path)
                .header(header::HOST, host)
                .body(Body::empty())
                .unwrap();
            router.clone().oneshot(request).await.unwrap()
        };

        let page = get(host, "/").await;
        let html = String::from_utf8(to_bytes(page.into_body(), 8192).await.unwrap().to_vec()).unwrap();
        assert!(html.contains(r#"src="/scalar.js""#));
        assert!(html.contains("/openapi.json"));
        assert!(!html.contains("https://"));

        let script = get(host, "/scalar.js").await;
        assert_eq!(script.status(), StatusCode::OK);
        assert_eq!(script.headers()[header::CONTENT_TYPE], "text/javascript");

        let response = get(host, "/openapi.json").await;
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        assert_eq!(to_bytes(response.into_body(), document.len()).await.unwrap(), document);
        assert_eq!(
            get("example.org:8080", "/openapi.json").await.status(),
            StatusCode::FORBIDDEN
        );
    }
}
