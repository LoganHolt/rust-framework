//! Compile the query builder's statements into SurrealQL and bindings. A record ID binds
//! as one value, including its table.

use super::*;
use crate::db::RecordId;
use crate::error::fail;

const DRIVER: Driver = Driver::SurrealDb;

pub(super) fn compile(statement: Statement<'_>) -> Result<Sql> {
    let mut bindings = Vec::new();
    let mut pending_vectors = Vec::new();
    let mut compiler = Surreal::new(&mut bindings, Some(&mut pending_vectors));
    match statement {
        Statement::Select(query) => compiler.select(query, false)?,
        Statement::RankFusion {
            text,
            semantic,
            limit,
            rank_constant,
        } => {
            // Keep both lists until we've broken ties at the limit by key...
            compiler
                .sql
                .push_str("SELECT id FROM (SELECT id, rrf_score FROM search::rrf([(");
            compiler.select(text, false)?;
            compiler.sql.push_str("), (");
            compiler.select(semantic, false)?;
            let _ = write!(
                compiler.sql,
                ")], {}, {rank_constant}) ORDER BY rrf_score DESC, id DESC LIMIT {limit})",
                limit.saturating_mul(2)
            );
        }
        Statement::Exists(query) => {
            compiler.sql.push_str("RETURN ");
            compiler.exists(query)?;
        }
        Statement::Insert {
            table,
            rows,
            conflict,
            returning,
        } => compiler.insert(table, rows, conflict, returning)?,
        Statement::Relate {
            from,
            edge,
            to,
            attributes,
        } => {
            compiler.sql.push_str("RELATE ");
            compiler.bind(from.into());
            compiler.sql.push_str("->(");
            compiler.bind(edge.into());
            compiler.sql.push_str(")->");
            compiler.bind(to.into());
            if !attributes.0.is_empty() {
                for (target, _) in &attributes.0 {
                    let Target::Column(column) = target else {
                        return Err(json_insert());
                    };
                    if matches!(assigned_name(column)?, "id" | "in" | "out") {
                        return Err(unsupported("changing the identity or endpoints of a relation"));
                    }
                }
                compiler.sql.push_str(" SET ");
                compiler.assignments(attributes, &[])?;
            }
            compiler.sql.push_str(" RETURN AFTER");
        }
        Statement::InsertSelect { .. } => return Err(unsupported("insert_using")),
        Statement::Update {
            query,
            values,
            returning,
        } => {
            single_table("update", query)?;
            compiler.write_table("UPDATE ", &query.from)?;
            compiler.sql.push_str(" SET ");
            compiler.assignments(values, &[])?;
            compiler.filter(&query.filter)?;
            if returning {
                compiler.sql.push_str(" RETURN ");
                compiler.returning(&query.columns);
            } else {
                compiler.sql.push_str(" RETURN VALUE 1");
            }
        }
        Statement::Delete { query, returning_ids } => {
            single_table("delete", query)?;
            compiler.write_table("DELETE ", &query.from)?;
            compiler.filter(&query.filter)?;
            compiler.sql.push_str(if returning_ids {
                " RETURN VALUE $before.id"
            } else {
                " RETURN VALUE 1"
            });
        }
        Statement::Truncate(source) => {
            compiler.write_table("DELETE ", source)?;
            compiler.sql.push_str(" RETURN NONE");
        }
    }
    Ok(Sql {
        text: compiler.sql,
        bindings,
        pending_vectors,
    })
}

pub(super) fn render(fragment: Fragment<'_>, parameters: &mut dyn Parameters) -> Result<String> {
    let mut compiler = Surreal::new(parameters, None);
    match fragment {
        Fragment::Expr(expr) => compiler.expr(expr)?,
        Fragment::Condition(condition) => compiler.condition(condition)?,
    }
    Ok(compiler.sql)
}

fn unsupported(operation: &str) -> crate::Error {
    fail(format!("the SurrealDB query builder doesn't support {operation}"))
}

#[derive(Default)]
struct Table {
    name: Option<String>,
    alias: Option<String>,
    endpoints: Option<(&'static str, &'static str)>,
}

impl Table {
    fn source(source: &Source) -> Result<Self> {
        match &source.0 {
            SourceKind::Table { name, alias } if name.schema.is_none() && !name.name.is_empty() => Ok(Self {
                name: Some(name.name.clone()),
                alias: alias.clone(),
                endpoints: None,
            }),
            SourceKind::Edge { table, from, to } => Ok(Self {
                name: Some((*table).to_owned()),
                alias: None,
                endpoints: Some((from, to)),
            }),
            SourceKind::Table { .. } => Err(unsupported("empty or schema-qualified table names")),
            SourceKind::Subquery { alias, .. } => Ok(Self {
                name: None,
                alias: Some(alias.clone()),
                endpoints: None,
            }),
            SourceKind::Union { .. } => Err(unsupported("unions")),
            SourceKind::Raw(_) => Ok(Self::default()),
        }
    }

    /// The table to bind a scalar key to when this column holds a record ID.
    fn record_table(&self, column: &str) -> Option<&str> {
        match column {
            "id" => self.name.as_deref(),
            "in" => self.endpoints.map(|(from, _)| from),
            "out" => self.endpoints.map(|(_, to)| to),
            _ => None,
        }
    }

    fn qualifier(&self) -> Option<&str> {
        self.alias.as_deref().or(self.name.as_deref())
    }
}

#[derive(Default)]
struct Scope {
    base: Table,
    joined: Vec<Table>,
    /// The `MATCHES` references in this select. Its scores can precede the matches in `WHERE`.
    matches: Vec<(ColumnRef, String)>,
}

impl Scope {
    fn new(source: &Source) -> Result<Self> {
        Ok(Self {
            base: Table::source(source)?,
            joined: Vec::new(),
            matches: Vec::new(),
        })
    }

