//! Compile a schema change into SurrealQL. Check every column and index before running the
//! first statement.

use super::*;
use crate::db::identifier::push_quoted;
use crate::db::schema::ReferenceAction;
use crate::db::schema::surreal::{Definition, IndexBuild};
use crate::db::surrealql::{statements, tokens};
use crate::error::fail;

const DRIVER: Driver = Driver::SurrealDb;

fn ident(name: &str) -> String {
    let mut out = String::new();
    push_quoted(&mut out, DRIVER, name);
    out
}

fn table_name(table: &TableName) -> Result<String> {
    if table.schema.is_some() || table.name.is_empty() {
        return Err(fail("SurrealDB requires an unqualified table name"));
    }
    Ok(ident(&table.name))
}

fn text(value: &str) -> Result<String> {
    Ok(escape(DRIVER, Literal::from(value))?.as_str().to_owned())
}

fn expression(expr: &Expr) -> Result<String> {
    let mut literals = Literals {
        error: None,
        expression: true,
    };
    let sql = render(DRIVER, Fragment::Expr(expr), &mut literals)?;
    match literals.error {
        Some(e) => Err(e),
        None => Ok(sql),
    }
}

fn permissions(clause: &str) -> Result<&str> {
    let Some(parts) = tokens(clause) else {
        return Err(fail("invalid SurrealDB permissions"));
    };
    match parts.first().map(|part| part.to_ascii_uppercase()).as_deref() {
        Some("NONE" | "FULL") if parts.len() == 1 => Ok(clause),
        Some("FOR" | "WHERE") if parts.len() > 1 => Ok(clause),
        _ => Err(fail("provide explicit SurrealDB permissions")),
    }
}

fn definition(change: &Definition) -> Result<Vec<Step>> {
    let mut steps = Vec::new();
    let sql = match change {
        Definition::Analyzer { name, rules } => {
            format!("DEFINE ANALYZER {} {rules}", ident(name))
        }
        Definition::Function {
            name,
            arguments,
            body,
            permissions: access,
        } => {
            if name.starts_with("fn::") || name.split("::").any(str::is_empty) {
                return Err(fail("provide a SurrealDB function name without the fn:: prefix"));
            }
            let name = name.split("::").map(ident).collect::<Vec<_>>().join("::");
            format!(
                "DEFINE FUNCTION fn::{name}({arguments}) {{\n{body}\n}} SECURITY INVOKER PERMISSIONS {}",
                permissions(access)?
            )
        }
        Definition::Event {
            table,
            name,
            condition,
            body,
        } => {
            let source = table_name(&TableName::parse(table))?;
            steps.push(require_table(table)?);
            format!(
                "DEFINE EVENT {} ON TABLE {source} WHEN ({condition}) THEN {{\n{body}\n}}",
                ident(name)
            )
        }
        Definition::View {
            name,
            query,
            permissions: access,
        } => {
            let name = table_name(&TableName::parse(name))?;
            if !matches!(statements(query).as_deref(), Ok([statement]) if statement.operation == "SELECT") {
                return Err(fail("a SurrealDB materialized view requires one SELECT"));
            }
            format!("DEFINE TABLE {name} AS {query}\nPERMISSIONS {}", permissions(access)?)
        }
        Definition::Rebuild { table, name, online } => {
            let source = table_name(&TableName::parse(table))?;
            let mut sql = format!("REBUILD INDEX {} ON TABLE {source}", ident(name));
            if *online {
                sql.push_str(" CONCURRENTLY");
                let build = IndexBuild {
                    table: table.clone(),
                    name: name.clone(),
                    expected: None,
                };
                return Ok(vec![Step::SurrealIndex { sql, build }]);
            }
            sql
        }
    };
    if !matches!(statements(&sql).as_deref(), Ok([_])) {
        return Err(fail("a SurrealDB schema change must contain one definition"));
    }
    steps.push(Step::Sql(sql));
    Ok(steps)
}

