//! Native schema-only dumps. Never use an unrestricted datastore export: it
//! also includes application rows, credentials, and access definitions.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use serde_json::Value as Json;

use crate::Result;
use crate::config::database::{SurrealOptions, SurrealProtocol};
use crate::db::driver::DriverOptions;
use crate::db::identifier::push_quoted;
use crate::db::{AssertSqlSafe, Connection, Driver, Literal, Row};
use crate::error::fail;

type Definitions = BTreeMap<String, String>;

const COMPATIBILITY: &str = "-- SurrealDB compatibility ";

fn writer(connection: &Connection) -> Result<SurrealOptions> {
    match DriverOptions::resolve(&connection.writer_source(), &connection.base_path(), None)? {
        DriverOptions::SurrealDb(options) => Ok(options.settings),
        #[cfg(any(
            feature = "database-postgres",
            feature = "database-mysql",
            feature = "database-sqlite"
        ))]
        _ => Err(fail("expected a SurrealDB writer")),
    }
}

pub(super) fn require_transactions(connection: &Connection) -> Result<()> {
    if matches!(
        writer(connection)?.protocol,
        SurrealProtocol::Http | SurrealProtocol::Https
    ) {
        return Err(fail(
            "SurrealDB migrations require a WebSocket or embedded writer, including connection-based migrations",
        ));
    }
    Ok(())
}

fn ident(name: &str) -> String {
    let mut out = String::new();
    push_quoted(&mut out, Driver::SurrealDb, name);
    out
}

fn definitions(info: &Row, section: &str) -> Result<Definitions> {
    Ok(serde_json::from_value(info.try_get(section)?)?)
}

struct Table {
    name: String,
    definition: String,
    info: Row,
    relation: bool,
    view: bool,
    dependents: BTreeSet<String>,
}

struct Catalog {
    database: Row,
    tables: Vec<Table>,
}

impl Catalog {
    async fn read(connection: &Connection) -> Result<Self> {
        let selected = writer(connection)?;
        let scope = connection
            .query("RETURN [session::ns(), session::db()]")
            .use_write_connection()
            .select_as::<String>()
            .await?;
        if scope != [selected.namespace, selected.database] {
            return Err(fail(
                "SurrealDB schema operation resolved to a different namespace or database",
            ));
        }
        let database = connection
            .query("INFO FOR DB")
            .use_write_connection()
            .select_one()
            .await?
            .ok_or_else(|| fail("missing SurrealDB database metadata"))?;
        let structure = connection
            .query("INFO FOR DB STRUCTURE")
            .use_write_connection()
            .select_one()
            .await?
            .ok_or_else(|| fail("missing SurrealDB database structure"))?;
        let structured: Vec<Json> = serde_json::from_value(structure.try_get("tables")?)?;
        let mut tables = Vec::new();
        for (name, definition) in definitions(&database, "tables")? {
            let detail = structured
                .iter()
                .find(|d| d["name"] == name)
                .ok_or_else(|| fail("SurrealDB schema changed during inspection"))?;
            let info = connection
                .query("INFO FOR TABLE $_p1")
                .bind(&name)
                .use_write_connection()
                .select_one()
                .await?
                .ok_or_else(|| fail("missing SurrealDB table metadata"))?;
            let dependents = definitions(&info, "tables")?.into_keys().collect();
            tables.push(Table {
                name,
                definition,
                info,
                relation: detail["kind"]["kind"] == "RELATION",
                view: detail["view"].is_string(),
                dependents,
            });
        }
        // Emit vertices before relations, then views after all their sources.
        tables.sort_by_key(|t| (t.view, t.relation));
        let mut ordered = Vec::new();
        while !tables.is_empty() {
            let index = tables
                .iter()
                .position(|t| !tables.iter().any(|s| s.dependents.contains(&t.name)))
                .ok_or_else(|| fail("cyclic SurrealDB table dependencies"))?;
            ordered.push(tables.remove(index));
        }
        Ok(Self {
            database,
            tables: ordered,
        })
    }
}