    fn resolve(&self, qualifier: &str) -> Option<(&Table, String)> {
        if self.base.qualifier() == Some(qualifier) {
            Some((&self.base, String::new()))
        } else {
            self.joined
                .iter()
                .enumerate()
                .find(|(_, t)| t.qualifier() == Some(qualifier))
                .map(|(i, table)| (table, format!("__laravel_join_{i}.")))
        }
    }
}

struct Surreal<'a> {
    sql: String,
    parameters: &'a mut dyn Parameters,
    pending: Option<&'a mut Vec<PendingVector>>,
    count: usize,
    for_query: bool,
    scope: Scope,
    parents: Vec<Scope>,
}

impl<'a> Surreal<'a> {
    fn new(parameters: &'a mut dyn Parameters, pending: Option<&'a mut Vec<PendingVector>>) -> Self {
        Self {
            sql: String::new(),
            parameters,
            pending,
            count: 0,
            for_query: true,
            scope: Scope::default(),
            parents: Vec::new(),
        }
    }

    fn ident(&mut self, name: &str) {
        push_quoted(&mut self.sql, DRIVER, name);
    }

    fn bind(&mut self, value: Value<'static>) {
        self.parameters.write(DRIVER, &mut self.sql, value);
        self.count += 1;
    }

    fn separator(&mut self, index: usize) {
        if index > 0 {
            self.sql.push_str(", ");
        }
    }

    fn raw(&mut self, raw: &Raw) -> Result<()> {
        if raw.empty_list {
            return Err(fail("a `{...values}` list in `db::raw!` is empty"));
        }
        let start = self.sql.len();
        let offset = self.count;
        for part in &raw.parts {
            match part {
                RawPart::Sql(sql) => self.sql.push_str(sql.as_str()),
                RawPart::Value(value) => self.bind(value.clone()),
            }
        }
        let bound = if self.pending.is_some() { self.count - offset } else { 0 };
        if !crate::db::surrealql::valid_fragment(&self.sql[start..], offset, bound) {
            return Err(fail(
                "ambiguous SurrealQL capture or reserved $_p parameter in `db::raw!`",
            ));
        }
        Ok(())
    }

    fn resolve(&self, column: &ColumnRef) -> Result<(&Table, String)> {
        let [qualifier] = column.qualifiers.as_slice() else {
            if column.qualifiers.is_empty() {
                return Ok((&self.scope.base, String::new()));
            }
            return Err(unsupported("a schema-qualified column"));
        };
        if let Some(binding) = self.scope.resolve(qualifier) {
            return Ok(binding);
        }
        // An alias lets a self-relation refer to the outer table by its original name...
        if let Some((table, field)) = self.parents.last().and_then(|p| p.resolve(qualifier)) {
            return Ok((table, format!("$parent.{field}")));
        }
        Err(unsupported("a column outside this query or its immediate parent"))
    }

    fn column(&mut self, column: &ColumnRef) -> Result<()> {
        let (_, prefix) = self.resolve(column)?;
        self.sql.push_str(&prefix);
        match &column.name {
            ColumnName::Star if !prefix.is_empty() => return Err(unsupported("a joined or outer wildcard")),
            ColumnName::Star => self.sql.push('*'),
            ColumnName::Named(name) => self.ident(name),
        }
        Ok(())
    }

    fn key(&mut self, expr: &Expr) -> Result<()> {
        if is_id(expr) {
            self.sql.push_str("record::id(");
            self.expr(expr)?;
            self.sql.push(')');
            Ok(())
        } else {
            self.expr(expr)
        }
    }

    fn id_table(&self, expr: &Expr) -> Result<Option<String>> {
        if let ExprKind::Column(column) = &expr.0
            && let Some(name @ ("id" | "in" | "out")) = column.named()
        {
            return Ok(self.resolve(column)?.0.record_table(name).map(str::to_owned));
        }
        Ok(None)
    }

    fn path(&mut self, path: &JsonPath) -> Result<()> {
        self.column(&path.column)?;
        for key in &path.keys {
            match key {
                JsonKey::Key(name) => {
                    self.sql.push('.');
                    self.ident(name);
                }
                JsonKey::Index(index) => {
                    let _ = write!(self.sql, "[{index}]");
                }
            }
        }
        Ok(())
    }

    fn write_table(&mut self, prefix: &str, source: &Source) -> Result<()> {
        self.scope = Scope::new(source)?;
        let Some(name) = &self.scope.base.name else {
            return Err(unsupported("writes to a derived table"));
        };
        self.sql.push_str(prefix);
        push_quoted(&mut self.sql, DRIVER, name);
        Ok(())
    }

    fn exists(&mut self, query: &Select) -> Result<()> {
        let mut query = query.clone();
        query.limit = Some(query.limit.unwrap_or(1).min(1));
        self.sql.push_str("array::len((");
        self.select(&query, false)?;
        self.sql.push_str(")) > 0");
        Ok(())
    }