fn require_table(name: &str) -> Result<Step> {
    Ok(Step::Sql(format!(
        "IF (INFO FOR DB).tables[{}] IS NONE {{ THROW 'Cannot alter a missing table' }}",
        text(name)?
    )))
}

pub(super) fn plan(operation: &Operation) -> Result<Vec<Step>> {
    let mut steps = Vec::new();
    let blueprint = match operation {
        Operation::Surreal(change) => return definition(change),
        Operation::Create(b) => {
            let table = table_name(&b.table)?;
            let kind = if let Some((from, to)) = b.options.relation.as_deref() {
                if b.columns.iter().any(|c| matches!(c.name.as_str(), "in" | "out")) {
                    return Err(fail(
                        "SurrealDB defines the in and out fields of a relation automatically",
                    ));
                }
                format!("RELATION IN {} OUT {} ENFORCED", table_name(from)?, table_name(to)?)
            } else {
                "NORMAL".to_owned()
            };
            let mut sql = format!("DEFINE TABLE {table} TYPE {kind} SCHEMAFULL");
            if let Some(comment) = &b.options.comment {
                let _ = write!(sql, " COMMENT {}", text(comment)?);
            }
            sql.push_str(" PERMISSIONS NONE");
            steps.push(Step::Sql(sql));
            b
        }
        Operation::Alter(b) => {
            if b.options.relation.is_some() {
                return Err(fail("define the SurrealDB relation when creating the table"));
            }
            // `DEFINE FIELD` would create a schemaless table if the table name were misspelled...
            steps.push(require_table(&b.table.name)?);
            b
        }
        Operation::Drop { table, if_exists } => {
            let guard = if *if_exists { "IF EXISTS " } else { "" };
            let name = table_name(table)?;
            let sequence = format!("{}_id_seq", table.name);
            let arg = text(&sequence)?;
            // The sequence outlives its table, so drop it only if the ID still uses it...
            let plain = text(&format!("sequence::nextval({arg})"))?;
            let quoted = text(&format!("`sequence`::nextval({arg})"))?;
            return Ok(vec![
                Step::Sql(format!(
                    "IF (INFO FOR TABLE {name} STRUCTURE).fields[WHERE name = 'id'][0].default INSIDE [{plain}, {quoted}] {{ REMOVE SEQUENCE IF EXISTS {} }}",
                    ident(&sequence)
                )),
                Step::Sql(format!("REMOVE TABLE {guard}{name}")),
            ]);
        }
        Operation::Rename { .. } => return Err(fail("SurrealDB requires a data migration to rename a table")),
        Operation::VectorExtension => return Err(fail("SurrealDB vectors require no extension")),
    };
    let table = table_name(&blueprint.table)?;
    let options = &blueprint.options;
    if options.temporary || options.engine.is_some() || options.charset.is_some() || options.collation.is_some() {
        return Err(fail("unsupported table modifier for SurrealDB"));
    }
    for column in &blueprint.columns {
        if let Some(misuse) = &column.misuse {
            return Err(fail(format!("{misuse} cannot be applied to `{}`", column.name)));
        }
        if column.change || column.using.is_some() {
            return Err(fail(
                "altering a SurrealDB field requires explicit DEFINE FIELD OVERWRITE and a migration for existing rows",
            ));
        }
        if column.position.is_some()
            || column.charset.is_some()
            || column.collation.is_some()
            || column.invisible
            || column.instant
            || column.lock.is_some()
            || column.on_update_current
        {
            return Err(fail(format!("unsupported SurrealDB modifier on `{}`", column.name)));
        }
        field(&mut steps, &table, &blueprint.table.name, column)?;
    }
    for cmd in &blueprint.commands {
        if matches!(operation, Operation::Create(_)) && !creates(cmd) {
            return Err(fail(format!("`{}` requires an existing table", command_name(cmd))));
        }
        match cmd {
            Command::Index(definition) => index(&mut steps, &table, blueprint, definition)?,
            Command::DropIndex { name, .. } => {
                steps.push(Step::Sql(format!("REMOVE INDEX {} ON TABLE {table}", ident(name))));
            }
            Command::DropColumns(drop) if !drop.instant && drop.lock.is_none() => {
                drop_columns(&mut steps, &blueprint.table.name, &table, &drop.columns)?;
            }
            Command::Foreign(_) => {
                return Err(fail(
                    "a SurrealDB reference doesn't enforce target existence. Use an explicit record field and enforce existence in the write transaction",
                ));
            }
            _ => {
                return Err(fail(format!(
                    "the SurrealDB schema builder doesn't support `{}`",
                    command_name(cmd)
                )));
            }
        }
    }
    Ok(steps)
}

