use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use tokio::sync::OnceCell;
use url::Url;

use crate::Result;
use crate::config::database::{
    PasswordRequest, Source, SurrealAuthLevel as Auth, SurrealOptions, SurrealProtocol as Protocol,
};
use crate::error::fail;

use super::super::options::{format_host_port, host_and_port};
use super::Client;

/// An embedded engine belongs to a pool. Clones (including a copy made for a password
/// provider) open independent sessions, never additional stores on the same directory.
#[derive(Clone, Debug)]
pub(crate) struct Options {
    pub(crate) settings: SurrealOptions,
    pub(crate) engine: Arc<OnceCell<Client>>,
    /// Whether `engine` is another pool's open connection. A pool that borrows a
    /// connection opens sessions on it and must never shut it down.
    pub(crate) borrowed_transport: bool,
}

/// An open server connection that its pool lends to a record user's sessions,
/// so signing a user in doesn't cost a new socket.
#[derive(Clone)]
pub(crate) struct SharedTransport(Arc<OnceCell<Client>>);

impl SharedTransport {
    /// Share the connection under `session`. The SDK gives each clone a session of its own.
    pub(super) fn of(session: &Client) -> Self {
        Self(Arc::new(OnceCell::new_with(Some(session.clone()))))
    }
}

impl Options {
    pub(crate) fn protocol(scheme: &str) -> Option<Protocol> {
        Some(match scheme {
            "surreal" | "surreal+ws" => Protocol::Ws,
            "surreal+wss" => Protocol::Wss,
            "surreal+http" => Protocol::Http,
            "surreal+https" => Protocol::Https,
            "surreal+mem" => Protocol::Memory,
            "surreal+kv" => Protocol::SurrealKv,
            _ => return None,
        })
    }

    pub(crate) fn embedded(source: &Source) -> bool {
        match source {
            Source::SurrealDb(o) => o.protocol.embedded(),
            Source::Url(url) => url
                .split_once(':')
                .and_then(|(scheme, _)| Self::protocol(scheme))
                .is_some_and(Protocol::embedded),
            _ => false,
        }
    }

    pub(crate) fn resolve(source: &Source, base: &Path, host: Option<&str>) -> Result<Self> {
        let mut settings = match source {
            Source::Url(raw) => parse(raw)?,
            Source::SurrealDb(options) => options.clone(),
            _ => unreachable!(),
        };
        if let Some(address) = host {
            if settings.protocol.embedded() {
                return Err(fail("embedded SurrealDB connections don't support host overrides"));
            }
            let (name, port) = host_and_port(address).map_err(|_| fail("invalid SurrealDB host override"))?;
            settings.host = name.to_owned();
            settings.port = port.or(settings.port);
        }
        validate(&mut settings, base)?;
        Ok(Self {
            settings,
            engine: Arc::new(OnceCell::new()),
            borrowed_transport: false,
        })
    }

    /// Open this pool's sessions on `transport` instead of connecting to the server.
    pub(crate) fn borrow_transport(&mut self, transport: &SharedTransport) {
        self.engine = Arc::clone(&transport.0);
        self.borrowed_transport = true;
    }

    pub(crate) fn login(&mut self) -> Option<(PasswordRequest, &mut Option<String>)> {
        let o = &mut self.settings;
        let port = o.resolved_port();
        let (user, secret) = match (o.auth_level, o.bearer_access.as_deref()) {
            (Auth::None, _) => return None,
            (Auth::Token, _) => ("token", &mut o.token),
            (_, Some(access)) => (access, &mut o.bearer_key),
            _ => (o.username.as_deref()?, &mut o.password),
        };
        Some((PasswordRequest::new(&o.host, port, user), secret))
    }

    pub(crate) fn check_provider(&self, provider: bool) -> Result<()> {
        let o = &self.settings;
        let supplied = o.password.is_some() || o.token.is_some() || o.bearer_key.is_some();
        match o.auth_level {
            Auth::None if provider => Err(fail("a SurrealDB password provider requires authentication")),
            Auth::None => Ok(()),
            _ if provider && supplied => Err(fail(
                "specify either a SurrealDB credential or a password provider, not both",
            )),
            _ if !provider && !supplied => Err(fail(
                "the SurrealDB connection requires a credential or a password provider",
            )),
            _ => Ok(()),
        }
    }

