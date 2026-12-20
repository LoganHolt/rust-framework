use std::fmt::Write as _;

use surrealdb::types::{AlreadyExistsError, AuthError, NotAllowedError, NotFoundError, QueryError, ValidationError};

use super::super::{DatabaseError, ErrorKind, ServerError};

pub(super) fn secondary(error: &surrealdb::Error) -> bool {
    matches!(
        error.query_details(),
        Some(QueryError::NotExecuted | QueryError::Cancelled)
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

// The server includes record IDs, conflicting values and snippets of
// the original query in its messages. Keep those out of QueryError and
// the application's logs. An explicit THROW is an application message.
fn message(error: &surrealdb::Error, code: &str, kind: ErrorKind) -> String {
    match kind {
        ErrorKind::LostConnection => return "the SurrealDB connection was lost or the session expired".into(),
        ErrorKind::SerializationFailure => {
            return "the SurrealDB transaction conflicted with a concurrent write".into();
        }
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
