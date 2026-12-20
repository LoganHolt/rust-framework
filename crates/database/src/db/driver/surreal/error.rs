use std::fmt::Write as _;
use std::sync::LazyLock;

use regex::Regex;
use surrealdb::types::{AlreadyExistsError, AuthError, NotAllowedError, NotFoundError, QueryError, ValidationError};

use super::super::{DatabaseError, ErrorKind, ServerError};

pub(super) fn secondary(error: &surrealdb::Error) -> bool {
    matches!(
        error.query_details(),
        Some(QueryError::NotExecuted | QueryError::Cancelled)
    )
}

// A sign-in failure may include the supplied credentials. Keep transport and
// provisioning errors actionable without forwarding the server's message.
pub(super) fn authentication(error: &surrealdb::Error) -> DatabaseError {
    for cause in std::iter::successors(Some(error), |e| e.cause()) {
        if cause.is_connection()
            || matches!(
                cause.not_found_details(),
                Some(NotFoundError::Namespace { .. } | NotFoundError::Database { .. } | NotFoundError::Session { .. })
            )
        {
            return cause.clone().into();
        }
    }
    super::protocol(
        "SurrealDB authentication failed. Check the credentials and scope. Database users need an existing namespace and database",
    )
}

/// Classify the structured cause chain. Text (including a user-supplied THROW)
/// never decides whether an application transaction should be retried.
impl From<surrealdb::Error> for DatabaseError {
    fn from(error: surrealdb::Error) -> Self {
        let mut code = error.kind_str().to_owned();
        let mut kind = ErrorKind::Other;
        let mut constraint = None;
        for detail in std::iter::successors(Some(&error), |e| e.cause()) {
            if detail.is_connection()
                || matches!(detail.not_found_details(), Some(NotFoundError::Session { .. }))
                || matches!(
                    detail.not_allowed_details(),
                    Some(NotAllowedError::Auth(
                        AuthError::TokenExpired | AuthError::SessionExpired
                    ))
                )
            {
                kind = ErrorKind::LostConnection;
                break;
            }
            if matches!(detail.query_details(), Some(QueryError::TransactionConflict)) {
                code = "-32009".into();
                kind = ErrorKind::SerializationFailure;
                break;
            }
            match detail.already_exists_details() {
                Some(AlreadyExistsError::Record { .. }) => {
                    kind = ErrorKind::UniqueViolation;
                    code = "AlreadyExists::Record".into();
                    break;
                }
                Some(AlreadyExistsError::Index { name, .. }) => {
                    constraint = Some(name.clone());
                    kind = ErrorKind::UniqueViolation;
                    code = "AlreadyExists::Index".into();
                    break;
                }
                _ => {}
            }
            if let Some(violation) = constraint_violation(detail) {
                kind = violation;
            }
            match detail.not_found_details() {
                Some(NotFoundError::Database { .. }) => code = "NotFound::Database".into(),
                Some(NotFoundError::Namespace { .. }) => code = "NotFound::Namespace".into(),
                Some(NotFoundError::Table { .. }) => code = "NotFound::Table".into(),
                _ => {}
            }
        }
        DatabaseError::Database(ServerError {
            message: message(&error, &code, kind),
            code: Some(code),
            mysql_errno: None,
            constraint,
            routine: None,
            kind,
        })
    }
}

// SurrealDB 4.1 reports these constraints as Internal or InvalidRequest.
// Match only the engine's diagnostics in those categories. A THROW, a bad
// element in an array or an unrelated type error must keep its own meaning.
fn constraint_violation(error: &surrealdb::Error) -> Option<ErrorKind> {
    static REQUIRED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\ACouldn't coerce value for field `[^`]+` of `[^`]+`: Expected `[^`]+` but found `(NONE|NULL)`\z")
            .expect("valid field coercion pattern")
    });
    static ASSERT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\AFound .+ for field `[^`]+`, with record `[^`]+`, but field must conform to: .+\z")
            .expect("valid field assertion pattern")
    });
    static REJECT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\A(?:An error occurred while updating references(?: for `[^`]+`)?: )*",
            r"Cannot delete (?:`[^`]+`|the record) as it is referenced by ",
            r"(?:`[^`]+`|another record) with an ON DELETE REJECT clause\z"
        ))
        .expect("valid reference rejection pattern")
    });

    let message = error.message();
    let invalid = matches!(error.validation_details(), Some(ValidationError::InvalidRequest));
    if invalid && REQUIRED.is_match(message) {
        return Some(ErrorKind::NotNullViolation);
    }
    if error.is_internal() && ASSERT.is_match(message) {
        if message.starts_with("Found NULL for field `")
            && message.ends_with("must conform to: $value != NONE AND $value != NULL")
        {
            return Some(ErrorKind::NotNullViolation);
        }
        return Some(ErrorKind::CheckViolation);
    }
    if (invalid || error.is_internal()) && REJECT.is_match(message) {
        return Some(ErrorKind::ForeignKeyViolation);
    }
    None
}

