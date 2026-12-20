//! Plan the entire change before executing any SurrealQL. Unsupported modifiers
//! must fail while planning, including modifiers on the last field or index.

use super::*;
use crate::db::identifier::push_quoted;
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

pub(super) fn plan(operation: &Operation) -> Result<Vec<Step>> {
    let mut steps = Vec::new();
    let blueprint = match operation {
        Operation::Create(b) => {
            let table = table_name(&b.table)?;
            let kind = if let Some((from, to)) = &b.options.relation {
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
            // DEFINE FIELD would otherwise create a schemaless table on a typo.
            steps.push(Step::Sql(format!(
                "IF (INFO FOR DB).tables[{}] IS NONE {{ THROW 'Cannot alter a missing table' }}",
                text(&b.table.name)?
            )));
            b
        }
        Operation::Drop { table, if_exists } => {
            let guard = if *if_exists { "IF EXISTS " } else { "" };
            let name = table_name(table)?;
            let sequence = format!("{}_id_seq", table.name);
            let arg = text(&sequence)?;
            // SurrealDB sequences outlive their tables. Clean up only the
            // conventionally named sequence used by this table's ID default.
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
                for name in &drop.columns {
                    if name == "id" {
                        return Err(fail("cannot remove a SurrealDB record ID"));
                    }
                    steps.push(Step::Sql(format!("REMOVE FIELD {} ON TABLE {table}", ident(name))));
                }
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
        Type::Record(target) => format!("record<{}>", table_name(target)?),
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
    if let Some(comment) = &column.comment {
        let _ = write!(sql, " COMMENT {}", text(comment)?);
    }
    steps.push(Step::Sql(sql));
    Ok(())
}

fn index(steps: &mut Vec<Step>, table: &str, b: &Blueprint, index: &IndexDefinition) -> Result<()> {
    if (index.algorithm.is_some() && index.kind != IndexKind::Vector)
        || index.lock.is_some()
        || index.language.is_some()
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
    match index.kind {
        IndexKind::Primary | IndexKind::Unique => sql.push_str(" UNIQUE"),
        IndexKind::Index => {}
        IndexKind::FullText => {
            steps.push(Step::Sql(
                "DEFINE ANALYZER IF NOT EXISTS laravel_default TOKENIZERS class FILTERS lowercase".into(),
            ));
            sql.push_str(" FULLTEXT ANALYZER laravel_default BM25 HIGHLIGHTS");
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
        }
        IndexKind::Spatial => return Err(fail("use a native SurrealDB index for spatial fields")),
    }
    if index.online {
        sql.push_str(" CONCURRENTLY");
        let build = crate::db::schema::surreal::IndexBuild {
            name,
            table: b.table.name.clone(),
            columns: index.columns.clone(),
            unique: matches!(index.kind, IndexKind::Primary | IndexKind::Unique),
        };
        steps.push(Step::SurrealIndex { sql, build });
    } else {
        steps.push(Step::Sql(sql));
    }
    Ok(())
}