    fn select(&mut self, query: &Select, value: bool) -> Result<()> {
        let mut scope = Scope::new(&query.from)?;
        for join in &query.joins {
            if !matches!(join.kind, JoinKind::Inner(_)) || query.lock.is_some() || scope.base.name.is_none() {
                return Err(unsupported("outer, cross or locked joins"));
            }
            let table = Table::source(&join.source)?;
            let Some(name) = table.qualifier() else {
                return Err(unsupported("a raw join"));
            };
            if scope.resolve(name).is_some() {
                return Err(unsupported("an ambiguous join"));
            }
            scope.joined.push(table);
        }
        if value && query.columns.len() != 1 {
            return Err(unsupported("a subquery without exactly one selected field"));
        }
        self.parents.push(std::mem::replace(&mut self.scope, scope));
        if query.distinct {
            if query.lock.is_some() {
                return Err(unsupported("locking a distinct projection"));
            }
            self.sql.push_str("SELECT ");
            if value {
                self.sql.push_str("VALUE $this");
            } else if query.columns.is_empty() || query.columns.iter().any(|c| is_star(&c.expr)) {
                self.sql.push('*');
            } else {
                for (i, _) in query.columns.iter().enumerate() {
                    self.separator(i);
                    self.ident(
                        &output_name(query, i).ok_or_else(|| unsupported("a distinct expression without an alias"))?,
                    );
                }
            }
            self.sql.push_str(" FROM array::distinct((");
        }
        if !query.having.is_empty() {
            if value || query.lock.is_some() {
                return Err(unsupported("HAVING in a scalar or locked query"));
            }
            self.sql.push_str("SELECT * OMIT __laravel_having FROM (");
        }
        self.sql.push_str(if value { "SELECT VALUE " } else { "SELECT " });
        let mut aggregates = !query.having.is_empty();
        if query.columns.is_empty() {
            self.sql.push('*');
        }
        for (index, selection) in query.columns.iter().enumerate() {
            self.separator(index);
            aggregates |= matches!(selection.expr.0, ExprKind::Aggregate(..));
            self.expr(&selection.expr)?;
            let nested = if let ExprKind::Column(column) = &selection.expr.0 {
                !self.resolve(column)?.1.is_empty()
            } else {
                false
            };
            if !value
                && let Some(name) = output_name(query, index)
                && (nested || selection.alias.is_some() || selection.output_name() != Some(name.as_str()))
            {
                self.sql.push_str(" AS ");
                self.ident(&name);
            }
        }
        if !query.having.is_empty() {
            self.sql.push_str(", (");
            self.group(&query.having, " AND ")?;
            self.sql.push_str(") AS __laravel_having");
        }
        // `ORDER BY` needs field paths, so select computed terms and omit them from the result...
        let mut extra = Vec::new();
        if query.columns.is_empty() || query.columns.iter().any(|c| is_star(&c.expr)) {
            extra.extend((0..query.joins.len()).map(|i| format!("__laravel_join_{i}")));
        }
        if !value {
            // SurrealQL needs each grouping column in the select, even to count the groups...
            for (i, group) in query.group_by.iter().enumerate() {
                let name = format!("__laravel_group_{i}");
                self.sql.push_str(", ");
                self.expr(group)?;
                self.sql.push_str(" AS ");
                self.ident(&name);
                extra.push(name);
            }
        }
        for (i, order) in query.order_by.iter().enumerate() {
            if !matches!(order.expr.0, ExprKind::Column(_) | ExprKind::Json(_) | ExprKind::Random) {
                if value || query.distinct || aggregates {
                    return Err(unsupported("computed order on this projection"));
                }
                let name = format!("__laravel_order_{i}");
                if query.columns.iter().any(|c| c.output_name() == Some(&name)) {
                    return Err(fail(
                        "a projected field conflicts with an internal SurrealDB order alias",
                    ));
                }
                self.sql.push_str(", ");
                self.expr(&order.expr)?;
                // NONE sorts first in ascending order. Keep missing embeddings last in both directions...
                if matches!(order.expr.0, ExprKind::CosineDistance(..)) && order.direction == Direction::Asc {
                    self.sql.push_str(" ?? math::INFINITY");
                }
                self.sql.push_str(" AS ");
                self.ident(&name);
                extra.push(name);
            }
        }
        if !extra.is_empty() {
            self.sql.push_str(" OMIT ");
            for (i, name) in extra.iter().enumerate() {
                self.separator(i);
                self.ident(name);
            }
        }
        self.sql.push_str(" FROM ");
        match &query.from.0 {
            SourceKind::Table { name, .. } if !query.joins.is_empty() => self.joins(&name.name, query)?,
            SourceKind::Table { name, .. } => self.ident(&name.name),
            SourceKind::Edge { table, .. } if !query.joins.is_empty() => self.joins(table, query)?,
            SourceKind::Edge { table, .. } => self.ident(table),
            SourceKind::Subquery { query, .. } => {
                // SurrealDB 4.1.2 loses the row number if it pushes this filter into the subquery...
                if let Some(index) = query
                    .columns
                    .iter()
                    .position(|s| matches!(s.expr.0, ExprKind::RowNumber(..)))
                {
                    self.ranked(query, index)?;
                } else {
                    self.sql.push('(');
                    self.select(query, false)?;
                    self.sql.push(')');
                }
            }
            SourceKind::Raw(raw) => self.raw(raw)?,
            SourceKind::Union { .. } => return Err(unsupported("unions")),
        }
        if !query.joins.is_empty() {
            self.sql.push_str(" WHERE ");
            for i in 0..query.joins.len() {
                if i > 0 {
                    self.sql.push_str(" AND ");
                }
                let _ = write!(self.sql, "type::is_object(__laravel_join_{i})");
            }
            if !query.filter.is_empty() {
                self.sql.push_str(" AND ");
                self.group(&query.filter, " AND ")?;
            }
        } else {
            self.filter(&query.filter)?;
        }
        if !query.group_by.is_empty() {
            self.sql.push_str(" GROUP BY ");
            for (i, expr) in query.group_by.iter().enumerate() {
                self.separator(i);
                if matches!(expr.0, ExprKind::Column(_) | ExprKind::Json(_)) {
                    self.expr(expr)?;
                } else if value {
                    return Err(unsupported("a computed group in a scalar projection"));
                } else {
                    self.ident(&format!("__laravel_group_{i}"));
                }
            }
        } else if aggregates {
            self.sql.push_str(" GROUP ALL");
        }
        if !query.having.is_empty() {
            self.sql.push_str(") WHERE __laravel_having");
        }
        if query.distinct {
            self.sql.push_str("))");
        }
        if !query.order_by.is_empty() {
            self.sql.push_str(" ORDER BY ");
            for (i, order) in query.order_by.iter().enumerate() {
                self.separator(i);
                match &order.expr.0 {
                    ExprKind::Random if query.order_by.len() == 1 => {
                        self.sql.push_str("rand()");
                        continue;
                    }
                    ExprKind::Random => return Err(unsupported("random order with additional terms")),
                    ExprKind::Column(_) | ExprKind::Json(_) => self.expr(&order.expr)?,
                    _ => self.ident(&format!("__laravel_order_{i}")),
                }
                self.sql.push_str(match order.direction {
                    Direction::Asc => " ASC",
                    Direction::Desc => " DESC",
                });
            }
        }
        if let Some(n) = query.limit {
            let _ = write!(self.sql, " LIMIT {n}");
        }
        if let Some(n) = query.offset {
            let _ = write!(self.sql, " START AT {n}");
        }
        if let Some(lock) = &query.lock {
            match (lock.strength, lock.wait) {
                (Strength::Update, Wait::Block) => self.sql.push_str(" FOR UPDATE"),
                (Strength::Share, _) => return Err(unsupported("FOR SHARE")),
                (_, Wait::Fail) => return Err(unsupported("NOWAIT")),
                (_, Wait::SkipLocked) => return Err(unsupported("SKIP LOCKED")),
            }
        }
        self.scope = self.parents.pop().expect("enclosing scope");
        Ok(())
    }