fn drop_columns(steps: &mut Vec<Step>, name: &str, table: &str, columns: &[String]) -> Result<()> {
    if columns.iter().any(|column| column == "id") {
        return Err(fail("cannot remove a SurrealDB record ID"));
    }

    // On a schemaless table or an older database, `REMOVE FIELD` leaves existing values readable...
    let name = text(name)?;
    steps.push(Step::Sql(format!(
        "IF (INFO FOR DB).compatibility != 4 OR (INFO FOR DB STRUCTURE).tables[WHERE name = {name}][0].schemafull != true \
         {{ THROW 'Dropping columns requires a SCHEMAFULL table at compatibility level 4' }}"
    )));

    // SurrealDB won't remove a field while an index still reads it...
    let fields = columns
        .iter()
        .map(|column| text(column))
        .collect::<Result<Vec<_>>>()?
        .join(", ");
    steps.push(Step::Sql(format!(
        "FOR $index IN (INFO FOR TABLE {table} STRUCTURE).indexes[WHERE cols CONTAINSANY [{fields}]] \
         {{ REMOVE INDEX $index.name ON TABLE {table} }}"
    )));
    for column in columns {
        steps.push(Step::Sql(format!("REMOVE FIELD {} ON TABLE {table}", ident(column))));
    }
    Ok(())
}

