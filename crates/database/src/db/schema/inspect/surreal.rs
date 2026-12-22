//! Read structured metadata from the same session as the schema operation.

use super::*;
use crate::error::fail;
use serde_json::Value as Json;

type LocationRef = &'static Location<'static>;

fn unqualified(table: &TableName) -> Result<()> {
    if table.schema.is_some() {
        return Err(fail("SurrealDB tables cannot be schema-qualified"));
    }
    Ok(())
}

async fn database(on: &mut On<'_>, at: LocationRef) -> Result<String> {
    on.query("RETURN session::db()".into())
        .at(at)
        .scalar::<String>()
        .await?
        .ok_or_else(|| fail("no SurrealDB database selected"))
}

async fn definitions(on: &mut On<'_>, section: &str, at: LocationRef) -> Result<Vec<Json>> {
    let row = on
        .query("INFO FOR DB STRUCTURE".into())
        .at(at)
        .select_one()
        .await?
        .ok_or_else(|| fail("expected SurrealDB database metadata"))?;
    Ok(serde_json::from_value(row.try_get(section)?)?)
}

async fn info(on: &mut On<'_>, table: &TableName, section: &str, at: LocationRef) -> Result<Vec<Json>> {
    unqualified(table)?;
    let row = on
        .query("INFO FOR TABLE $_p1 STRUCTURE".into())
        .bind(&table.name)
        .at(at)
        .select_one()
        .await?
        .ok_or_else(|| fail("expected SurrealDB table metadata"))?;
    Ok(serde_json::from_value(row.try_get(section)?)?)
}

fn name(def: &Json) -> Result<String> {
    def["name"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| fail("missing SurrealDB definition name"))
}

pub(super) async fn has_table(on: &mut On<'_>, table: &TableName, at: LocationRef) -> Result<bool> {
    unqualified(table)?;
    Ok(definitions(on, "tables", at)
        .await?
        .iter()
        .any(|d| d["name"] == table.name && d["view"].is_null()))
}

pub(super) async fn tables(on: &mut On<'_>, at: LocationRef) -> Result<Vec<Table>> {
    let schema = database(on, at).await?;
    definitions(on, "tables", at)
        .await?
        .iter()
        .filter(|d| d["view"].is_null())
        .map(|d| {
            Ok(Table {
                name: name(d)?,
                schema: schema.clone(),
                relation: d["kind"]["kind"] == "RELATION",
            })
        })
        .collect()
}

pub(super) async fn views(on: &mut On<'_>, requested: Option<&str>, at: LocationRef) -> Result<Vec<View>> {
    let schema = database(on, at).await?;
    if requested.is_some_and(|s| s != schema) {
        return Ok(Vec::new());
    }
    definitions(on, "tables", at)
        .await?
        .iter()
        .filter_map(|d| d["view"].as_str().map(|v| (d, v)))
        .map(|(d, v)| {
            Ok(View {
                name: name(d)?,
                schema: schema.clone(),
                definition: v.to_owned(),
            })
        })
        .collect()
}

pub(super) async fn columns(on: &mut On<'_>, table: &TableName, at: LocationRef) -> Result<Vec<Column>> {
    if !has_table(on, table, at).await? {
        return Ok(Vec::new());
    }
    let mut fields = Vec::new();
    for field in info(on, table, "fields", at).await? {
        let name = name(&field)?;
        let kind = field["kind"].as_str().unwrap_or("any");
        let default = field["default"].as_str().map(str::to_owned);
        fields.push(Column {
            auto_increment: default
                .as_ref()
                .is_some_and(|d| d.replace('`', "").starts_with("sequence::nextval(")),
            nullable: kind.split(" | ").any(|k| matches!(k, "none" | "null" | "any")),
            name,
            type_name: kind.to_owned(),
            default,
            comment: field["comment"].as_str().map(str::to_owned),
            reference_on_delete: field["reference"]["on_delete"].as_str().map(str::to_owned),
        });
    }
    if !fields.iter().any(|c| c.name == "id") {
        fields.insert(
            0,
            Column {
                name: "id".into(),
                type_name: format!("record<{}>", table.name),
                nullable: false,
                default: None,
                auto_increment: false,
                comment: None,
                reference_on_delete: None,
            },
        );
    }
    Ok(fields)
}

pub(super) async fn indexes(on: &mut On<'_>, table: &TableName, at: LocationRef) -> Result<Vec<Index>> {
    if !has_table(on, table, at).await? {
        return Ok(Vec::new());
    }
    let mut indexes = vec![Index {
        name: "primary".into(),
        columns: vec!["id".into()],
        unique: true,
        primary: true,
    }];
    for index in info(on, table, "indexes", at).await? {
        indexes.push(Index {
            name: name(&index)?,
            columns: serde_json::from_value(index["cols"].clone())?,
            unique: index["index"] == "UNIQUE",
            primary: false,
        });
    }
    indexes.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(indexes)
}

pub(super) async fn types(on: &mut On<'_>, at: LocationRef) -> Result<Vec<UserType>> {
    let schema = database(on, at).await?;
    definitions(on, "types", at)
        .await?
        .iter()
        .map(|definition| {
            let kind = if definition["labels"].is_array() {
                TypeKind::Enum
            } else if definition["kind"].as_str().is_some_and(|t| t.starts_with('{')) {
                TypeKind::Composite
            } else {
                TypeKind::Domain
            };
            Ok(UserType {
                name: name(definition)?,
                schema: schema.clone(),
                kind,
            })
        })
        .collect()
}
