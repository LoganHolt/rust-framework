//! Lex only enough SurrealQL to recover top-level projection order and diagnostic
//! metadata. The SDK and the database remain responsible for parsing statements.

use std::collections::{HashMap, HashSet};

use super::DatabaseError;

#[derive(Default)]
pub(super) struct Statement {
    pub operation: String,
    pub table: Option<String>,
    pub names: Vec<String>,
    pub scalar: bool,
    pub only: bool,
    pub wildcard: bool,
    pub suppressed: bool,
    pub schema_definition: bool,
    pub returning: bool,
}

impl Statement {
    pub fn writes(&self) -> bool {
        matches!(
            self.operation.as_str(),
            "INSERT" | "CREATE" | "RELATE" | "UPDATE" | "UPSERT" | "DELETE"
        )
    }
}

pub(super) fn identifier(word: &str) -> Option<String> {
    if let Some(s) = word.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
        return Some(s.replace("\\`", "`").replace("\\\\", "\\"));
    }
    if let Some(s) = word.strip_prefix('⟨').and_then(|s| s.strip_suffix('⟩')) {
        return Some(s.to_owned());
    }
    (word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then(|| word.to_owned())
}

fn eq(t: &str, word: &str) -> bool {
    t.eq_ignore_ascii_case(word)
}

fn projection(tokens: &[&str], statement: &mut Statement) {
    let mut fields = tokens;
    if fields.first().is_some_and(|t| eq(t, "VALUE")) {
        statement.scalar = true;
        fields = &fields[1..];
    }
    for field in fields.split(|t| *t == ",") {
        if field == ["*"] || field.first().is_some_and(|t| eq(t, "BEFORE") || eq(t, "AFTER")) {
            statement.wildcard = true;
        } else if let Some(alias) = field.last()
            && (field.len() == 1 || eq(field[field.len() - 2], "AS"))
            && let Some(name) = identifier(alias)
        {
            statement.names.push(name);
        }
    }
}

fn describe(tokens: &[&str]) -> Statement {
    let mut stmt = Statement {
        operation: tokens[0].to_ascii_uppercase(),
        ..Statement::default()
    };
    if stmt.operation == "DEFINE"
        && let Some(kind) = tokens.get(1)
    {
        stmt.schema_definition = matches!(
            kind.to_ascii_uppercase().as_str(),
            "TYPE" | "FUNCTION" | "ANALYZER" | "SEQUENCE" | "TABLE" | "FIELD" | "INDEX" | "EVENT"
        );
    }
    let mut start = 1;
    let op = stmt.operation.as_str();
    if op == "LIVE" && tokens.get(1).is_some_and(|t| eq(t, "SELECT")) {
        start = 2;
        stmt.operation = "LIVE SELECT".into();
    }
    let op = stmt.operation.as_str();
    let mut target = match op {
        "SELECT" | "LIVE SELECT" => {
            let end = tokens.iter().position(|t| eq(t, "FROM")).unwrap_or(tokens.len());
            projection(&tokens[start..end], &mut stmt);
            end + 1
        }
        "INFO" | "REMOVE" | "DEFINE" => tokens
            .iter()
            .position(|t| eq(t, "TABLE"))
            .map_or(tokens.len(), |i| i + 1),
        "RELATE" => tokens
            .windows(2)
            .position(|w| w == ["-", ">"] || w == ["<", "-"])
            .map_or(tokens.len(), |i| i + 2),
        "CREATE" | "INSERT" | "UPSERT" | "UPDATE" | "DELETE" => 1,
        _ => tokens.len(),
    };
    stmt.only = tokens.get(target).is_some_and(|t| eq(t, "ONLY"));
    while tokens.get(target).is_some_and(|t| {
        ["ONLY", "INTO", "IGNORE", "FROM", "IF", "NOT", "EXISTS", "OVERWRITE"]
            .iter()
            .any(|w| eq(t, w))
    }) {
        target += 1;
    }
    stmt.table = tokens.get(target).and_then(|word| identifier(word));
    if stmt.writes()
        && let Some(index) = tokens.iter().position(|t| eq(t, "RETURN"))
    {
        stmt.returning = true;
        stmt.suppressed = tokens.get(index + 1).is_some_and(|t| eq(t, "NONE"));
        projection(&tokens[index + 1..], &mut stmt);
    }
    stmt
}