fn field(steps: &mut Vec<Step>, table: &str, raw_table: &str, column: &ColumnDefinition) -> Result<()> {
    let mut assertion = None;
    let id = column.name == "id";
    if id && column.nullable {
        return Err(fail("a SurrealDB record ID cannot be optional"));
    }
    let kind = match &column.kind {
        Type::Integer { .. } if id => "int".to_owned(),
        Type::Integer { size, unsigned, .. } => match (size, unsigned) {
            (IntegerSize::Tiny, false) => "i8",
            (IntegerSize::Tiny, true) => "u8",
            (IntegerSize::Small, false) => "i16",
            (IntegerSize::Small, true) => "u16",
            (IntegerSize::Medium, false) => {
                assertion = Some("$value >= -8388608 AND $value <= 8388607".into());
                "i32"
            }
            (IntegerSize::Medium, true) => {
                assertion = Some("$value <= 16777215".into());
                "u32"
            }
            (IntegerSize::Integer, false) => "i32",
            (IntegerSize::Integer, true) => "u32",
            (IntegerSize::Big, false) => "int",
            (IntegerSize::Big, true) => "u64",
        }
        .to_owned(),
        Type::Char(n) | Type::String(n) => {
            assertion = Some(format!("string::len($value) <= {n}"));
            "string".into()
        }
        Type::Text(_) | Type::IpAddress | Type::MacAddress => "string".into(),
        Type::Ulid => {
            assertion = Some("string::len($value) = 26".into());
            "string".into()
        }
        Type::Uuid => "uuid".into(),
        Type::Boolean => "bool".into(),
        Type::Float(bits) if *bits <= 24 => "f32".into(),
        Type::Float(_) | Type::Double => "float".into(),
        Type::Decimal { total, places } => {
            if total < places || *total == 0 || *total > 28 {
                return Err(fail(
                    "SurrealDB decimal precision must be between 1 and 28 and cover the requested scale",
                ));
            }
            let bound = format!("1{}dec", "0".repeat(usize::from(total - places)));
            assertion = Some(format!(
                "math::abs($value) < {bound} AND math::fixed($value, {places}) = $value"
            ));
            "decimal".into()
        }
        Type::Enum(variants) if !variants.is_empty() => {
            let items = variants.iter().map(|s| text(s)).collect::<Result<Vec<_>>>()?;
            assertion = Some(format!("$value INSIDE [{}]", items.join(", ")));
            "string".into()
        }
        Type::Enum(_) | Type::Set(_) => return Err(fail("unsupported SurrealDB enumeration or set")),
        Type::Json | Type::Jsonb => "object | array | string | number | bool | null".into(),
        Type::Date => "date".into(),
        Type::Time { time_zone: false, .. } => "time".into(),
        Type::Time { time_zone: true, .. } => return Err(fail("SurrealDB time fields have no time zone")),
        Type::DateTime { .. } => "timestamp".into(),
        Type::Timestamp { .. } => "datetime".into(),
        Type::Year => "u16".into(),
        Type::Binary { length, fixed } => {
            if let Some(n) = length {
                assertion = Some(format!("bytes::len($value) {} {n}", if *fixed { "=" } else { "<=" }));
            }
            "bytes".into()
        }
        Type::Geometry | Type::Geography => "geometry".into(),
        Type::Record {
            table: Some(target), ..
        } => format!("record<{}>", table_name(target)?),
        Type::Record { table: None, .. } => "record".into(),
        Type::Vector(n) if *n > 0 => format!("array<f32, {n}>"),
        Type::Vector(_) => return Err(fail("a SurrealDB vector requires a positive dimension")),
    };
    if id && !matches!(kind.as_str(), "int" | "string" | "uuid") {
        return Err(fail("SurrealDB record IDs must be integers, strings, or UUIDs"));
    }
    let kind = if column.nullable {
        format!("option<{kind}>")
    } else {
        kind
    };
    let mut sql = format!("DEFINE FIELD {} ON TABLE {table} TYPE {kind}", ident(&column.name));
    if matches!(column.kind, Type::Json | Type::Jsonb) {
        sql.push_str(" FLEXIBLE");
    }
    if is_auto_increment(column) {
        if !id || column.value.is_some() {
            return Err(fail(
                "SurrealDB auto-increment requires an id field without another default",
            ));
        }
        let sequence = format!("{raw_table}_id_seq");
        let start = i64::try_from(column.starting_value.unwrap_or(1))?;
        steps.push(Step::Sql(format!("DEFINE SEQUENCE {} START {start}", ident(&sequence))));
        let _ = write!(sql, " DEFAULT sequence::nextval({})", text(&sequence)?);
    } else {
        match &column.value {
            Some(ColumnValue::Default(expr)) => {
                let _ = write!(sql, " DEFAULT {}", expression(expr)?);
            }
            Some(ColumnValue::CurrentTimestamp) => sql.push_str(match column.kind {
                Type::Date => " DEFAULT <date>time::now()",
                Type::Time { .. } => " DEFAULT <time>time::now()",
                Type::DateTime { .. } => " DEFAULT <timestamp>time::now()",
                _ => " DEFAULT time::now()",
            }),
            Some(ColumnValue::Stored(expr)) => {
                let _ = write!(sql, " VALUE {}", expression(expr)?);
            }
            Some(ColumnValue::Virtual(_)) => return Err(fail("SurrealDB doesn't support virtual generated columns")),
            None => {}
        }
    }
    if let Some(assertion) = assertion {
        let assertion = if id {
            assertion.replace("$value", "record::id($value)")
        } else {
            assertion
        };
        sql.push_str(" ASSERT ");
        if column.nullable {
            sql.push_str("$value IS NONE OR ");
        }
        let _ = write!(sql, "({assertion})");
    }
    if let Type::Record {
        on_delete: Some(action),
        ..
    } = &column.kind
    {
        sql.push_str(" REFERENCE ON DELETE ");
        sql.push_str(match action {
            ReferenceAction::Cascade => "CASCADE",
            ReferenceAction::Reject => "REJECT",
            ReferenceAction::Unset if column.nullable => "UNSET",
            ReferenceAction::Unset => {
                return Err(fail(format!(
                    "`UNSET` needs a nullable record link, as on column `{}`",
                    column.name
                )));
            }
        });
    }
    if let Some(comment) = &column.comment {
        let _ = write!(sql, " COMMENT {}", text(comment)?);
    }
    steps.push(Step::Sql(sql));
    Ok(())
}