// The server includes record IDs, conflicting values and snippets of
// the original query in its messages. Keep those out of QueryError and
// the application's logs. An explicit THROW is an application message.
fn message(error: &surrealdb::Error, code: &str, kind: ErrorKind) -> String {
    match kind {
        ErrorKind::LostConnection => return "the SurrealDB connection was lost or the session expired".into(),
        ErrorKind::SerializationFailure => {
            return "the SurrealDB transaction conflicted with a concurrent write".into();
        }
        ErrorKind::ForeignKeyViolation => return "another record references the SurrealDB record being deleted".into(),
        ErrorKind::CheckViolation => return "a SurrealDB field assertion failed".into(),
        ErrorKind::NotNullViolation => return "a required SurrealDB field is missing or null".into(),
        ErrorKind::UniqueViolation => return "a record or unique index value already exists in SurrealDB".into(),
        _ => {}
    }
    match code {
        "NotFound::Namespace" => return "the SurrealDB namespace does not exist. Provision it with an administrator account before migrating".into(),
        "NotFound::Database" => return "the SurrealDB database does not exist. Provision it in the selected namespace before migrating".into(),
        "NotFound::Table" => return "the SurrealDB table does not exist".into(),
        _ => {}
    }
    for cause in std::iter::successors(Some(error), |e| e.cause()) {
        if cause.is_thrown() {
            return cause.message().to_owned();
        }
        match cause.validation_details() {
            Some(ValidationError::Parse) => return "SurrealQL parse error".into(),
            Some(ValidationError::InvalidParameter { name }) if crate::db::surrealql::protected(name) => {
                return format!("SurrealDB reserves `${name}`. Choose another variable name");
            }
            _ => {}
        }
        if cause.is_not_allowed() {
            return "SurrealDB denied this operation. Check the selected namespace, database and permissions".into();
        }
        if cause.is_already_exists() {
            return "the requested SurrealDB definition already exists".into();
        }
        if let Some(reason) = cause.query_details() {
            match reason {
                QueryError::TimedOut { .. } => return "the SurrealDB query timed out".into(),
                QueryError::Cancelled => return "the SurrealDB query was cancelled".into(),
                QueryError::NotExecuted => return "the SurrealDB query was not executed".into(),
                _ => {}
            }
        }
    }
    format!("SurrealDB rejected the request ({code})")
}

/// Identify a failed statement without including its text or changing a thrown message.
pub(super) fn statement(error: surrealdb::Error, index: usize, count: usize) -> DatabaseError {
    if count < 2 || error.is_thrown() {
        return error.into();
    }

    let mut error = DatabaseError::from(error);
    if let DatabaseError::Database(server) = &mut error {
        let _ = write!(server.message, " (statement {})", index + 1);
    }
    error
}

/// A failed transaction marks other slots as cancelled or unexecuted. Report the
/// earliest actual failure even when the server listed an earlier cancelled row.
pub(super) fn check(results: &mut surrealdb::IndexedResults) -> Result<usize, DatabaseError> {
    let count = results.num_statements();
    if let Some((index, error)) = results
        .take_errors()
        .into_iter()
        .min_by_key(|(index, err)| (secondary(err), *index))
    {
        return Err(statement(error, index, count));
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::database::{ConnectionConfig, Database};
    use crate::db::DatabaseManager;
    use tokio::time::Instant;

    #[test]
    fn sign_in_distinguishes_transport_and_scope_errors_from_bad_credentials() {
        let lost = surrealdb::Error::connection("private".into(), surrealdb::types::ConnectionError::ConnectionFailed);
        let wrapped = surrealdb::Error::internal("private".into()).with_cause(lost);
        let error = authentication(&wrapped);
        assert!(error.is_lost_connection());
        assert!(!format!("{error:?}").contains("private"));

        for (cause, code) in [
            (
                NotFoundError::Namespace { name: "private".into() },
                "NotFound::Namespace",
            ),
            (NotFoundError::Database { name: "private".into() }, "NotFound::Database"),
        ] {
            let error = authentication(&surrealdb::Error::not_found("private".into(), cause));
            assert_eq!(error.as_server_error().unwrap().code.as_deref(), Some(code));
            assert!(!format!("{error:?}").contains("private"));
        }

        let error = authentication(&surrealdb::Error::not_allowed("private".into(), None));
        assert!(!error.is_lost_connection());
        assert!(!format!("{error:?}").contains("private"));
    }

    #[test]
    fn hidden_references_are_classified_without_matching_thrown_messages() {
        for target in ["`books:one`", "the record"] {
            let text =
                format!("Cannot delete {target} as it is referenced by another record with an ON DELETE REJECT clause");
            let error = surrealdb::Error::validation(text.clone(), ValidationError::InvalidRequest);
            assert!(DatabaseError::from(error).is_foreign_key_violation());
            assert!(!DatabaseError::from(surrealdb::Error::thrown(text.clone())).is_foreign_key_violation());
            assert!(
                !DatabaseError::from(surrealdb::Error::validation(text, ValidationError::Parse))
                    .is_foreign_key_violation()
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn conflicts_wait_between_attempts_and_stop_at_the_limit() -> crate::Result<()> {
        let db = DatabaseManager::new(&Database::default(), std::env::temp_dir())
            .connect(ConnectionConfig::new("surreal://dev@localhost/library/test"))?;
        let mut started = Vec::new();
        let error = db
            .retry_transaction(3, || {
                started.push(Instant::now());
                let conflict = surrealdb::Error::query("conflict".into(), QueryError::TransactionConflict);
                std::future::ready(Err::<(), _>(DatabaseError::from(conflict).into()))
            })
            .await
            .unwrap_err();

        assert!(error.downcast_ref::<DatabaseError>().unwrap().is_retryable(db.driver()));
        assert_eq!(started.len(), 3);
        assert!(started.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(started[2], Instant::now());
        Ok(())
    }
}
