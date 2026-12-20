//! Sign in at the scope where the user or access method was defined.

use surrealdb::opt::auth;
use surrealdb::types::SurrealValue;

use crate::config::database::{SurrealAuthLevel as Auth, SurrealOptions};

use super::Client;

// A bearer grant is exchanged for a session by signin. The server selects
// the access method's scope by the presence of `ns` and `db` in the request.
#[derive(SurrealValue)]
#[surreal(untagged)]
enum Bearer {
    Root {
        ac: String,
        key: String,
    },
    Namespace {
        ns: String,
        ac: String,
        key: String,
    },
    Database {
        ns: String,
        db: String,
        ac: String,
        key: String,
    },
}

impl auth::Credentials<auth::Signin> for Bearer {}

pub(super) async fn authenticate(client: &Client, options: &SurrealOptions) -> surrealdb::Result<()> {
    let namespace = options.namespace.clone();
    let database = options.database.clone();
    let username = options.username.clone().unwrap_or_default();
    let password = options.password.clone().unwrap_or_default();
    let key = options.bearer_key.clone().unwrap_or_default();
    let signin = match (options.auth_level, options.bearer_access.clone()) {
        (Auth::None, _) => return Ok(()),
        (Auth::Token, _) => {
            return client
                .authenticate(options.token.as_deref().unwrap_or_default())
                .await
                .map(|_| ());
        }
        (Auth::Root, Some(ac)) => client.signin(Bearer::Root { ac, key }),
        (Auth::Namespace, Some(ac)) => client.signin(Bearer::Namespace { ns: namespace, ac, key }),
        (Auth::Database, Some(ac)) => client.signin(Bearer::Database {
            ns: namespace,
            db: database,
            ac,
            key,
        }),
        (Auth::Root, None) => client.signin(auth::Root { username, password }),
        (Auth::Namespace, None) => client.signin(auth::Namespace {
            namespace,
            username,
            password,
        }),
        (Auth::Database, None) => client.signin(auth::Database {
            namespace,
            database,
            username,
            password,
        }),
    };
    signin.await.map(|_| ())
}