    pub(crate) fn address(&self) -> Option<String> {
        let o = &self.settings;
        (!o.protocol.embedded()).then(|| format_host_port(&o.host, o.resolved_port()))
    }

    pub(super) fn endpoint(&self) -> Result<String> {
        let o = &self.settings;
        let scheme = match o.protocol {
            Protocol::Ws => "ws",
            Protocol::Wss => "wss",
            Protocol::Http => "http",
            Protocol::Https => "https",
            Protocol::Memory => return Ok("mem://".to_owned()),
            Protocol::SurrealKv => {
                let path = o
                    .path
                    .as_deref()
                    .and_then(Path::to_str)
                    .ok_or_else(|| fail("SurrealKV requires a UTF-8 path"))?;
                // The SDK percent-decodes the path, even for an endpoint built from a local path.
                return Ok(format!("surrealkv://{}", path.replace('%', "%25")));
            }
        };
        Ok(format!("{scheme}://{}", self.address().expect("remote address")))
    }
}

fn component(value: &str) -> Result<String> {
    percent_encoding::percent_decode_str(value)
        .decode_utf8()
        .map(|s| s.into_owned())
        .map_err(|_| fail("SurrealDB URL components must be UTF-8"))
}

fn parse(raw: &str) -> Result<SurrealOptions> {
    let url = Url::parse(raw).map_err(|_| fail("invalid SurrealDB URL"))?;
    let protocol = Options::protocol(url.scheme()).ok_or_else(|| fail("invalid SurrealDB URL scheme"))?;
    // The URL parser normalizes dot segments and silently strips control
    // characters. A database connection must never select a different scope.
    let path = raw.split(['?', '#']).next().unwrap_or_default();
    let segments = if protocol.embedded() { 1 } else { 2 };
    if raw.chars().any(char::is_control) || path.split('/').skip(3).count() != segments {
        return Err(fail("invalid SurrealDB URL scope"));
    }
    if raw.split('%').skip(1).any(|part| {
        part.as_bytes()
            .get(..2)
            .is_none_or(|digits| !digits.iter().all(u8::is_ascii_hexdigit))
    }) {
        return Err(fail("invalid percent encoding in SurrealDB URL"));
    }
    if let Some(query) = url.query() {
        // `query_pairs` replaces invalid UTF-8, even in credentials.
        percent_encoding::percent_decode_str(query)
            .decode_utf8()
            .map_err(|_| fail("SurrealDB URL options must be UTF-8"))?;
    }
    if url.fragment().is_some() {
        return Err(fail("a SurrealDB URL must not contain a fragment"));
    }
    let authority = component(url.host_str().unwrap_or("").trim_matches(['[', ']']))?;
    let path = url.path().strip_prefix('/').unwrap_or_default();
    let mut options = if protocol.embedded() {
        SurrealOptions::memory()
            .protocol(protocol)
            .namespace(authority)
            .database(component(path)?)
    } else {
        let (namespace, database) = path
            .split_once('/')
            .ok_or_else(|| fail("a remote SurrealDB URL needs /namespace/database"))?;
        SurrealOptions::new()
            .protocol(protocol)
            .host(authority)
            .namespace(component(namespace)?)
            .database(component(database)?)
    };
    options.port = url.port();
    if !url.username().is_empty() {
        options.username = Some(component(url.username())?);
    }
    options.password = url.password().map(component).transpose()?;
    let mut seen = BTreeSet::new();
    for (key, value) in url.query_pairs() {
        if !seen.insert(key.clone()) {
            return Err(fail("duplicate SurrealDB URL option"));
        }
        match key.as_ref() {
            "path" => options.path = Some(value.as_ref().into()),
            "auth_level" => {
                options.auth_level = match value.as_ref() {
                    "root" => Auth::Root,
                    "namespace" => Auth::Namespace,
                    "database" => Auth::Database,
                    "token" => Auth::Token,
                    "none" => Auth::None,
                    _ => return Err(fail("unknown SurrealDB authentication level")),
                }
            }
            "access" => options.bearer_access = Some(value.into_owned()),
            "key" => options.bearer_key = Some(value.into_owned()),
            "token" => options.token = Some(value.into_owned()),
            "sslmode" if value == "verify-full" && protocol.secure() => {}
            "sslmode" if value == "disable" && !protocol.secure() && !protocol.embedded() => {}
            "sslmode" => {
                return Err(fail(
                    "use surreal+wss or surreal+https with verify-full for SurrealDB TLS",
                ));
            }
            "sslrootcert" if value == "system" && protocol.secure() => {}
            "sslrootcert" => options.ssl_root_cert = Some(value.as_ref().into()),
            "sslcert" => options.ssl_client_cert = Some(value.as_ref().into()),
            "sslkey" => options.ssl_client_key = Some(value.as_ref().into()),
            _ => return Err(fail("unknown SurrealDB URL option")),
        }
    }
    Ok(options)
}