    /// SPLIT keeps every matching pivot, including duplicates. Its empty
    /// array for an unmatched row is removed by the outer query. Evaluate
    /// derived tables (such as an of-many aggregate) once per statement.
    fn joins(&mut self, base: &str, query: &Select) -> Result<()> {
        self.sql.push_str("{ ");
        for (i, join) in query.joins.iter().enumerate() {
            let JoinKind::Inner(on) = &join.kind else {
                unreachable!()
            };
            let source = match &join.source.0 {
                SourceKind::Table { name, .. } => crate::db::identifier::quote(DRIVER, &name.name),
                SourceKind::Edge { table, .. } => crate::db::identifier::quote(DRIVER, table),
                SourceKind::Subquery { query, .. } => {
                    let _ = write!(self.sql, "LET $_right_{i} = (");
                    self.select(query, false)?;
                    self.sql.push_str("); ");
                    format!("$_right_{i}")
                }
                _ => return Err(unsupported("this join source")),
            };
            if i + 1 < query.joins.len() {
                let _ = write!(self.sql, "LET $_left_{i} = ");
            }
            let _ = write!(self.sql, "(SELECT *, (SELECT * FROM {source} WHERE ");
            let scope = Scope::new(&join.source)?;
            self.parents.push(std::mem::replace(&mut self.scope, scope));
            self.condition(on)?;
            self.scope = self.parents.pop().expect("join source");
            let _ = write!(self.sql, ") AS __laravel_join_{i} FROM ");
            if i == 0 {
                self.ident(base);
            } else {
                let _ = write!(self.sql, "$_left_{}", i - 1);
            }
            let _ = write!(self.sql, " SPLIT ON __laravel_join_{i})");
            if i + 1 < query.joins.len() {
                self.sql.push_str("; ");
            }
        }
        self.sql.push_str(" }");
        Ok(())
    }

    /// Eager-loading limits and one-of-many relations use a single partitioned
    /// row number. Sort once, then number each parent's matching rows. Preserve
    /// the input position because array::group removes identical values.
    fn ranked(&mut self, query: &Select, index: usize) -> Result<()> {
        let mut rows = query.clone();
        let selection = rows.columns.remove(index);
        let ExprKind::RowNumber(partition, order) = selection.expr.0 else {
            unreachable!()
        };
        let ([key], Some(alias)) = (partition.as_slice(), selection.alias) else {
            return Err(unsupported("this row-number partition"));
        };
        if !rows.order_by.is_empty()
            || rows.distinct
            || !rows.group_by.is_empty()
            || rows.limit.is_some()
            || rows.offset.is_some()
            || rows.lock.is_some()
        {
            return Err(unsupported("additional clauses on a row-number projection"));
        }
        rows.order_by = order;
        rows.columns.push(key.clone().alias("__laravel_partition"));
        self.sql.push_str("{ LET $_rows = (");
        self.select(&rows, false)?;
        self.sql.push_str(
            "); LET $_groups = (SELECT bucket, array::group(item) AS items FROM \
            array::map($_rows, |$row, $i| { bucket: $row.__laravel_partition, item: { position: $i, row: $row } }) \
            GROUP BY bucket); array::flatten((SELECT VALUE array::map(items, \
            |$entry, $i| object::extend(object::remove($entry.row, '__laravel_partition'), { ",
        );
        self.ident(&alias);
        self.sql.push_str(": $i + 1 })) FROM $_groups)) }");
        Ok(())
    }