/// Emit comment-free tokens. Quoted strings and identifiers stay intact.
pub(super) fn tokens(mut input: &str) -> Option<Vec<&str>> {
    let mut result = Vec::new();
    loop {
        input = input.trim_start();
        let Some(first) = input.chars().next() else {
            return Some(result);
        };
        if input.starts_with("--") || input.starts_with("//") || first == '#' {
            input = input.split_once(['\r', '\n']).map_or("", |(_, rest)| rest);
            continue;
        }
        if let Some(comment) = input.strip_prefix("/*") {
            input = comment.split_once("*/")?.1;
            continue;
        }
        let len = match first {
            '\'' | '"' | '`' | '⟨' => {
                let end = if first == '⟨' { '⟩' } else { first };
                let mut chars = input.char_indices().skip(1);
                loop {
                    let (i, c) = chars.next()?;
                    if c == end {
                        break i + c.len_utf8();
                    }
                    if c == '\\' {
                        chars.next()?;
                    }
                }
            }
            'a'..='z' | 'A'..='Z' | '_' | '$' | '0'..='9' => {
                1 + input[1..]
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    .count()
            }
            _ => first.len_utf8(),
        };
        result.push(&input[..len]);
        input = &input[len..];
    }
}

pub(super) fn statements(sql: &str) -> Result<Vec<Statement>, DatabaseError> {
    let mut result = Vec::new();
    let mut top = Vec::new();
    let mut depth = 0usize;
    for token in tokens(sql)
        .ok_or_else(|| DatabaseError::Protocol("unterminated SurrealQL literal or comment".into()))?
        .into_iter()
        .chain([";"])
    {
        if token == ";" && depth == 0 {
            if !top.is_empty() {
                result.push(describe(&top));
                top.clear();
            }
            continue;
        }
        if depth == 0 {
            top.push(token);
        }
        match token {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(result)
}

pub(super) fn protected(name: &str) -> bool {
    matches!(name, "access" | "auth" | "session" | "token")
}

pub(super) fn validate_names(sql: &str, names: &[String]) -> Result<(), DatabaseError> {
    let parameters: HashSet<_> = tokens(sql)
        .ok_or_else(|| DatabaseError::Protocol("unterminated SurrealQL literal or comment".into()))?
        .into_iter()
        .filter_map(|token| token.strip_prefix('$'))
        .collect();
    for name in names {
        if name.is_empty()
            || name.starts_with(|c: char| c.is_ascii_digit())
            || protected(name)
            || name.strip_prefix("_p").is_some_and(|n| n.parse::<usize>().is_ok())
            || !parameters.contains(name.as_str())
        {
            return Err(DatabaseError::Encode(
                "invalid, reserved or unused SurrealQL parameter".into(),
            ));
        }
    }
    Ok(())
}

/// Only cast bound parameters. Leave comments, quoted identifiers and strings intact.
pub(super) fn cast_parameters(sql: &str, casts: &HashMap<String, String>) -> Result<String, DatabaseError> {
    let mut output = String::with_capacity(sql.len());
    let mut cursor = 0;
    for token in
        tokens(sql).ok_or_else(|| DatabaseError::Protocol("unterminated SurrealQL literal or comment".into()))?
    {
        let Some(expression) = token.strip_prefix('$').and_then(|name| casts.get(name)) else {
            continue;
        };
        let start = token.as_ptr().addr() - sql.as_ptr().addr();
        output.push_str(&sql[cursor..start]);
        output.push_str(expression);
        cursor = start + token.len();
    }
    output.push_str(&sql[cursor..]);
    Ok(output)
}

/// Generated variables must occur once each and in capture order. The
/// dialect-neutral macro cannot tell an infix SQL operator from a // comment.
pub(super) fn valid_template(sql: &str, count: usize) -> bool {
    valid_fragment(sql, 0, count)
}

pub(super) fn valid_fragment(sql: &str, offset: usize, count: usize) -> bool {
    let Some(tokens) = tokens(sql) else {
        return false;
    };
    let mut seen = offset;
    for token in tokens {
        if let Some(suffix) = token.strip_prefix("$_p") {
            seen += 1;
            if suffix.parse::<usize>().ok() != Some(seen) {
                return false;
            }
        }
    }
    seen == offset + count
}

/// A read-shaped call can contain a write, including a nested mutation or
/// user-defined function. Route conservatively when a token is ambiguous.
pub(super) fn may_write(sql: &str) -> bool {
    let Some(words) = tokens(sql) else {
        return true;
    };
    words.iter().any(|word| {
        matches!(
            word.to_ascii_uppercase().as_str(),
            "INSERT"
                | "CREATE"
                | "UPDATE"
                | "UPSERT"
                | "RELATE"
                | "DELETE"
                | "ACCESS"
                | "DEFINE"
                | "REMOVE"
                | "ALTER"
                | "REBUILD"
                | "KILL"
                | "FN"
                | "SEQUENCE"
                | "BEGIN"
        )
    })
}

/// DELETE normally suppresses its result. Where the public API promises a
/// count or rows, ask for a result in the same statement as the mutation.
pub(super) fn with_output(sql: &str, rows: bool) -> Result<Option<String>, DatabaseError> {
    let shapes = statements(sql)?;
    if shapes.iter().any(|s| s.suppressed) {
        return Err(DatabaseError::Protocol(
            "RETURN NONE cannot supply affected rows. Use statement() or request a result".into(),
        ));
    }
    if !shapes.iter().any(|s| s.operation == "DELETE" && !s.returning) {
        return Ok(None);
    }
    if shapes.len() != 1 {
        return Err(DatabaseError::Protocol(
            "a multi-statement delete needs an explicit RETURN projection".into(),
        ));
    }
    // Insert before any trailing options, comments or statement delimiter.
    // These tokens are slices of the original, already validated input.
    let words = tokens(sql).expect("statements tokenized this input");
    let mut depth = 0_usize;
    let mut position = 0;
    for word in words {
        if depth == 0 && (word == ";" || eq(word, "TIMEOUT") || eq(word, "EXPLAIN")) {
            break;
        }
        match word {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.saturating_sub(1),
            _ => {}
        }
        position = word.as_ptr().addr() - sql.as_ptr().addr() + word.len();
    }
    let mut projected = sql.to_owned();
    projected.insert_str(position, if rows { " RETURN BEFORE" } else { " RETURN VALUE 1" });
    Ok(Some(projected))
}

fn known(operation: &str) -> bool {
    matches!(
        operation,
        "SELECT"
            | "LIVE SELECT"
            | "INSERT"
            | "CREATE"
            | "UPDATE"
            | "UPSERT"
            | "RELATE"
            | "DELETE"
            | "ACCESS"
            | "DEFINE"
            | "REMOVE"
            | "INFO"
            | "ALTER"
            | "REBUILD"
            | "RETURN"
            | "LET"
            | "BEGIN"
            | "COMMIT"
            | "CANCEL"
            | "ROLLBACK"
            | "THROW"
            | "KILL"
            | "SHOW"
            | "EXPLAIN"
            | "IF"
            | "FOR"
    )
}

pub(super) fn target(sql: &str) -> Option<(String, Option<String>)> {
    let first = statements(sql).ok()?.into_iter().next()?;
    if !known(&first.operation) {
        return None;
    }
    let table = first
        .table
        .filter(|name| name.len() <= 128 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
    Some((first.operation, table))
}

/// SurrealQL permits unquoted string record keys, complex IDs, and literals
/// prefixed by a type. Export only grammar tokens and generated parameters.
/// Collection names come separately from the statement's target.
pub(super) fn sanitize(sql: &str) -> Option<String> {
    let tokens = tokens(sql)?;
    let mut redacted = Vec::with_capacity(tokens.len());
    let mut key = false;
    for word in tokens {
        if word == "/" || word == "\\" {
            return None;
        }
        let keyword = word.to_ascii_uppercase();
        let safe = known(&keyword)
            || matches!(
                keyword.as_str(),
                "AS" | "ONLY"
                    | "ALL"
                    | "BY"
                    | "FROM"
                    | "ON"
                    | "WHERE"
                    | "GROUP"
                    | "ORDER"
                    | "LIMIT"
                    | "START"
                    | "AT"
                    | "ASC"
                    | "DESC"
                    | "FOR"
                    | "AFTER"
                    | "BEFORE"
                    | "SET"
                    | "INTO"
                    | "MERGE"
                    | "CONTENT"
                    | "VALUE"
                    | "IS"
                    | "AND"
                    | "OR"
                    | "INSIDE"
                    | "NOT"
                    | "TABLE"
                    | "FIELD"
                    | "INDEX"
                    | "LIVE"
                    | "TRANSACTION"
                    | "THEN"
                    | "ELSE"
                    | "END"
                    | "PERMISSIONS"
                    | "STRUCTURE"
                    | "DB"
                    | "{"
                    | "}"
                    | "("
                    | ")"
                    | "["
                    | "]"
                    | ","
                    | ";"
                    | "="
                    | "<"
                    | ">"
                    | "!"
                    | "*"
                    | "+"
                    | "-"
                    | ":"
            );
        let parameter = word
            .strip_prefix("$_p")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
        redacted.push(if (safe || parameter) && !key { word } else { "?" });
        key = word == ":";
    }
    Some(redacted.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_safe_targets_become_span_names() {
        for (sql, operation, collection) in [
            ("CREATE ONLY books:sensitive", "CREATE", "books"),
            ("UPSERT `books`:sensitive", "UPSERT", "books"),
            ("DELETE books:sensitive", "DELETE", "books"),
            ("RELATE books:a->links->books:b", "RELATE", "links"),
            ("LIVE SELECT * FROM books", "LIVE SELECT", "books"),
            ("DEFINE TABLE IF NOT EXISTS books", "DEFINE", "books"),
            ("REMOVE TABLE books", "REMOVE", "books"),
            ("INFO FOR TABLE books", "INFO", "books"),
        ] {
            assert_eq!(
                target(sql),
                Some((operation.to_owned(), Some(collection.to_owned()))),
                "{sql}"
            );
        }
        assert_eq!(target("SELECT * FROM $input"), Some(("SELECT".into(), None)));
        let grant = "ACCESS catalog ON DATABASE GRANT FOR USER reader";
        assert_eq!(target(grant), Some(("ACCESS".into(), None)));
        assert!(may_write(grant));
        assert!(target("sensitive").is_none());
    }

    #[test]
    fn diagnostics_omit_literals_keys_and_comments() {
        let sql = r#"SELECT * FROM books:sensitive WHERE t = d'2020-01-01' AND s = "sensitive" AND u = $_p1
            // sensitive
            AND n = 12345 /* sensitive */ AND b = 'it\'s sensitive' -- sensitive
            AND k = r'books:sensitive' # sensitive"#;
        let text = sanitize(sql).unwrap();
        assert!(text.contains("$_p1"));
        for secret in ["sensitive", "2020", "12345"] {
            assert!(!text.contains(secret));
        }
        assert!(sanitize("RETURN 'sensitive").is_none());
        assert!(sanitize("RETURN /sensitive/").is_none());
        assert!(!valid_template("LET $_p1 = 3; RETURN $_p1", 1));
        assert!(!valid_template("RETURN 1 // $_p1", 1));
        assert!(valid_template("LET $x = $_p1; RETURN $x", 1));
    }
}