fn index(steps: &mut Vec<Step>, table: &str, b: &Blueprint, index: &IndexDefinition) -> Result<()> {
    if (index.algorithm.is_some() && index.kind != IndexKind::Vector)
        || index.lock.is_some()
        || ((index.language.is_some() || index.analyzer.is_some()) && index.kind != IndexKind::FullText)
        || (index.language.is_some() && index.analyzer.is_some())
    {
        return Err(fail(
            "SurrealDB index options require an explicit native index definition",
        ));
    }
    if index.columns.is_empty() {
        return Err(fail("an index requires at least one field"));
    }
    if matches!(index.kind, IndexKind::FullText | IndexKind::Vector) && index.columns.len() != 1 {
        return Err(fail("a SurrealDB full-text or vector index requires exactly one field"));
    }
    if index.kind == IndexKind::Primary && index.columns == ["id"] {
        return Ok(());
    }
    let name = index
        .name
        .clone()
        .unwrap_or_else(|| index_name(&b.table.name, &index.columns, index.kind.suffix()));
    let columns = index.columns.iter().map(|s| ident(s)).collect::<Vec<_>>().join(", ");
    let mut sql = format!("DEFINE INDEX {} ON TABLE {table} FIELDS {columns}", ident(&name));
    let kind = match index.kind {
        IndexKind::Primary | IndexKind::Unique => {
            sql.push_str(" UNIQUE");
            "UNIQUE"
        }
        IndexKind::Index => "",
        IndexKind::FullText => {
            let analyzer = if let Some(name) = &index.analyzer {
                if name.is_empty() {
                    return Err(fail("a SurrealDB analyzer needs a name"));
                }
                ident(name)
            } else if let Some(language) = &index.language {
                let stemmer = sql_name(language)?.to_ascii_lowercase();
                let name = ident(&format!("laravel_snowball_{stemmer}"));
                steps.push(Step::Sql(format!(
                    "DEFINE ANALYZER IF NOT EXISTS {name} TOKENIZERS class FILTERS lowercase, snowball({stemmer})"
                )));
                name
            } else {
                steps.push(Step::Sql(
                    "DEFINE ANALYZER IF NOT EXISTS laravel_default TOKENIZERS class FILTERS lowercase".into(),
                ));
                "laravel_default".to_owned()
            };
            let _ = write!(sql, " FULLTEXT ANALYZER {analyzer} BM25 HIGHLIGHTS");
            "FULLTEXT"
        }
        IndexKind::Vector => {
            let Some(Type::Vector(dim)) = b.columns.iter().find(|c| c.name == index.columns[0]).map(|c| &c.kind) else {
                return Err(fail(
                    "define the vector field and its index together to specify the dimension",
                ));
            };
            let algorithm = match index.algorithm.as_deref() {
                None => "HNSW",
                Some(name) if name.eq_ignore_ascii_case("hnsw") => "HNSW",
                Some(name) if name.eq_ignore_ascii_case("diskann") => "DISKANN",
                Some(_) => return Err(fail("SurrealDB vector indexes require HNSW or DiskANN")),
            };
            let _ = write!(sql, " {algorithm} DIMENSION {dim} DIST COSINE TYPE F32");
            algorithm
        }
        IndexKind::Spatial => return Err(fail("use a native SurrealDB index for spatial fields")),
    };
    if index.online {
        sql.push_str(" CONCURRENTLY");
        let build = IndexBuild {
            name,
            table: b.table.name.clone(),
            expected: Some((index.columns.clone(), kind)),
        };
        steps.push(Step::SurrealIndex { sql, build });
    } else {
        steps.push(Step::Sql(sql));
    }
    Ok(())
}