    fn expr(&mut self, expr: &Expr) -> Result<()> {
        match &expr.0 {
            ExprKind::Column(column) => self.column(column)?,
            ExprKind::Json(path) => self.path(path)?,
            ExprKind::Value(value) => self.bind(value.clone()),
            ExprKind::Excluded(column) => {
                self.sql.push_str("$input.");
                self.ident(column);
            }
            ExprKind::Binary(left, op, right) => {
                self.sql.push('(');
                self.key(left)?;
                self.sql.push_str(match op {
                    Arithmetic::Add => " + ",
                    Arithmetic::Subtract => " - ",
                    Arithmetic::Multiply => " * ",
                    Arithmetic::Divide => " / ",
                    Arithmetic::Remainder => " % ",
                });
                self.key(right)?;
                self.sql.push(')');
            }
            ExprKind::Function(f, expr) => {
                self.sql.push_str("(IF ");
                self.present(expr)?;
                self.sql.push_str(" { ");
                self.sql.push_str(match f {
                    Function::Date => "<date>(",
                    Function::Time => "<time>(",
                    Function::Year => "time::year(",
                    Function::Month => "time::month(",
                    Function::Day => "time::day(",
                });
                self.expr(expr)?;
                self.sql.push_str(") })");
            }
            ExprKind::Aggregate(kind, inner) => self.aggregate(*kind, inner)?,
            ExprKind::Subquery(query) => {
                self.sql.push('(');
                self.select(query, true)?;
                self.sql.push_str(")[0]");
            }
            ExprKind::Condition(condition) => self.condition(condition)?,
            ExprKind::JsonLength(inner) => {
                self.sql.push_str("(IF type::is_array(");
                self.expr(inner)?;
                self.sql.push_str(") { array::len(");
                self.expr(inner)?;
                self.sql.push_str(") })");
            }
            ExprKind::Relevance(search) => self.search(search, true)?,
            ExprKind::Null => self.sql.push_str("NONE"),
            ExprKind::Vector(v) => self.bind(Value::Vector(Some(v.to_vec().into()))),
            ExprKind::TextVector(text) => {
                let index = self.count;
                self.bind(Value::Vector(None));
                let pending = self
                    .pending
                    .as_deref_mut()
                    .ok_or_else(|| unsupported("text vectors in DDL"))?;
                pending.push(PendingVector {
                    index,
                    text: Arc::clone(text),
                    for_query: self.for_query,
                });
            }
            ExprKind::CosineDistance(left, right) => {
                let old = std::mem::replace(&mut self.for_query, true);
                // A row waiting for its embedding would pass a null to the distance function...
                self.sql.push_str("(IF ");
                self.present(left)?;
                self.sql.push_str(" { vector::distance::cosine(");
                self.expr(left)?;
                self.sql.push_str(", ");
                self.expr(right)?;
                self.sql.push_str(") })");
                self.for_query = old;
            }
            ExprKind::Random => self.sql.push_str("rand()"),
            ExprKind::Sequence(conditions) => {
                for (i, condition) in conditions.iter().enumerate() {
                    self.sql.push_str("IF ");
                    self.condition(condition)?;
                    let _ = write!(self.sql, " {{ {i} }} ELSE ");
                }
                let _ = write!(self.sql, "{{ {} }}", conditions.len());
            }
            ExprKind::RowNumber(..) => return Err(unsupported("window functions")),
            ExprKind::Raw(raw) => self.raw(raw)?,
        }
        Ok(())
    }

    fn present(&mut self, expr: &Expr) -> Result<()> {
        self.expr(expr)?;
        self.sql.push_str(" IS NOT NONE AND ");
        self.expr(expr)?;
        self.sql.push_str(" IS NOT NULL");
        Ok(())
    }

    fn aggregate(&mut self, kind: Aggregate, expr: &Expr) -> Result<()> {
        match kind {
            Aggregate::Count if is_star(expr) => self.sql.push_str("count()"),
            Aggregate::Count => {
                // `count(field)` skips zero and false too...
                self.sql.push_str("count(");
                self.present(expr)?;
                self.sql.push(')');
            }
            Aggregate::CountDistinct => {
                self.sql.push_str("array::len(array::distinct(");
                self.expr(expr)?;
                self.sql.push_str(")) - IF count(");
                self.expr(expr)?;
                self.sql.push_str(" IS NONE) > 0 { 1 } ELSE { 0 } - IF count(");
                self.expr(expr)?;
                self.sql.push_str(" IS NULL) > 0 { 1 } ELSE { 0 }");
            }
            Aggregate::Avg | Aggregate::Sum => {
                self.sql.push_str("IF count(");
                self.present(expr)?;
                self.sql.push_str(") = 0 THEN NONE ELSE ");
                self.sql.push_str(if matches!(kind, Aggregate::Avg) {
                    "math::mean("
                } else {
                    "math::sum("
                });
                self.key(expr)?;
                self.sql.push_str(") END");
            }
            Aggregate::Min | Aggregate::Max => {
                self.sql.push_str(if matches!(kind, Aggregate::Min) {
                    "array::min("
                } else {
                    "array::max("
                });
                self.expr(expr)?;
                self.sql.push(')');
            }
        }
        Ok(())
    }

    fn filter(&mut self, conditions: &[Condition]) -> Result<()> {
        if !conditions.is_empty() {
            self.sql.push_str(" WHERE ");
            self.group(conditions, " AND ")?;
        }
        Ok(())
    }

    fn group(&mut self, group: &[Condition], op: &str) -> Result<()> {
        self.predicates(group, op, false)
    }

    fn predicates(&mut self, group: &[Condition], op: &str, negated: bool) -> Result<()> {
        if group.is_empty() {
            self.sql.push_str(if op == " AND " { "true" } else { "false" });
        }
        for (i, item) in group.iter().enumerate() {
            if i > 0 {
                self.sql.push_str(op);
            }
            self.predicate(item, negated)?;
        }
        Ok(())
    }

    fn condition(&mut self, condition: &Condition) -> Result<()> {
        self.predicate(condition, false)
    }

