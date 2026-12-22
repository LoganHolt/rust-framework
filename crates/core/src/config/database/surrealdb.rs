//! Transport and authentication options shared by the database configuration and driver.

use std::fmt;
use std::path::PathBuf;

/// How to reach SurrealDB. The two embedded engines require their own Cargo features.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SurrealProtocol {
    /// Plain WebSocket, normally for local development.
    #[default]
    Ws,
    /// WebSocket with certificate and hostname verification.
    Wss,
    /// Stateless HTTP RPC.
    Http,
    /// Stateless HTTP RPC over verified TLS.
    Https,
    /// An isolated in-memory database.
    Memory,
    /// An on-disk SurrealKV database.
    SurrealKv,
}

impl SurrealProtocol {
    /// Whether this engine lives inside the application process.
    #[must_use]
    pub const fn embedded(self) -> bool {
        matches!(self, Self::Memory | Self::SurrealKv)
    }

    /// Whether connections use verified TLS.
    #[must_use]
    pub const fn secure(self) -> bool {
        matches!(self, Self::Wss | Self::Https)
    }
}

/// The scope of the credentials used to sign in to a SurrealDB session.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SurrealAuthLevel {
    /// A system user or bearer access method defined on the root.
    #[default]
    Root,
    /// A system user or bearer access method defined on the selected namespace.
    Namespace,
    /// A system user or bearer access method defined on the selected database.
    Database,
    /// An access token for the database (not a Cloud management token).
    Token,
    /// Skip authentication, for embedded engines or explicitly unauthenticated servers.
    None,
}

/// A SurrealDB connection. Namespace and database are both required, including for embedded engines.
///
/// Passwords, bearer keys and database tokens can also come from
/// [a provider](super::ConnectionConfig::password_provider) at connection time.
#[derive(Clone)]
#[non_exhaustive]
pub struct SurrealOptions {
    /// Transport or local storage engine. Defaults to WebSocket.
    pub protocol: SurrealProtocol,
    /// Server hostname or IP address. Defaults to `"localhost"` for remote connections.
    pub host: String,
    /// Explicit port. Otherwise use `8000` for plaintext or `443` for TLS.
    pub port: Option<u16>,
    /// The namespace selected before running queries.
    pub namespace: String,
    /// The database selected within the namespace.
    pub database: String,
    /// SurrealKV storage directory, relative to the application base path unless absolute.
    pub path: Option<PathBuf>,
    /// Credential scope. Defaults to the root for remote connections.
    pub auth_level: SurrealAuthLevel,
    /// Name of the bearer access method at the chosen scope.
    pub bearer_access: Option<String>,
    /// Key for the bearer grant, unless supplied by the password provider.
    pub bearer_key: Option<String>,
    /// System user at the chosen scope.
    pub username: Option<String>,
    /// System user password, unless supplied by the password provider.
    pub password: Option<String>,
    /// Database token for `SurrealAuthLevel::Token`, unless supplied by the password provider.
    pub token: Option<String>,
    /// Optional PEM file of trusted root CA certificates.
    pub ssl_root_cert: Option<PathBuf>,
    /// Optional client certificate PEM file for mutual TLS.
    pub ssl_client_cert: Option<PathBuf>,
    /// Optional client private key PEM file for mutual TLS.
    pub ssl_client_key: Option<PathBuf>,
}

impl fmt::Debug for SurrealOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SurrealOptions")
            .field("protocol", &self.protocol)
            .field("auth_level", &self.auth_level)
            .finish_non_exhaustive()
    }
}

impl Default for SurrealOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl SurrealOptions {
    /// Default to a local WebSocket server. Set a namespace, database and credentials before use.
    #[must_use]
    pub fn new() -> Self {
        Self {
            protocol: SurrealProtocol::Ws,
            host: "localhost".into(),
            port: None,
            namespace: String::new(),
            database: String::new(),
            path: None,
            auth_level: SurrealAuthLevel::Root,
            bearer_access: None,
            bearer_key: None,
            username: None,
            password: None,
            token: None,
            ssl_root_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
        }
    }

    /// Create an unauthenticated in-memory engine.
    #[must_use]
    pub fn memory() -> Self {
        Self {
            protocol: SurrealProtocol::Memory,
            host: String::new(),
            auth_level: SurrealAuthLevel::None,
            ..Self::new()
        }
    }

    /// Open an embedded SurrealKV directory, relative to the application base path if not absolute.
    #[must_use]
    pub fn surrealkv(path: impl Into<PathBuf>) -> Self {
        Self {
            protocol: SurrealProtocol::SurrealKv,
            path: Some(path.into()),
            ..Self::memory()
        }
    }

    #[must_use]
    pub const fn protocol(mut self, protocol: SurrealProtocol) -> Self {
        self.protocol = protocol;
        self
    }

    #[must_use]
    pub const fn ws(self) -> Self {
        self.protocol(SurrealProtocol::Ws)
    }

    #[must_use]
    pub const fn wss(self) -> Self {
        self.protocol(SurrealProtocol::Wss)
    }

    #[must_use]
    pub const fn http(self) -> Self {
        self.protocol(SurrealProtocol::Http)
    }

    #[must_use]
    pub const fn https(self) -> Self {
        self.protocol(SurrealProtocol::Https)
    }

    #[must_use]
    pub fn host(mut self, host: impl Into<String>) -> Self {
        self.host = host.into();
        self
    }

    #[must_use]
    pub const fn port(mut self, port: u16) -> Self {
        self.port = Some(port);
        self
    }

    /// Explicit ports take priority over the TLS and plaintext defaults.
    #[must_use]
    pub fn resolved_port(&self) -> u16 {
        self.port.unwrap_or(if self.protocol.secure() { 443 } else { 8000 })
    }

    #[must_use]
    pub fn namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = namespace.into();
        self
    }

    #[must_use]
    pub fn database(mut self, database: impl Into<String>) -> Self {
        self.database = database.into();
        self
    }

    #[must_use]
    pub const fn auth_level(mut self, level: SurrealAuthLevel) -> Self {
        self.auth_level = level;
        self
    }

    #[must_use]
    pub fn username(mut self, username: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self
    }

    #[must_use]
    pub fn password(mut self, password: impl Into<String>) -> Self {
        self.password = Some(password.into());
        self
    }

    /// Sign in through a named bearer access method at the selected scope.
    /// Supply its [key](Self::bearer_key) or use a password provider.
    #[must_use]
    pub fn bearer_access(mut self, access: impl Into<String>) -> Self {
        self.bearer_access = Some(access.into());
        self
    }

    #[must_use]
    pub fn bearer_key(mut self, key: impl Into<String>) -> Self {
        self.bearer_key = Some(key.into());
        self
    }

    #[must_use]
    pub fn token(mut self, token: impl Into<String>) -> Self {
        self.auth_level = SurrealAuthLevel::Token;
        self.token = Some(token.into());
        self
    }

    #[must_use]
    pub fn ssl_root_cert(mut self, path: impl Into<PathBuf>) -> Self {
        self.ssl_root_cert = Some(path.into());
        self
    }

    #[must_use]
    pub fn ssl_client_cert(mut self, path: impl Into<PathBuf>) -> Self {
        self.ssl_client_cert = Some(path.into());
        self
    }

    #[must_use]
    pub fn ssl_client_key(mut self, path: impl Into<PathBuf>) -> Self {
        self.ssl_client_key = Some(path.into());
        self
    }
}