pub(super) async fn dump(connection: &Connection, migration_data: bool) -> Result<Vec<u8>> {
    let catalog = Catalog::read(connection).await?;
    let level: i64 = catalog.database.try_get("compatibility")?;
    let mut out = format!("{COMPATIBILITY}{level}\n");
    for section in ["types", "functions", "analyzers", "sequences"] {
        for definition in definitions(&catalog.database, section)?.values() {
            let _ = writeln!(out, "{definition};");
        }
    }
    for table in &catalog.tables {
        let _ = writeln!(out, "{};", table.definition);
    }
    for section in ["fields", "indexes", "events"] {
        for table in &catalog.tables {
            for (name, mut definition) in definitions(&table.info, section)? {
                // Typed arrays create child fields and relations create their
                // endpoints. Reapply the original permissions and constraints.
                let endpoint = table.relation && matches!(name.as_str(), "in" | "out");
                if section == "fields" && (endpoint || name.contains(".*")) {
                    definition = definition.replacen("DEFINE FIELD ", "DEFINE FIELD OVERWRITE ", 1);
                }
                let _ = writeln!(out, "{definition};");
            }
        }
    }
    if migration_data {
        let rows = connection
            .query("SELECT `migration`, `batch` FROM `migrations` ORDER BY id")
            .use_write_connection()
            .select_as::<(String, i64)>()
            .await?;
        for (name, batch) in rows {
            let name = connection.escape(Literal::from(name))?;
            let _ = writeln!(
                out,
                "CREATE `migrations` SET `migration` = {}, `batch` = {batch};",
                name.as_str()
            );
        }
    }
    Ok(out.into_bytes())
}

// Dumps are trusted application files. Reject accidental data exports,
// credentials and incompatible schemas before modifying the target database.
pub(super) async fn validate_dump<'a>(connection: &Connection, path: &Path, bytes: &'a [u8]) -> Result<&'a str> {
    require_transactions(connection)?;
    if path.extension().is_none_or(|ext| ext != "surql") {
        return Err(fail("SurrealDB schema files must end in .surql"));
    }
    let sql = std::str::from_utf8(bytes).map_err(|_| fail("SurrealDB schema files must contain UTF-8"))?;
    for statement in crate::db::surrealql::statements(sql)? {
        if !statement.schema_definition
            && !(statement.operation == "CREATE" && statement.table.as_deref() == Some("migrations"))
        {
            return Err(fail(
                "a SurrealDB schema dump may contain definitions and the migration ledger only",
            ));
        }
    }
    if let Some(level) = sql.lines().next().and_then(|line| line.strip_prefix(COMPATIBILITY)) {
        let expected = level
            .trim()
            .parse::<i64>()
            .map_err(|_| fail("invalid SurrealDB compatibility level in schema dump"))?;
        let actual = connection
            .query("RETURN (INFO FOR DB).compatibility")
            .use_write_connection()
            .scalar::<i64>()
            .await?
            .ok_or_else(|| fail("missing SurrealDB database compatibility level"))?;
        if expected != actual {
            return Err(fail(format!(
                "schema dump requires SurrealDB compatibility {expected}, but this database uses {actual}"
            )));
        }
    }
    Ok(sql)
}

pub(super) async fn load(connection: &Connection, path: &Path, bytes: &[u8]) -> Result<()> {
    let sql = validate_dump(connection, path, bytes).await?;
    connection
        .transaction(async |tx| {
            // If a previous attempt created an empty ledger, replace it as
            // part of the same transaction as the rest of the schema.
            if tx.schema().has_table("migrations").await? {
                if tx
                    .query("SELECT VALUE true FROM `migrations` LIMIT 1")
                    .scalar::<bool>()
                    .await?
                    .is_some()
                {
                    return Err(fail("cannot load a schema dump after migrations have run"));
                }
                tx.schema().drop("migrations").await?;
            }
            if !sql.trim().is_empty() {
                tx.query(AssertSqlSafe(sql.to_owned())).unprepared().await?;
            }
            Ok(())
        })
        .await
}

pub(super) async fn drop_all(connection: &Connection) -> Result<()> {
    require_transactions(connection)?;
    let catalog = Catalog::read(connection).await?;
    let mut statements = String::new();
    for table in catalog.tables.iter().rev() {
        for event in definitions(&table.info, "events")?.keys() {
            let _ = writeln!(
                statements,
                "REMOVE EVENT {} ON TABLE {};",
                ident(event),
                ident(&table.name)
            );
        }
    }
    for table in catalog.tables.iter().rev() {
        let _ = writeln!(statements, "REMOVE TABLE {};", ident(&table.name));
    }
    for (section, kind) in [
        ("sequences", "SEQUENCE"),
        ("analyzers", "ANALYZER"),
        ("functions", "FUNCTION"),
        ("types", "TYPE"),
    ] {
        for name in definitions(&catalog.database, section)?.keys() {
            let name = if section == "functions" {
                format!("fn::{}", name.split("::").map(ident).collect::<Vec<_>>().join("::"))
            } else {
                ident(name)
            };
            let _ = writeln!(statements, "REMOVE {kind} {name};");
        }
    }
    if statements.is_empty() {
        return Ok(());
    }
    // Index maintenance can conflict with removing a table. Only retry
    // these generated removals after a confirmed transaction conflict.
    // Never repeat the user's migrations or a commit with a lost reply.
    connection
        .transaction_with_attempts(5, async |tx| {
            tx.query(AssertSqlSafe(statements.clone())).unprepared().await?;
            Ok(())
        })
        .await
}