    /// Negate the comparison itself. Negating the check for a missing value as well would
    /// let a missing date match `!col("due_at").is_past()`.
    fn predicate(&mut self, condition: &Condition, negated: bool) -> Result<()> {
        self.sql.push('(');
        match &condition.0 {
            ConditionKind::All(items) => self.predicates(items, if negated { " OR " } else { " AND " }, negated)?,
            ConditionKind::Any(items) => self.predicates(items, if negated { " AND " } else { " OR " }, negated)?,
            ConditionKind::Typed(inner, _) => self.predicate(inner, negated)?,
            ConditionKind::Not(inner) => self.predicate(inner, !negated)?,
            ConditionKind::Compare(a, op, b) => self.compare(a, operator(*op, negated), b)?,
            ConditionKind::CompareRow(pairs, op) => self.compare_row(pairs, operator(*op, negated))?,
            ConditionKind::Null(expr) => {
                if negated {
                    self.present(expr)?;
                } else {
                    self.missing(expr)?;
                }
            }
            ConditionKind::Distinct(a, b) => {
                // `IS NOT DISTINCT FROM` treats two missing values as equal...
                if !negated {
                    self.sql.push('!');
                }
                self.sql.push('(');
                self.comparison(a, Operator::Eq, b)?;
                self.sql.push_str(" OR (");
                self.missing(a)?;
                self.sql.push_str(" AND ");
                self.missing(b)?;
                self.sql.push_str("))");
            }
            ConditionKind::Between(expr, a, b) => {
                self.compare(expr, operator(Operator::Ge, negated), a)?;
                self.sql.push_str(if negated { " OR " } else { " AND " });
                self.compare(expr, operator(Operator::Le, negated), b)?;
            }
            ConditionKind::In(expr, list) => self.membership(expr, list, negated)?,
            ConditionKind::Like(expr, pattern, escape, case) => {
                let ExprKind::Value(Value::Text(Some(pattern))) = &pattern.0 else {
                    return Err(unsupported("LIKE with a non-literal pattern"));
                };
                self.present(expr)?;
                self.sql.push_str(" AND ");
                if negated {
                    self.sql.push('!');
                }
                self.sql.push_str("string::matches(");
                self.expr(expr)?;
                self.sql.push_str(", ");
                self.bind(like(pattern, *escape, *case).into());
                self.sql.push(')');
            }
            kind => {
                if negated {
                    self.sql.push_str("!(");
                }
                match kind {
                    ConditionKind::Exists(query) => self.exists(query)?,
                    ConditionKind::JsonContains(expr, item) => {
                        self.sql.push_str("({ LET $__json_0 = ");
                        self.expr(expr)?;
                        self.sql.push_str("; ");
                        self.contains(&item.to_json_value()?, 0)?;
                        self.sql.push_str(" })");
                    }
                    ConditionKind::JsonHasKey(expr) => {
                        self.expr(expr)?;
                        self.sql.push_str(" IS NOT NONE");
                    }
                    ConditionKind::Search(search) => self.search(search, false)?,
                    ConditionKind::Expr(expr) => self.expr(expr)?,
                    _ => unreachable!(),
                }
                if negated {
                    self.sql.push(')');
                }
            }
        }
        self.sql.push(')');
        Ok(())
    }

    fn missing(&mut self, expr: &Expr) -> Result<()> {
        self.sql.push('(');
        self.expr(expr)?;
        self.sql.push_str(" IS NONE OR ");
        self.expr(expr)?;
        self.sql.push_str(" IS NULL)");
        Ok(())
    }

    fn membership(&mut self, expr: &Expr, list: &List, negated: bool) -> Result<()> {
        if negated && matches!(list, List::Items(items) if items.iter().any(Expr::is_null_value)) {
            self.sql.push_str("false");
            return Ok(());
        }
        if negated && !is_id(expr) {
            self.present(expr)?;
            self.sql.push_str(" AND ");
        }
        self.expr(expr)?;
        self.sql.push_str(if negated { " NOT IN " } else { " INSIDE " });
        match list {
            List::Items(items) => {
                self.sql.push('[');
                let table = self.id_table(expr)?;
                for (i, item) in items.iter().enumerate() {
                    self.separator(i);
                    self.operand(table.as_deref(), item)?;
                }
                self.sql.push(']');
            }
            List::Subquery(query) => {
                // Turn scalar keys into record IDs, keeping each native link's own table...
                let table = self
                    .id_table(expr)?
                    .filter(|_| !query.columns.first().is_some_and(|c| is_id(&c.expr)));
                if table.is_some() {
                    self.sql.push_str("array::map(");
                }
                self.sql.push('(');
                self.select(query, true)?;
                self.sql.push(')');
                if let Some(table) = table {
                    self.sql.push_str(", |$_key| IF type::is_record($_key) OR $_key IS NONE OR $_key IS NULL { $_key } ELSE { type::record(");
                    self.bind(table.into());
                    self.sql.push_str(", $_key) })");
                }
            }
        }
        Ok(())
    }

    /// Compare a subset of an object's keys. Binding the names keeps dots, quotes and
    /// brackets in a key from becoming part of the query.
    fn contains(&mut self, item: &serde_json::Value, depth: usize) -> Result<()> {
        if depth > 32 {
            return Err(unsupported("JSON containment deeper than 32 levels"));
        }
        let value = format!("$__json_{depth}");
        let child = depth + 1;
        match item {
            serde_json::Value::Object(object) => {
                let _ = write!(self.sql, "type::is_object({value})");
                for (name, needle) in object {
                    let _ = write!(self.sql, " AND ({{ LET $__json_{child} = {value}[");
                    self.bind(name.clone().into());
                    self.sql.push_str("]; ");
                    self.contains(needle, child)?;
                    self.sql.push_str(" })");
                }
            }
            serde_json::Value::Array(items) => {
                let _ = write!(self.sql, "type::is_array({value})");
                if items.iter().any(|v| v.is_object() || v.is_array()) {
                    for needle in items {
                        let _ = write!(self.sql, " AND array::some({value}, |$__json_{child}| ");
                        self.contains(needle, child)?;
                        self.sql.push(')');
                    }
                } else if !items.is_empty() {
                    let _ = write!(self.sql, " AND {value} CONTAINSALL ");
                    self.bind(Value::json(item.clone()));
                }
            }
            _ => {
                let _ = write!(self.sql, "({{ LET $__needle = ");
                self.bind(Value::json(item.clone()));
                let _ = write!(
                    self.sql,
                    "; IF type::is_array({value}) {{ {value} CONTAINS $__needle }} ELSE {{ ({value} = $__needle) }} }})"
                );
            }
        }
        Ok(())
    }

