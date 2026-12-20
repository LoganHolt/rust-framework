# Database: Schema Builder

- [Introduction](#introduction)
- [Tables](#tables)
    - [Creating tables](#creating-tables)
    - [Changing tables](#changing-tables)
    - [Renaming and dropping tables](#renaming-and-dropping-tables)
    - [Table options](#table-options)
- [Columns](#columns)
    - [Column types](#column-types)
    - [Column modifiers](#column-modifiers)
    - [Defaults](#defaults)
    - [Generated columns](#generated-columns)
    - [Changing columns](#changing-columns)
    - [Renaming and dropping columns](#renaming-and-dropping-columns)
- [Indexes](#indexes)
    - [Creating indexes](#creating-indexes)
    - [Renaming and dropping indexes](#renaming-and-dropping-indexes)
- [Foreign keys](#foreign-keys)
    - [Turning foreign key checks off](#turning-foreign-key-checks-off)
- [SurrealDB records and relations](#surrealdb-records)
- [Check constraints](#check-constraints)
- [Vector columns](#vector-columns)
- [Changing large tables](#changing-large-tables)
- [Inspecting the schema](#inspecting-the-schema)

<a name="introduction"></a>
## Introduction

Every database engine uses slightly different DDL syntax for `CREATE TABLE` and `ALTER TABLE`, so raw schema SQL written for PostgreSQL may fail against the SQLite database used in local tests. Laravel's schema builder lets you define tables, columns, and indexes once in Rust while generating database-specific SQL for PostgreSQL, MySQL, MariaDB, and SQLite. On [SurrealDB](database.md#surrealdb), the builder generates SurrealQL. Use [record links](#surrealdb-records) for references between tables. The following migration uses a SQL foreign key.

Most schema changes live inside [migrations](migrations.md). You may call `schema()` on the migration's transaction to create or alter tables:

```rust
// database/migrations/2026_10_27_143000_create_posts_table.rs
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("posts", |table| {
            table.id();
            table.foreign_id("user_id").constrained().cascade_on_delete();
            table.string("title");
            table.string("slug").unique();
            table.text("body").nullable();
            table.timestamp("published_at").nullable();
            table.timestamps();

            table.index(["user_id", "published_at"]);
        })
        .await
}
```

Each schema operation runs when you `.await` it, so call `tx.schema()` again for each additional statement inside your migration's `migrate` function:

```rust
tx.schema().drop_if_exists("drafts").await?;
tx.schema().rename("articles", "posts").await?;
```

To inspect the SQL a schema operation will execute without running it, call `to_sql()` instead of awaiting it.

<a name="tables"></a>
## Tables

<a name="creating-tables"></a>
### Creating tables

To create a new database table, pass the table name and a closure to `create`. The closure receives a `Blueprint` instance that you may use to define the table's columns, indexes, and constraints:

```rust
tx.schema()
    .create("flights", |table| {
        table.id();
        table.string("name");
        table.string("airline");
        table.timestamps();
    })
    .await?;
```

On [SurrealDB](database.md#surrealdb), Laravel creates `SCHEMAFULL` tables with `PERMISSIONS NONE`. Set the permissions your record users need in a migration. `table.id()` uses a sequence, nullable fields accept `NONE`, and JSON fields accept [flexible objects, arrays, scalars, and `NULL`](database.md#surrealdb-documents). Use [native migrations](migrations.md#surrealdb-migrations) for type changes and renames, including any backfill for existing records.

<a name="changing-tables"></a>
### Changing tables

On SurrealDB, `drop_column` removes indexes that use the column before dropping the field. This requires a `SCHEMAFULL` table at compatibility level 4. On a schemaless table or an older compatibility level, `REMOVE FIELD` can leave existing values in place. Laravel rejects the change so you can write a migration that handles those records explicitly.

To modify an existing table, call `alter` with the table name and a `Blueprint` closure. Defining columns inside `alter` adds them to the table. You may also call `drop_column` to remove columns. The following example uses `rename_column`, which is available on the SQL drivers.

```rust
tx.schema()
    .alter("users", |table| {
        table.integer("votes").default(0);
        table.rename_column("bio", "about");
        table.drop_column("legacy_flags");
    })
    .await?;
```

SQLite cannot perform some alterations in place, such as changing a column type or adding a foreign key. For those operations, Laravel rebuilds the table automatically while preserving its rows and indexes.

<a name="renaming-and-dropping-tables"></a>
### Renaming and dropping tables

On SurrealDB, renaming a table requires a [data migration](migrations.md#surrealdb-migrations). A record ID includes its table, so copy the records and update any links to them before dropping the original table.

On the SQL drivers, use `rename` to rename an existing table. Use `drop` or `drop_if_exists` to remove a table and its data on any driver.

```rust
tx.schema().rename("posts", "articles").await?;
tx.schema().drop("articles").await?;
tx.schema().drop_if_exists("drafts").await?;
```

Calling `drop` returns an error if the table does not exist, while `drop_if_exists` succeeds silently. Because renaming a table does not rename its existing indexes or foreign keys (such as `posts_user_id_foreign`), reference them by their original names if you drop them in a later migration.

<a name="table-options"></a>
### Table options

You may configure these table options inside `create`. MySQL and MariaDB honor all of them. PostgreSQL and SQLite ignore options they don't support. SurrealDB rejects `engine`, `charset`, `collation` and temporary tables.

| Method | Effect |
| --- | --- |
| `table.temporary()` | Creates a temporary table, which only this database session sees |
| `table.engine("InnoDB")` | Sets the MySQL and MariaDB storage engine |
| `table.charset("utf8mb4")` | Sets the MySQL and MariaDB default character set |
| `table.collation("utf8mb4_unicode_ci")` | Sets the MySQL and MariaDB default collation |
| `table.comment("Blog posts")` | Adds a comment in `create` or `alter` on PostgreSQL, MySQL, and MariaDB. On SurrealDB, set the comment in `create` |

<a name="columns"></a>
## Columns

<a name="column-types"></a>
### Column types

The schema builder provides methods for adding every common column type to your table blueprint. Unless noted with `()`, each method accepts the column's name:

| Method | Column |
| --- | --- |
| `id()` | An auto-incrementing big integer primary key named `id` |
| `increments`, `big_increments`, `medium_increments`, `small_increments`, `tiny_increments` | An auto-incrementing integer primary key of that size |
| `integer`, `big_integer`, `medium_integer`, `small_integer`, `tiny_integer` | An integer of that size |
| `float`, `double` | A floating-point number |
| `decimal(name, total, places)` | An exact decimal with `total` digits, `places` of them after the decimal point |
| `boolean` | A boolean |
| `char`, `string` | Text of up to 255 characters. Set another length with `.length(n)` |
| `tiny_text`, `text`, `medium_text`, `long_text` | Longer text. Only MySQL and MariaDB distinguish the sizes |
| `enumeration(name, ["draft", "published"])` | Text restricted to the listed allowed values |
| `set(name, values)` | A MySQL and MariaDB `set` |
| `json`, `jsonb` | A JSON document. Only PostgreSQL distinguishes `jsonb` |
| `date`, `time`, `time_tz` | A calendar date or a time of day. Only PostgreSQL stores the time zone of `time_tz`. SurrealDB rejects `time_tz`. Use `time` for a time of day |
| `date_time` | A wall-clock date and time without a time zone, such as an appointment at 9:00 wherever it takes place. SurrealDB uses `timestamp` |
| `timestamp` | A moment in time, which Laravel writes in UTC. PostgreSQL uses `timestamp` and MySQL, MariaDB, SQLite, and SurrealDB use `datetime` |
| `timestamps()` | Nullable `created_at` and `updated_at` timestamps |
| `soft_deletes()` | A nullable `deleted_at` timestamp |
| `timestamp_tz`, `timestamps_tz()`, `soft_deletes_tz()` | The same columns with a time zone: `timestamp with time zone` on PostgreSQL, and the same as `timestamp` on other databases |
| `year` | A year |
| `binary` | Binary data |
| `uuid`, `ulid` | A UUID or ULID |
| `foreign_id`, `foreign_uuid`, `foreign_ulid` | A key of another table, ready for [a foreign key](#foreign-keys) |
| `ip_address`, `mac_address` | A network address, stored as text |
| `geometry`, `geography` | A spatial value. PostgreSQL needs the PostGIS extension. SurrealDB uses `geometry` for both |
| `vector(name, dimensions)` | A fixed-length embedding for [vector columns](#vector-columns) |
| `morphs`, `uuid_morphs`, `ulid_morphs`, and their `nullable_` forms | `{name}_type` and `{name}_id` columns with an index on both |
| `remember_token()` | A nullable `remember_token` of 100 characters |

Each column decodes into the same Rust type across every supported database, whether you map it onto a [model](models.md) or a [`db::FromRow`](database.md#mapping-rows-to-structs) struct:

| Columns | Rust type |
| --- | --- |
| `id`, `foreign_id`, and the integers | `i64`, or a smaller integer such as `i32` |
| `float`, `double` | `f64` |
| `decimal` | `laravel::numeric::Decimal` |
| `boolean` | `bool` |
| `char`, `string`, the text types, `enumeration`, `set`, and `mac_address` | `String` |
| `json`, `jsonb` | `serde_json::Value`, or your own type in `db::Json<T>` |
| `date` | `laravel::time::civil::Date` |
| `time`, `time_tz` | `laravel::time::civil::Time` |
| `timestamps()`, `soft_deletes()`, their `_tz` forms, and the other date and time types | `laravel::time::Timestamp`, or `civil::DateTime` for a wall-clock time |
| `year` | `i32` |
| `binary` | `Vec<u8>` |
| `uuid`, `foreign_uuid` | `laravel::str::Uuid` |
| `ulid`, `foreign_ulid` | `laravel::str::Ulid` |
| `ip_address` | `std::net::IpAddr` |
| `vector` | `laravel::db::Vector` |

When a column is marked `.nullable()`, wrap its corresponding Rust field type in `Option<T>`.

<a name="column-modifiers"></a>
### Column modifiers

Columns are `NOT NULL` by default. Chain column modifiers to customize a column's definition:

```rust
tx.schema()
    .alter("users", |table| {
        table.string("nickname").length(50).nullable().comment("Shown next to posts");
    })
    .await?;
```

| Modifier | Effect |
| --- | --- |
| `.nullable()` | Allows `NULL` on the SQL drivers. On SurrealDB, allows `NONE` by wrapping the field type in `option<…>` |
| `.default(value)` | Sets a column's [default value](#defaults) when omitted on insert |
| `.use_current()` | Defaults a date or time column to the current time |
| `.use_current_on_update()` | On MySQL and MariaDB, sets a timestamp to the current time whenever its row changes |
| `.stored_as(expr)`, `.virtual_as(expr)` | Defines a [generated column](#generated-columns) |
| `.unsigned()` | Makes an integer unsigned on MySQL and MariaDB. On SurrealDB, applies to integer fields other than `id` |
| `.auto_increment()` | Makes an integer auto-incrementing, which also makes it the primary key |
| `.starting_value(1000)` | Sets the first value of an auto-incrementing column on PostgreSQL, MySQL, MariaDB, and SurrealDB |
| `.length(n)` | Sets the length of a `string`, `char`, or `binary` column |
| `.precision(n)` | Sets the bits of a float or, on the SQL drivers, overrides the connection's [time precision](database.md#time-precision) for a time column. SurrealDB uses the connection's precision when binding times |
| `.comment(text)` | Adds a comment on PostgreSQL, MySQL, MariaDB, and SurrealDB |
| `.charset(name)`, `.collation(name)` | Sets a text column's character set on MySQL and MariaDB, or its collation |
| `.after(column)`, `.first()` | Places a new column on MySQL and MariaDB |
| `.invisible()` | Leaves the column out of `select *` on MySQL and MariaDB |
| `.instant()`, `.lock(Lock::None)` | On MySQL and MariaDB, alters [large tables](#changing-large-tables) without copying rows or blocking writes |
| `.primary()`, `.unique()`, `.index()`, `.full_text()`, `.spatial_index()` | Adds an [index](#indexes) on the column |

To place several new columns after a given column on MySQL and MariaDB, add them inside `table.after(column, |table| { .. })`, where each column is placed immediately after the previous column:

```rust
table.after("password", |table| {
    table.string("address_line1");
    table.string("address_line2").nullable();
    table.string("city");
});
```

<a name="defaults"></a>
### Defaults

Default values populate a column when an insert omits it. `.default` accepts either a literal value or a raw expression. Literal values such as `0`, `false`, or `"draft"` are escaped for the active database, while `db::raw!` expressions are emitted verbatim:

```rust
use laravel::db;

tx.schema()
    .create("flights", |table| {
        table.id();
        table.string("status").default("scheduled");
        table.integer("seats").default(180);
        table.boolean("international").default(false);
        table.json("movies").default("[]");
        table.date("booked_on").default(db::raw!("current_date"));
    })
    .await?;
```

A model reads a column's database default when you mark its field [`#[default]`](models.md#table-and-column-names).

<a name="generated-columns"></a>
### Generated columns

Generated columns derive their values automatically from other columns in the same row. Pass an expression built with `col` to `stored_as` or `virtual_as`:

```rust
use laravel::db::col;

tx.schema()
    .create("line_items", |table| {
        table.id();
        table.integer("price");
        table.integer("quantity");
        table.integer("total").stored_as(col("price") * col("quantity"));
    })
    .await?;
```

`stored_as` computes and persists the value whenever a row is inserted or updated. `virtual_as` computes the value on read and requires PostgreSQL 18 or later when used on PostgreSQL.

<a name="changing-columns"></a>
### Changing columns

On SurrealDB, use a [native field definition and backfill](migrations.md#surrealdb-migrations) for a type change. The builder rejects `change` and `rename_column` on this driver.

On the SQL drivers, you may modify an existing column's type or attributes by redefining it inside `alter` and chaining `.change()`.

```rust
tx.schema()
    .alter("users", |table| {
        table.string("name").length(100).nullable().change();
    })
    .await?;
```

Because `.change()` replaces the column's full definition, include every modifier the column should retain. Any modifier you omit is removed; for example, omitting `.nullable()` changes a nullable column back to `NOT NULL`.

When changing a column's type on PostgreSQL requires an explicit cast, chain `.using(...)` to convert existing values:

```rust
use laravel::db;

table.date("birthday").change().using(db::raw!("birthday::date"));
```

<a name="renaming-and-dropping-columns"></a>
### Renaming and dropping columns

Use `drop_column` inside `alter` to remove columns from a table. On the SQL drivers, you may also rename a column with `rename_column`. On SurrealDB, [migrate the data](migrations.md#surrealdb-migrations) to the new field before removing the old one.

```rust
tx.schema()
    .alter("users", |table| {
        table.rename_column("bio", "about");
        table.drop_column(["legacy_flags", "legacy_notes"]);
    })
    .await?;
```

`drop_column` accepts either a single column name or a list of names. When you drop a column from a composite index, MySQL and MariaDB can keep the index on the remaining columns. Drop the index first if you want to remove it on every database.

You may also use `drop_timestamps`, `drop_soft_deletes`, `drop_remember_token`, and `drop_morphs` to remove the columns created by their corresponding helper methods.

<a name="indexes"></a>
## Indexes

<a name="creating-indexes"></a>
### Creating indexes

Indexes let the database locate matching rows without scanning the entire table, and unique indexes also prevent duplicate values. You may attach an index to a single column with a column modifier, or define composite indexes across multiple columns on the blueprint:

```rust
tx.schema()
    .create("users", |table| {
        table.id();
        table.string("email").unique();
        table.foreign_id("team_id");
        table.timestamps();

        table.index(["team_id", "created_at"]);
    })
    .await?;
```

| Method | Index |
| --- | --- |
| `primary(columns)` | The primary key |
| `unique(columns)` | A unique index |
| `index(columns)` | An index |
| `full_text(columns)` | A full-text index for [`db::search`](queries.md#full-text-search), on PostgreSQL, MySQL, MariaDB, and SurrealDB |
| `spatial_index(columns)` | A spatial index, except on SQLite |
| `vector_index(column)` | Cosine-distance index for [vector columns](#vector-columns) |

Laravel generates index names using the convention `{table}_{columns}_{kind}`, such as `users_email_unique` or `users_team_id_created_at_index`. You can specify a custom name with `.name(..)`:

```rust
table.unique(["team_id", "email"]).name("users_team_email_unique");
```

To choose a specific index algorithm, such as `gin` for a PostgreSQL `jsonb` column, chain `.algorithm(..)`:

```rust
table.index("attributes").algorithm("gin");
```

On PostgreSQL, full-text indexes use the `english` text search configuration by default. To use a different configuration, chain `.language("simple")` on the index and pass the same language to [`db::search`](queries.md#full-text-search) so queries can use the index.

<a name="renaming-and-dropping-indexes"></a>
### Renaming and dropping indexes

To drop an index, pass either its explicit name or the list of indexed columns so Laravel can derive its conventional name:

```rust
tx.schema()
    .alter("users", |table| {
        table.drop_unique(["email"]);
        table.drop_index("users_team_id_created_at_index");
        table.rename_index("users_name_index", "users_display_name_index");
    })
    .await?;
```

Alongside `drop_index` and `drop_unique`, the blueprint provides `drop_full_text`, `drop_spatial_index`, `drop_vector_index`, and `drop_primary()` (which takes no arguments since a table has only one primary key).

<a name="foreign-keys"></a>
## Foreign keys

Foreign key constraints enforce referential integrity across tables. Calling `constrained` infers the referenced table from the column name, so `user_id` automatically references `id` on `users`:

```rust
tx.schema()
    .create("posts", |table| {
        table.id();
        table.foreign_id("user_id").constrained().cascade_on_delete();
    })
    .await?;
```

Use `references` to target an explicit table, `.column(..)` to reference a column other than `id`, or `foreign` for composite keys. Chain column modifiers such as `.nullable()` before `constrained` or `references`, since those methods transition the builder to the foreign key constraint:

```rust
table.foreign_id("author_id").nullable().references("users").null_on_delete();
table.foreign_uuid("team_uuid").references("teams").column("uuid");
table.foreign(["order_number"]).references("orders", ["number"]).cascade_on_update();
```

Configure delete and update actions with these methods:

| Method | Effect |
| --- | --- |
| `cascade_on_delete()`, `cascade_on_update()` | Deletes the row, or changes its key |
| `restrict_on_delete()`, `restrict_on_update()` | Refuses the change |
| `null_on_delete()`, `null_on_update()` | Sets the key to NULL |
| `no_action_on_delete()`, `no_action_on_update()` | Refuses the change, checked at the end of the statement |

Laravel generates foreign key names using the convention `{table}_{columns}_foreign` (such as `posts_user_id_foreign`), or you can specify a custom name with `.name(..)`. You may drop a foreign key by name or by its columns, or call `drop_constrained_foreign_id` to drop both the constraint and its column in one step:

```rust
table.drop_foreign("posts_user_id_foreign");
table.drop_foreign(["user_id"]);
table.drop_constrained_foreign_id("author_id");
```

<a name="turning-foreign-key-checks-off"></a>
### Turning foreign key checks off

When truncating or seeding related tables, foreign key constraints can force an awkward execution order. `without_foreign_key_constraints` runs your callback inside a transaction with foreign key checks disabled and restores them automatically when the transaction finishes, even if the callback returns an error. Call it on a connection's schema, such as in a seeder or console command:

```rust
use laravel::db;

db::default_connection()?
    .schema()
    .without_foreign_key_constraints(async |_| {
        db::table("posts").truncate().await?;
        db::table("users").truncate().await
    })
    .await?;
```

On PostgreSQL and SQLite, all foreign key references must be valid again before the transaction commits. SQLite verifies every reference at commit time, while PostgreSQL only defers checks for foreign keys created with `.deferrable()`.

<a name="surrealdb-records"></a>
## SurrealDB records and relations

On [SurrealDB](database.md#surrealdb), use `record` for a link to a particular table or `any_record` for a link to any table. To track a link, call `reference_on_delete`. For example, a book can stay in the catalog when you delete its author. If you've already created the `books` table, use `alter` in a new migration to add just the `author` field.

```rust
use laravel::db::schema::ReferenceAction;

tx.schema().create("books", |table| {
    table.id();
    table.string("title");
    table.record("author", "authors").nullable().reference_on_delete(ReferenceAction::Unset);
}).await?;
```

`Unset` removes the field and requires a nullable column. `Cascade` deletes the record that holds the link. `Reject` prevents deletion of the linked record. A [record reference](https://surrealdb.com/docs/reference/query-language/language-primitives/record-references) can point to a missing record. The schema builder therefore rejects `constrained` on SurrealDB. If the target must exist, enforce that condition when writing the link.

To store attributes on the connection between two records, create a relation table. For example, to add reviews to the [catalog](database.md#surrealdb-books), create a table for readers and another for the reviews. SurrealDB supplies the `in` and `out` fields and checks that both endpoints exist when you [save a relation](database.md#surrealdb-relations).

```rust
tx.schema().create("readers", |table| {
    table.id();
    table.string("name");
}).await?;

tx.schema().create("reviews", |table| {
    table.relation("readers", "books");
    table.integer("stars");
    table.unique(["in", "out"]);
}).await?;
```

<a name="check-constraints"></a>
## Check constraints

The SQL drivers support table-level check constraints. On SurrealDB, define a field with an `ASSERT` clause in a [native migration](migrations.md#surrealdb-migrations). The builder rejects `table.check` on this driver.

Check constraints enforce a condition on every row written to a table, such as ensuring a product's price is never negative. The database rejects any insert or update that violates the constraint. Build the expression using the [query builder condition API](queries.md#conditions):

```rust
use laravel::db::col;

tx.schema()
    .create("products", |table| {
        table.id();
        table.decimal("price", 8, 2);
        table.check("products_price_check", col("price").ge(0));
    })
    .await?;
```

To remove an existing check constraint, call `table.drop_check("products_price_check")`.

<a name="vector-columns"></a>
## Vector columns

Vector columns store fixed-length embeddings for [vector similarity](queries.md#vector-similarity) queries. They are supported on PostgreSQL (with the `pgvector` extension), MariaDB 11.7 or later, and SurrealDB. On SurrealDB, declare the field and its vector index together. Laravel uses a fixed-length array of `f32` values and an HNSW index with cosine distance. To use DiskANN, define the field with `table.vector("embedding", 3)` and the index with `table.vector_index("embedding").algorithm("diskann")`. On PostgreSQL, install `pgvector` on the server, then call `ensure_vector_extension` to enable it for your database. MariaDB has built-in vector support, so skip that call:

```rust
use laravel::db::Driver;

if tx.driver() == Driver::Postgres {
    tx.schema().ensure_vector_extension().await?;
}

tx.schema()
    .create("documents", |table| {
        table.id();
        table.string("title");
        table.vector("embedding", 3).index();
    })
    .await?;
```

Use the number of dimensions your embedding model returns. This example uses the three-dimensional embedding from the [vector similarity example](queries.md#vector-similarity).

Chaining `.index()` directly on a `vector` column automatically creates a cosine-distance vector index (HNSW with `vector_cosine_ops` on PostgreSQL, or `VECTOR INDEX ... DISTANCE=cosine` on MariaDB). On PostgreSQL and MariaDB, when adding a vector index to an existing column inside `alter`, call `table.vector_index("embedding")` instead of `table.index("embedding")`. MariaDB supports indexing at most one vector column per table, and the column must be `NOT NULL`.

<a name="changing-large-tables"></a>
## Changing large tables

A change that completes instantly on a new table can block a busy production table for minutes if the database rewrites rows or locks writes. Each database engine provides specific options to keep tables available during alterations.

On PostgreSQL, creating an index normally blocks writes to the table until the index finishes building. Chain `.online()` to emit `CREATE INDEX CONCURRENTLY` so writes can continue. Because PostgreSQL does not allow concurrent index creation inside a transaction, place it in a [non-transactional migration](migrations.md#running-a-migration-without-a-transaction) that accepts `&Connection`. On SurrealDB, also use `.online()` outside a transaction to build the index while writes continue. MySQL, MariaDB, and SQLite ignore `.online()`.

```rust
use laravel::db::Connection;

pub async fn migrate(db: &Connection) -> laravel::Result<()> {
    db.schema()
        .alter("users", |table| {
            table.index("last_seen_at").online();
        })
        .await
}
```

SurrealDB schedules the index build at commit. Laravel checks [the build status](https://surrealdb.com/docs/reference/query-language/statements/info) on the writer for up to five minutes. A failed build or a timeout leaves the definition in place. Inspect it with `INFO FOR INDEX` and correct any conflicting rows. To rebuild an existing index, call `db.schema().rebuild_index("users", "users_last_seen_at_index").await?`. To rebuild it concurrently and wait for completion, use `rebuild_index_online` outside a transaction. If another process started the build, `db.schema().wait_for_index("users", "users_last_seen_at_index", Duration::from_secs(60)).await?` waits for the index without starting another build.

On MySQL and MariaDB, chaining `.instant()` adds, modifies, or drops a column by updating only table metadata without copying rows. Chaining `.lock(..)` on a column, index, or foreign key caps the locking level allowed for the statement: `Lock::None` permits concurrent reads and writes, while `Lock::Shared` permits concurrent reads. If the database cannot perform the operation under those constraints, the statement fails instead of copying or locking the table. Other databases ignore both options:

```rust
use laravel::db::schema::Lock;

tx.schema()
    .alter("orders", |table| {
        table.string("coupon").nullable().instant();
        table.index("coupon").lock(Lock::None);
    })
    .await?;
```

<a name="inspecting-the-schema"></a>
## Inspecting the schema

You may inspect your database's existing tables, columns, and indexes from migrations or console commands:

```rust
if !tx.schema().has_table("flights").await? {
    // ...
}

if tx.schema().has_column("users", "email").await? {
    // ...
}
```

| Method | Returns |
| --- | --- |
| `has_table(table)` | Whether the table exists |
| `has_column(table, column)`, `has_columns(table, columns)` | Whether the table has the given column, or all of the given columns |
| `has_index(table, index)`, `has_unique(table, index)` | Whether the table has an index or unique index with that name or on those columns |
| `has_view(view)` | Whether the view exists |
| `tables()`, `views()`, `types()` | Tables and views, and user-defined types on PostgreSQL and SurrealDB |
| `columns(table)`, `indexes(table)`, `foreign_keys(table)` | The table's columns, indexes, and foreign keys |

On SurrealDB, inspect `table.relation` to distinguish a relation table from a regular table. A field's `type_name` describes the records it may link to, and `reference_on_delete` reports actions such as `CASCADE` and `UNSET`. These links don't enforce the existence of the target when inserted, so `foreign_keys` returns an empty list.

Column type names and default expressions are returned in each database engine's native format, so they vary across PostgreSQL, MySQL, MariaDB, SQLite, and SurrealDB.