fn validate(o: &mut SurrealOptions, base: &Path) -> Result<()> {
    for name in [&o.namespace, &o.database] {
        if name.trim().is_empty() || name.contains('/') || name.chars().any(char::is_control) {
            return Err(fail("SurrealDB requires a namespace and a database name"));
        }
    }
    if o.protocol.embedded() {
        if !o.host.is_empty() || o.port.is_some() || o.auth_level != Auth::None {
            return Err(fail(
                "embedded SurrealDB doesn't take a host, port, or authentication settings",
            ));
        }
    } else if o.port == Some(0)
        || o.host.is_empty()
        || o.host.contains(['/', '?', '#', '@', '\\', '[', ']', '%'])
        || o.host.chars().any(|c| c.is_control() || c.is_whitespace())
        || (o.host.contains(':') && o.host.parse::<std::net::Ipv6Addr>().is_err())
    {
        return Err(fail("invalid SurrealDB server address"));
    }

    match o.protocol {
        Protocol::Memory if !cfg!(feature = "database-surrealdb-mem") => {
            return Err(fail("enable `database-surrealdb-mem` for in-memory SurrealDB"));
        }
        Protocol::SurrealKv if !cfg!(feature = "database-surrealdb-kv") => {
            return Err(fail("enable `database-surrealdb-kv` for SurrealKV"));
        }
        Protocol::SurrealKv => {
            let path = o
                .path
                .as_mut()
                .filter(|p| !p.as_os_str().is_empty())
                .ok_or_else(|| fail("SurrealKV requires a path"))?;
            if !path.is_absolute() {
                *path = base.join(&*path);
            }
            if path.to_string_lossy().contains(['?', '\0']) {
                return Err(fail("invalid SurrealKV path"));
            }
        }
        _ if o.path.is_some() => return Err(fail("only SurrealKV connections accept a path")),
        _ => {}
    }
    if o.ssl_client_cert.is_some() != o.ssl_client_key.is_some() {
        return Err(fail(
            "SurrealDB TLS client authentication requires a certificate and key",
        ));
    }
    if !o.protocol.secure() && (o.ssl_root_cert.is_some() || o.ssl_client_cert.is_some()) {
        return Err(fail("SurrealDB certificate options require WSS or HTTPS"));
    }
    if let Some(access) = &o.bearer_access {
        if access.trim().is_empty() || access.chars().any(char::is_control) {
            return Err(fail("SurrealDB requires a bearer access method name"));
        }
        if o.bearer_key.as_ref().is_some_and(|key| key.trim().is_empty()) {
            return Err(fail("SurrealDB requires a non-empty bearer key"));
        }
        if matches!(o.auth_level, Auth::Token | Auth::None)
            || o.username.is_some()
            || o.password.is_some()
            || o.token.is_some()
        {
            return Err(fail(
                "SurrealDB bearer access requires a scope and no other credentials",
            ));
        }
        return Ok(());
    }
    if o.bearer_key.is_some() {
        return Err(fail("a SurrealDB bearer key requires an access method"));
    }
    match o.auth_level {
        Auth::None if o.username.is_some() || o.password.is_some() || o.token.is_some() => {
            Err(fail("credentials require SurrealDB authentication"))
        }
        Auth::Token if o.username.is_some() || o.password.is_some() => Err(fail(
            "SurrealDB token authentication doesn't take a username or password",
        )),
        Auth::Token | Auth::None => Ok(()),
        _ if o.username.as_ref().is_none_or(String::is_empty) || o.token.is_some() => Err(fail(
            "SurrealDB system user authentication requires a username and no token",
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(url: &str, host: Option<&str>) -> Result<Options> {
        Options::resolve(&Source::Url(url.into()), Path::new("/app"), host)
    }

    #[test]
    fn credentials_and_scope_are_decoded_once_and_never_enter_the_address() -> Result<()> {
        let mut options = remote(
            "surreal+wss://dev%40example:pass%252Fword@[::1]/my%20space/db%252Fname?auth_level=namespace",
            None,
        )?;
        assert_eq!(options.endpoint()?, "wss://[::1]:443");
        assert_eq!(options.settings.namespace, "my space");
        assert_eq!(options.settings.database, "db%2Fname");
        assert_eq!(options.settings.auth_level, Auth::Namespace);
        let debug = format!("{options:?}");
        for value in ["pass", "word", "dev", "my space"] {
            assert!(!debug.contains(value), "{debug}");
        }
        let (request, secret) = options.login().unwrap();
        assert_eq!(request.username, "dev@example");
        assert_eq!(request.host, "::1");
        assert_eq!(request.port, 443);
        assert_eq!(secret.as_deref(), Some("pass%2Fword"));
        assert!(options.check_provider(true).is_err());
        Ok(())
    }

    #[test]
    fn host_overrides_use_the_resolved_port_and_reject_embedded_sources() -> Result<()> {
        let url = "surreal+https://localhost:7443/library/catalog?auth_level=token";
        let mut options = remote(url, Some("[::1]"))?;
        assert_eq!(options.endpoint()?, "https://[::1]:7443");
        assert_eq!(options.login().unwrap().0.username, "token");
        assert!(options.check_provider(false).is_err());
        options.check_provider(true)?;
        let server = remote(url, Some("reader:9443"))?;
        assert_eq!(server.endpoint()?, "https://reader:9443");
        assert!(remote("surreal+mem://local/db", Some("reader")).is_err());
        let error = remote(url, Some("reader:private-value")).unwrap_err();
        assert!(!format!("{error:?}").contains("private-value"));
        Ok(())
    }

    #[test]
    fn bearer_access_accepts_a_key_or_a_provider() -> Result<()> {
        let url = "surreal+wss://localhost/library/catalog?auth_level=database&access=books";
        let mut options = remote(url, Some("reader:8443"))?;
        assert!(options.check_provider(false).is_err());
        options.check_provider(true)?;
        let (request, key) = options.login().unwrap();
        assert_eq!(request.username, "books");
        assert_eq!(request.host, "reader");
        assert_eq!(request.port, 8443);
        assert!(key.is_none());

        let mut options = remote(&format!("{url}&key=secret%2Bvalue"), None)?;
        options.check_provider(false)?;
        assert!(options.check_provider(true).is_err());
        assert_eq!(options.login().unwrap().1.as_deref(), Some("secret+value"));
        assert!(!format!("{options:?}").contains("secret"));
        Ok(())
    }

    #[test]
    fn typed_options_use_the_same_validation_and_defaults_as_urls() -> Result<()> {
        let options = SurrealOptions::default()
            .namespace("library")
            .database("catalog")
            .username("dev");
        let configured = Options::resolve(&Source::SurrealDb(options.clone()), Path::new("/app"), None)?;
        let parsed = remote("surreal://dev@localhost/library/catalog", None)?;
        assert_eq!(configured.endpoint()?, "ws://localhost:8000");
        assert_eq!(configured.endpoint()?, parsed.endpoint()?);
        let wrong_tls = options.clone().ssl_root_cert("localhost.pem");
        assert!(Options::resolve(&Source::SurrealDb(wrong_tls), Path::new("/app"), None).is_err());
        let ambiguous = options.token("invalid");
        assert!(Options::resolve(&Source::SurrealDb(ambiguous), Path::new("/app"), None).is_err());
        Ok(())
    }

    #[cfg(feature = "database-surrealdb-kv")]
    #[test]
    fn kv_paths_are_relative_to_the_base_and_do_not_accept_engine_options() -> Result<()> {
        let options = remote("surreal+kv://local/catalog?path=storage%2Fdb%252Ftest", None)?;
        assert_eq!(
            options.settings.path.as_deref(),
            Some(Path::new("/app/storage/db%2Ftest"))
        );
        assert_eq!(options.endpoint()?, "surrealkv:///app/storage/db%252Ftest");
        assert!(options.check_provider(true).is_err());
        assert!(remote("surreal+kv://local/catalog?path=data%3Fsync%3Dnever", None).is_err());
        Ok(())
    }
}