    fn search(&mut self, search: &Search, relevance: bool) -> Result<()> {
        if search.language.is_some() || !matches!(search.mode, SearchMode::Natural) || search.columns.is_empty() {
            return Err(unsupported("this full-text mode or a query-time analyzer override"));
        }
        self.sql.push('(');
        for (i, column) in search.columns.iter().enumerate() {
            let ExprKind::Column(field) = &column.0 else {
                return Err(unsupported("a computed full-text field"));
            };
            let reference = self
                .scope
                .matches
                .iter()
                .position(|(name, terms)| name == field && *terms == search.terms)
                .unwrap_or_else(|| {
                    self.scope.matches.push((field.clone(), search.terms.clone()));
                    self.scope.matches.len() - 1
                });
            let reference = u8::try_from(reference).map_err(|_| unsupported("more than 256 full-text matches"))?;
            if relevance {
                if i > 0 {
                    self.sql.push_str(" + ");
                }
                let _ = write!(self.sql, "(search::score({reference}) ?? 0)");
            } else {
                if i > 0 {
                    self.sql.push_str(" OR ");
                }
                self.expr(column)?;
                let _ = write!(self.sql, " @{reference}@ ");
                self.bind(search.terms.clone().into());
            }
        }
        self.sql.push(')');
        Ok(())
    }

    fn compare(&mut self, left: &Expr, op: Operator, right: &Expr) -> Result<()> {
        if left.is_null_value() || right.is_null_value() {
            self.sql.push_str("false");
            return Ok(());
        }
        // `NONE` sorts before a range's lower bound and satisfies `!=`...
        if !matches!(op, Operator::Eq) || !(left.is_value() || right.is_value()) {
            for expr in [left, right] {
                if expr.is_value() || is_id(expr) {
                    continue;
                }
                if let ExprKind::CosineDistance(column, _) = &expr.0 {
                    self.present(column)?;
                } else {
                    self.present(expr)?;
                }
                self.sql.push_str(" AND ");
            }
        }
        self.comparison(left, op, right)
    }

    fn comparison(&mut self, left: &Expr, op: Operator, right: &Expr) -> Result<()> {
        if matches!(left.0, ExprKind::Column(_)) && matches!(right.0, ExprKind::Column(_)) {
            if is_id(left) != is_id(right) && matches!(op, Operator::Eq | Operator::Ne) {
                // A foreign key may hold the full record ID or just its key...
                let (id, other) = if is_id(left) { (left, right) } else { (right, left) };
                self.expr(other)?;
                self.sql.push_str(if matches!(op, Operator::Eq) {
                    " IN ["
                } else {
                    " NOT IN ["
                });
                self.expr(id)?;
                self.sql.push_str(", ");
                self.key(id)?;
                self.sql.push(']');
                return Ok(());
            }
            if is_id(left) || is_id(right) {
                self.key(left)?;
                self.sql.push_str(if matches!(op, Operator::Ne) {
                    " != "
                } else {
                    operator_sql(op)
                });
                return self.key(right);
            }
        }
        self.operand(self.id_table(right)?.as_deref(), left)?;
        self.sql.push_str(if matches!(op, Operator::Ne) {
            " != "
        } else {
            operator_sql(op)
        });
        self.operand(self.id_table(left)?.as_deref(), right)
    }

    fn compare_row(&mut self, pairs: &[(Expr, Expr)], op: Operator) -> Result<()> {
        match pairs {
            [] => self.sql.push_str("true"),
            [(a, b)] => self.compare(a, op, b)?,
            [(a, b), rest @ ..] => {
                let strict = match op {
                    Operator::Le => Operator::Lt,
                    Operator::Ge => Operator::Gt,
                    other => other,
                };
                self.sql.push('(');
                self.compare(a, strict, b)?;
                self.sql.push_str(" OR (");
                self.compare(a, Operator::Eq, b)?;
                self.sql.push_str(" AND ");
                self.compare_row(rest, op)?;
                self.sql.push_str("))");
            }
        }
        Ok(())
    }

    fn operand(&mut self, table: Option<&str>, expr: &Expr) -> Result<()> {
        let (Some(table), ExprKind::Value(value)) = (table, &expr.0) else {
            return self.expr(expr);
        };
        let id = match value {
            Value::SmallInteger(Some(n)) => RecordId::new(table, i64::from(*n)),
            Value::Integer(Some(n)) => RecordId::new(table, *n),
            Value::BigInteger(Some(n)) => RecordId::new(table, *n),
            Value::UnsignedInteger(Some(n)) => RecordId::new(
                table,
                i64::try_from(*n).map_err(|_| fail("SurrealDB numeric record IDs must fit in i64"))?,
            ),
            Value::Uuid(Some(uuid)) => RecordId::new(table, *uuid),
            Value::Ulid(Some(ulid)) => RecordId::new(table, *ulid),
            Value::Text(Some(text)) => RecordId::new(table, text.as_ref()),
            Value::RecordId(Some(id)) if id.table() == table => (**id).clone(),
            Value::RecordId(Some(_)) => return Err(fail("record ID belongs to a different table")),
            _ if value.is_null() => return self.expr(expr),
            _ => return Err(unsupported("this record ID type")),
        };
        self.bind(id.into());
        Ok(())
    }

    fn assignments(&mut self, values: &Values, unique_by: &[Expr]) -> Result<()> {
        if values.0.is_empty() {
            return Err(fail("an update requires at least one assignment"));
        }
        self.for_query = false;
        for (index, (target, expr)) in values.0.iter().enumerate() {
            self.separator(index);
            let field = match target {
                Target::Column(column) => {
                    let name = assigned_name(column)?;
                    if self.scope.base.record_table(name).is_some() {
                        return Err(unsupported("changing a record's identity or an edge's endpoints"));
                    }
                    self.column(column)?;
                    Some(name)
                }
                Target::Json(path) => {
                    self.path(path)?;
                    None
                }
            };
            if unique_by.is_empty()
                && let ExprKind::Binary(left, op @ (Arithmetic::Add | Arithmetic::Subtract), right) = &expr.0
                && let ExprKind::Column(column) = &left.0
                && field.is_some()
                && column.named() == field
                && matches!(
                    right.0,
                    ExprKind::Value(
                        Value::Integer(_)
                            | Value::BigInteger(_)
                            | Value::SmallInteger(_)
                            | Value::UnsignedInteger(_)
                            | Value::Real(_)
                            | Value::Double(_)
                            | Value::Decimal(_)
                    )
                )
            {
                self.sql
                    .push_str(if matches!(op, Arithmetic::Add) { " += " } else { " -= " });
                self.expr(right)?;
                continue;
            }
            self.sql.push_str(" = ");
            // `ON DUPLICATE KEY` can match any unique index, so check the requested key...
            // before the first assignment changes the record...
            if index == 0 && !unique_by.is_empty() {
                self.sql.push_str("IF ");
                for (i, key) in unique_by.iter().enumerate() {
                    let ExprKind::Column(column) = &key.0 else {
                        return Err(unsupported("a computed upsert key"));
                    };
                    let name = assigned_name(column)?;
                    if i > 0 {
                        self.sql.push_str(" AND ");
                    }
                    self.column(column)?;
                    self.sql.push_str(" = $input.");
                    self.ident(name);
                }
                self.sql.push_str(" { ");
                self.expr(expr)?;
                self.sql
                    .push_str(" } ELSE { THROW 'SurrealDB upsert conflict outside the requested key' }");
            } else {
                self.expr(expr)?;
            }
        }
        self.for_query = true;
        Ok(())
    }

    fn insert(
        &mut self,
        source: &Source,
        rows: &[Values],
        conflict: Conflict<'_>,
        returning: Returning<'_>,
    ) -> Result<()> {
        let prefix = match (&source.0, &conflict) {
            (SourceKind::Edge { .. }, Conflict::Fail) => "INSERT RELATION INTO ",
            (SourceKind::Edge { .. }, _) => return Err(unsupported("upserts on relation tables")),
            (_, Conflict::Ignore) => "INSERT IGNORE INTO ",
            _ => "INSERT INTO ",
        };
        self.write_table(prefix, source)?;
        self.sql.push_str(" [");
        self.for_query = false;
        for (i, row) in rows.iter().enumerate() {
            if row.0.len() != rows[0].0.len()
                || row
                    .0
                    .iter()
                    .any(|(key, _)| !rows[0].0.iter().any(|(first, _)| first == key))
            {
                return Err(different_columns(i));
            }
            self.separator(i);
            self.sql.push('{');
            for (j, (target, value)) in row.0.iter().enumerate() {
                let Target::Column(column) = target else {
                    return Err(json_insert());
                };
                let name = assigned_name(column)?;
                self.separator(j);
                self.ident(name);
                self.sql.push_str(": ");
                let table = self.scope.base.record_table(name).map(str::to_owned);
                self.operand(table.as_deref(), value)?;
            }
            self.sql.push('}');
        }
        self.sql.push(']');
        self.for_query = true;
        if let Conflict::Update { unique_by, updates } = conflict {
            if unique_by.is_empty() {
                return Err(unsupported("an upsert without a unique key"));
            }
            self.sql.push_str(" ON DUPLICATE KEY UPDATE ");
            self.assignments(updates, unique_by)?;
        }
        self.sql.push_str(" RETURN ");
        match returning {
            Returning::Nothing => self.sql.push_str("VALUE 1"),
            Returning::Id(name) => {
                self.sql.push_str("VALUE ");
                self.ident(name);
            }
            Returning::Row(columns) => self.returning(columns),
        }
        Ok(())
    }

    fn returning(&mut self, columns: &[Selection]) {
        match returned_names(columns) {
            Some(names) => {
                for (i, name) in names.iter().enumerate() {
                    self.separator(i);
                    self.ident(name);
                }
            }
            None => self.sql.push_str("AFTER"),
        }
    }
}

fn operator(op: Operator, negated: bool) -> Operator {
    if !negated {
        return op;
    }
    match op {
        Operator::Eq => Operator::Ne,
        Operator::Ne => Operator::Eq,
        Operator::Le => Operator::Gt,
        Operator::Lt => Operator::Ge,
        Operator::Ge => Operator::Lt,
        Operator::Gt => Operator::Le,
    }
}

/// SurrealDB returns objects. Preserve both columns of a positional
/// projection such as `orders.id, peer.id` instead of overwriting one.
fn output_name(query: &Select, index: usize) -> Option<String> {
    if query.columns[index].alias.is_none() && matches!(query.columns[index].expr.0, ExprKind::Json(_)) {
        return Some(format!("__laravel_column_{index}"));
    }
    let name = query.columns[index].output_name()?;
    if query.columns[..index].iter().any(|c| c.output_name() == Some(name)) {
        Some(format!("__laravel_column_{index}"))
    } else {
        Some(name.to_owned())
    }
}

fn is_id(expr: &Expr) -> bool {
    matches!(&expr.0, ExprKind::Column(column) if column.named() == Some("id"))
}

fn is_star(expr: &Expr) -> bool {
    matches!(
        &expr.0,
        ExprKind::Column(ColumnRef {
            name: ColumnName::Star,
            ..
        })
    )
}

/// Translate only the two LIKE wildcards. Bind the anchored regex as data.
fn like(pattern: &str, escape: Escape, case: Case) -> String {
    let mut out = if matches!(case, Case::Sensitive) {
        "(?s)^"
    } else {
        "(?is)^"
    }
    .to_owned();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '%' => out.push_str(".*"),
            '_' => out.push('.'),
            '\\' if matches!(escape, Escape::Backslash | Escape::Driver) => {
                out.push_str(&regex::escape(&chars.next().unwrap_or('\\').to_string()));
            }
            c => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out.push('$');
    out
}
