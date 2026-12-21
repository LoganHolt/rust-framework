# Database

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Drivers](#drivers)
    - [SQLite](#sqlite)
    - [SurrealDB](#surrealdb)
        - [Connecting to SurrealDB](#surrealdb-connections)
        - [Embedded databases](#surrealdb-embedded)
        - [Creating and testing a model](#surrealdb-books)
        - [Running SurrealQL](#surrealql)
        - [Storing documents](#surrealdb-documents)
        - [Connecting records](#surrealdb-relations)
        - [Listening for changes](#surrealdb-live-queries)
        - [Using Laravel services](#surrealdb-services)
    - [Defining more connections](#defining-more-connections)
    - [Time precision](#time-precision)
    - [Connection options and session initialization](#typed-options-and-session-policy)
    - [Short-lived passwords](#short-lived-passwords)
- [Running queries](#raw-queries)
    - [Running a select query](#running-a-select-query)
    - [Running insert, update, and delete statements](#running-insert-update-and-delete-statements)
    - [Binding values](#captured-bindings)
    - [Mapping rows to structs](#mapping-rows-to-structs)
    - [Returning inserted IDs and rows](#typed-and-bulk-returning-writes)
    - [JSON columns](#json-collections-and-identifiers)
    - [Enums, UUIDs, and IP addresses](#enums-and-ip-addresses)
    - [Dates and timestamps](#dates-and-timestamps)
    - [Decimals](#decimals)
    - [Streaming results](#scalars-streaming-and-multiple-results)
    - [Handling errors](#metadata-errors-and-escaping)
- [Transactions](#transactions)
    - [Handling deadlocks](#retrying-concurrency-failures)
    - [After-commit work](#after-commit-work-from-business-logic)
    - [Observing a transaction](#observing-a-transaction)
    - [Managing a transaction yourself](#managing-a-transaction-yourself)
- [Using multiple connections](#driver-neutral-connections)
    - [Scoped default connections](#scoped-default-connections)
    - [Adding connections at runtime](#laziness-and-dynamic-connections)
- [Read and write connections](#read-and-write-connections)
    - [Preventing stale reads across requests](#preventing-stale-database-reads)
- [Listening for queries](#query-diagnostics)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Almost every modern web application interacts with a database. Laravel provides first-party support for PostgreSQL, MySQL, MariaDB, and SQLite, whether you are working with raw SQL via `db::query!`, the fluent [query builder](queries.md), or [models](models.md). Enable [SurrealDB](#surrealdb) to use the same APIs with SurrealQL.

Most of your application's queries will go through models and the query builder. This guide walks through configuring your database connections, working with transactions and read replicas, and writing a query in your database's own language. To create and modify tables, see [migrations](migrations.md).

<a name="configuration"></a>
## Configuration

Database settings live in `src/config/database.rs`. New applications define a single `postgres` connection by default. Configure the default connection name with `DB_CONNECTION` and its connection string with `DATABASE_URL`:

```ini
DB_CONNECTION=postgres
DATABASE_URL=postgres://postgres@127.0.0.1/laravel
```

Laravel selects the driver from the URL scheme: `postgres://`, `mysql://`, `mariadb://`, `sqlite:`, or `surreal://`. Although MySQL and MariaDB share a wire protocol, their SQL syntax differs in places, so use `mariadb://` for MariaDB servers so the query builder generates MariaDB-compatible SQL.

<a name="drivers"></a>
### Drivers

Each database driver is enabled via a Cargo feature on `laravel-rust` so your application only compiles the drivers it uses. New applications enable `database-postgres` in `Cargo.toml`. To switch drivers or add another database engine, update the feature list in `Cargo.toml`:

```toml
[dependencies]
laravel-rust = { version = "0.4", features = ["database-postgres", "database-sqlite"] }
```

| Feature | Databases |
| --- | --- |
| `database-postgres` | PostgreSQL |
| `database-mysql` | MySQL and MariaDB |
| `database-sqlite` | SQLite |
| `database-surrealdb` | SurrealDB over WebSocket or HTTP |
| `database-surrealdb-mem` | SurrealDB in memory |
| `database-surrealdb-kv` | SurrealDB on disk using SurrealKV |

Without a driver feature, the `laravel::db` module doesn't exist, and the database session, cache, and queue drivers can't run.

<a name="sqlite"></a>
### SQLite

SQLite keeps the entire database in a single file with no separate server to run, making it convenient for local development and small applications. To use it instead of PostgreSQL, replace `database-postgres` with `database-sqlite` in `Cargo.toml`, then configure your `.env` file:

```ini
DB_CONNECTION=sqlite
DATABASE_URL=sqlite://storage/app/database.sqlite?mode=rwc
```

The path is relative to your application's root directory. `mode=rwc` creates the file on first use, provided the parent directory already exists.

You may also set SQLite's [`journal_mode`](https://www.sqlite.org/pragma.html#pragma_journal_mode), [`synchronous`](https://www.sqlite.org/pragma.html#pragma_synchronous), and `busy_timeout` (in milliseconds) in the URL. Options you leave out keep their defaults. For example, the `wal` journal mode lets reads continue while another connection writes:

```ini
DATABASE_URL=sqlite://storage/app/database.sqlite?mode=rwc&journal_mode=wal&synchronous=normal
```

<a name="surrealdb"></a>
### SurrealDB

Enable `database-surrealdb` to connect to a SurrealDB 4.1 server. Laravel uses the [Rust SDK](https://docs.rs/surrealdb/4.1.2/surrealdb/) and speaks SurrealQL. The integration tests use SDK and server 4.1.2.

Let's build a library catalog. We'll create a book, then use a transaction to record each new copy. You can follow along in a [new Laravel application](installation.md#creating-your-application) or run the [tests](#surrealdb-books) entirely in memory.

In your application's `Cargo.toml`, replace `database-postgres` on `laravel-rust` with `database-surrealdb`. Enable `database-surrealdb-mem` for tests. Use the same source for both entries and keep your application's other features. For example, to try the driver from a local checkout, put the `rust-framework` directory next to your application and use `path` in both entries.

```toml
[dependencies]
laravel-rust = { path = "../rust-framework", features = ["database-surrealdb", "redis", "sqs"] }

[dev-dependencies]
laravel-rust = { path = "../rust-framework", features = ["database-surrealdb-mem"] }
```

<a name="surrealdb-connections"></a>
#### Connecting to SurrealDB

If you don't already have a server, you can start a temporary one with [Docker](https://surrealdb.com/docs/running/docker). Run these commands in Bash or Zsh with OpenSSL installed. Port 8001 is only available on your machine, leaving port 8000 free for `laravel dev`. To run just the tests, skip to [the in-memory configuration](#surrealdb-embedded).

```shell
export SURREAL_PASS="$(openssl rand -hex 24)"
docker run --rm -d --name laravel-surrealdb -p 127.0.0.1:8001:8000 \
    -e SURREAL_USER=root -e SURREAL_PASS surrealdb/surrealdb:v4.1.2 start mem://
```

In your application's `.env` file, set the connection name and URL. The first segment of the path is the namespace (`library`) and the second is the database (`catalog`). Run your application and the commands below from the same terminal so Laravel can [read the password](configuration.md#environment-configuration) from your environment.

```ini
DB_CONNECTION=surrealdb
DATABASE_URL="surreal://root:${SURREAL_PASS}@127.0.0.1:8001/library/catalog"
```

You can now [create the catalog](#surrealdb-books). This server keeps its data between commands. When you're finished, `docker stop laravel-surrealdb` stops the server and discards its data.

On an existing server, use an account with the permissions your application needs. For example, if `dev` is a user defined on the `library` namespace and your server listens on the default port, use the following URL.

```ini
DB_CONNECTION=surrealdb
DATABASE_URL=surreal://dev@127.0.0.1:8000/library/catalog?auth_level=namespace
```

Supply the password using a [password provider](#short-lived-passwords), or include a percent-encoded password in the URL's user information. For a local instance with a root user, omit `auth_level`. Select `auth_level=database` for a database user. Only set `auth_level=none` on a server you intentionally run without authentication.

| URL scheme | Connection | Transaction closures and migrations | Live queries |
| --- | --- | --- | --- |
| `surreal://` or `surreal+ws://` | WebSocket on port 8000 | Yes | Yes |
| `surreal+wss://` | Secure WebSocket on port 443 | Yes | Yes |
| `surreal+http://` or `surreal+https://` | HTTP on port 8000 or HTTPS on port 443 | No | No |
| `surreal+mem://` | In memory, with `database-surrealdb-mem` | Yes | No |
| `surreal+kv://` | On disk, with `database-surrealdb-kv` | Yes | No |

For a TLS-enabled server or [SurrealDB Cloud](https://surrealdb.com/docs/operate/instances/connect/via-sdk), use `surreal+wss://writer@db.example.org/library/catalog?auth_level=database` with the host assigned to your instance. Laravel verifies the hostname and certificate. Use `sslrootcert` for a private certificate authority, and supply `sslcert` and `sslkey` together for a client certificate.

If you have a [bearer grant](https://surrealdb.com/docs/reference/query-language/statements/access), specify the scope and name of the [access method](https://surrealdb.com/docs/reference/query-language/statements/define/access). For example, `surreal+wss://db.example.org/library/catalog?auth_level=database&access=readers` signs in through the `readers` method on the `catalog` database. Omit the username and password. The [password provider](#short-lived-passwords) receives `readers` as the username and returns the grant key for each new connection. You can also set `bearer_access` and `bearer_key` on `SurrealOptions`.

For a short-lived database token, omit the username and use `?auth_level=token` with a password provider. The provider receives `token` as the username and returns the token used to authenticate with the database. A Cloud management token cannot authenticate database queries. Choose a `max_lifetime` shorter than the token lifetime. The pool asks for a fresh token when it replaces a connection. If an active query encounters an expired session, Laravel reports the error without replaying the query.

To apply table `PERMISSIONS` for a signed-in end user, pass that user's [record access](https://surrealdb.com/docs/reference/query-language/statements/define/access) token to `as_record_user`. Queries on the connection it gives you run as that user, so `$auth` rules decide what they see and change.

```rust
use laravel::db;

let titles = db::default_connection()?
    .as_record_user(token, async |reader| {
        reader.table("books").pluck::<String>("title").await
    })
    .await?;
```

The user gets sessions of their own, signed in before the first query and closed when the closure ends. Over WebSocket they share one of the service connection's sockets. Over HTTP they connect for themselves. Laravel never moves a session between the service identity and a user. Models and the `db::` functions keep using the service connection, so run the user's queries on the connection passed to the closure. A rejected or expired token fails the first query. Embedded engines don't sign users in and refuse the call.

<a name="surrealdb-embedded"></a>
#### Embedded databases

To run the [catalog tests](#surrealdb-books) without a server, set the following variables in `.env`. If you want to run the application itself in memory, enable `database-surrealdb-mem` under `[dependencies]` as well.

```ini
DB_CONNECTION=surrealdb
DATABASE_URL=surreal+mem://library/catalog
```

Both embedded features include the base driver. The first path component after the scheme names the namespace. All connections in one pool share the same store. A second in-memory pool gets a separate database, even when the URLs match.

To keep data between runs, enable `database-surrealdb-kv` and supply a directory. Relative paths start at the application's base path. Give each store its own directory and close it before reopening it.

```ini
DB_CONNECTION=surrealdb
DATABASE_URL=surreal+kv://library/catalog?path=storage%2Fcatalog
```

<a name="surrealdb-books"></a>
#### Creating and testing a model

Create a [migration](migrations.md#generating-migrations) for the catalog. We'll store the number of copies on each book and keep a separate row for every copy we add.

```shell
laravel make:migration create_books_table
```

Replace the contents of the generated file in `database/migrations` with the following migration.

```rust
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("books", |table| {
            table.id();
            table.string("title");
            table.json("details").nullable();
            table.big_integer("copies").unsigned().default(0_i64);
        })
        .await?;

    tx.schema()
        .create("stock_entries", |table| {
            table.id();
            table.big_integer("book_key");
        })
        .await
}
```

If you're using WebSocket or SurrealKV, run `laravel migrate` and check that `laravel migrate:status` lists the migration as run. An embedded in-memory database lasts only as long as its pool, so a separate `migrate` command can't prepare it for another process. The [test application](testing.md#refreshing-the-database) runs the migrations itself.

Next, define the [model](models.md#declaring-models) in `src/models/book.rs`. The `#[default]` attribute lets us omit `copies` when creating a book. We'll use the optional `details` field in a [document query](#surrealdb-documents) later.

```rust
use laravel::model::model;

#[model]
pub struct Book {
    pub id: i64,
    pub title: String,
    #[default]
    pub copies: u64,
}
```

Add `mod book;` and `pub use book::Book;` to `src/models/mod.rs`. Now create `tests/books.rs` to try the model.

```rust
use laravel::model::{create, update};
use laravel::testing::prelude::*;

use app::models::Book;

#[laravel::test]
async fn a_book_can_be_renamed_and_removed(app: Application) -> laravel::Result<()> {
    let mut book = create!(Book { title: "The Night Sky" }).await?;
    let id = book.id;

    assert_eq!(book.copies, 0);

    update!(book { title: "Moon Atlas" }).await?;

    let saved = Book::find_or_fail(id).await?;
    assert_eq!(saved.title, "Moon Atlas");

    saved.delete().await?;
    app.assert_database_missing("books", json!({ "id": id })).await;

    Ok(())
}
```

Run `cargo test --test books`. New applications call `refresh_database` in `src/testing.rs`, so each test gets its own in-memory store, even when your application connects to a server. The test uses the generated key. Laravel supplies the `books` table when looking up the [record ID](models.md#primary-keys).

<a name="surrealql"></a>
#### Running SurrealQL

For ordinary reads and writes, use the [query builder](queries.md) and [models](models.md). When you need a native operation, you can use SurrealQL and the builder in the same transaction. Add the following method to `src/models/book.rs` to increment the number of copies without first reading the count.

```rust
use laravel::db::{self, RecordId, values};

impl Book {
    pub async fn add_copy(book_id: i64) -> laravel::Result<Option<u64>> {
        db::transaction_with_attempts(3, async |tx| {
            let book = RecordId::new("books", book_id);
            let copies = db::query!(tx, "UPDATE ONLY {book} SET copies += 1 RETURN VALUE copies")
                .scalar::<u64>()
                .await?;

            if copies.is_some() {
                db::table("stock_entries").insert(values! { book_key: book_id }).await?;
            }

            Ok(copies)
        })
        .await
    }
}
```

The macro binds the table and key as a single `RecordId`. Both statements join the transaction on the default connection. If the insert fails, the increment rolls back. If the book is missing, the method returns `None`.

Add this test to `tests/books.rs` and run `cargo test --test books` again. The model and the stock entry should agree after the transaction commits.

```rust
#[laravel::test]
async fn adding_a_copy_records_the_change(app: Application) -> laravel::Result<()> {
    let book = create!(Book { title: "The Night Sky" }).await?;

    assert_eq!(Book::add_copy(book.id).await?, Some(1));
    assert_eq!(Book::find_or_fail(book.id).await?.copies, 1);

    app.assert_database_has("stock_entries", json!({ "book_key": book.id }))
        .await;

    Ok(())
}
```

Laravel retries a transaction on a confirmed write conflict when you use `transaction_with_attempts`. When the server's reply is lost, the write may already have committed. Laravel returns an error without replaying it. Schedule external work [after commit](#after-commit-work-from-business-logic).

SurrealDB doesn't support savepoints. Pass the current transaction to helpers or let queries on the same connection join it. A nested `begin` fails before sending a query. HTTP connections can run a complete `BEGIN TRANSACTION` and `COMMIT TRANSACTION` batch using `statement`. Use WebSocket or an embedded engine for transaction closures and migrations.

Transaction closures use the SDK's default snapshot isolation. To request another mode, send a complete [SurrealQL transaction](https://surrealdb.com/docs/reference/query-language/statements/begin) in a single query. For example, use `BEGIN TRANSACTION READ ONLY MAX STALENESS 1s` before a read that can tolerate a stale result. SurrealKV rejects `ISOLATION LEVEL SERIALIZABLE`. An unsupported mode returns an error.

If a query already uses [SurrealQL parameters](https://surrealdb.com/docs/reference/query-language/language-primitives/parameters), bind each name once with `bind_named`. For example, a list of `RecordId` values keeps each key's type, even when a UUID and a string have the same spelling.

```rust
use laravel::db::{Connection, RecordId};

pub async fn titles(db: &Connection, ids: &[RecordId]) -> laravel::Result<Vec<String>> {
    db.query("SELECT VALUE title FROM books WHERE id INSIDE $books ORDER BY title")
        .bind_named("books", ids)
        .select_as::<String>()
        .await
}
```

You may also pass `include_str!("books.surql")` to `query`. Pass names without the leading `$`. Use one binding style per query. Laravel rejects duplicate names, unused names and protected session parameters. SurrealDB reserves `$access`, `$auth`, `$session` and `$token`. Choose other names for your `LET` bindings and `FOR` loops. Decode an array of record links in a field as `Vec<RecordId>`.

For most queries, [derive `db::FromRow`](#mapping-rows-to-structs) and use `db::RecordId` for links. If you use the SDK directly, add `surrealdb = { version = "4.1.2", default-features = false }` to your dependencies. Then `db::Surreal` can bind an object and read a whole row with the SDK's `SurrealValue` implementation. This keeps nested record links in their native form. With `SELECT VALUE`, `db::Surreal` decodes the selected value itself. The SDK uses `#[surreal(rename = "...")]` for field names. Laravel's `#[db(rename = "...")]` applies to `db::FromRow`, and Serde's rename attributes apply to `db::Json`.

```rust
use laravel::db::{Connection, Surreal};
use surrealdb::types::{RecordId, SurrealValue};

#[derive(SurrealValue)]
struct Edition {
    #[surreal(rename = "relatedBooks")]
    related: Vec<RecordId>,
    title: String,
}

async fn publish(db: &Connection, edition: Edition) -> laravel::Result<Option<Edition>> {
    let saved = db.query("CREATE editions CONTENT $edition RETURN title, relatedBooks")
        .bind_named("edition", Surreal(edition))
        .select_one_as::<Surreal<Edition>>()
        .await?;

    Ok(saved.map(|Surreal(edition)| edition))
}
```

`db::RecordId` holds integer, string and UUID keys, and compound keys made of lists or named parts. A part may be a boolean, integer, string, UUID, timestamp, record link, or a nested list or object. Give it a range key to select every record between two keys.

```rust
use laravel::db::{RecordId, RecordKey, RecordKeyPart, RecordKeyRange};
use std::ops::Bound;

fn reading_key(station: &str, sequence: i64) -> RecordKey {
    vec![RecordKeyPart::from(station), RecordKeyPart::from(sequence)].into()
}

let early_readings = RecordId::new(
    "readings",
    RecordKeyRange::new(
        Bound::Included(reading_key("north", 1)),
        Bound::Excluded(reading_key("north", 9)),
    ),
);
let ids = db
    .query("SELECT VALUE id FROM $range")
    .bind_named("range", &early_readings)
    .select_as::<RecordId>()
    .await?;
```

A float, decimal or duration has no exact equality, so Laravel refuses one as a key part. For such a key, bind the SDK's `surrealdb::types::RecordId` in `db::Surreal` and read it with `select_as::<Surreal<RecordId>>()`.

Bind a `std::time::Duration` to store a native `duration`, and read one back with `try_get::<Duration>`. The SQL drivers have no elapsed-time type and refuse it.

- Use `{value}` captures as usual and double literal braces in SurrealQL objects. Laravel reserves `$_p1`, `$_p2` and so on for captures. You may also write those placeholders yourself with `query` and `bind`. Keep `USE` and session options in the connection configuration.
- A bound `Option::None` becomes `NONE`. Bind `db::Value::json(serde_json::Value::Null)` to store `NULL` where the schema permits it. See [Storing documents](#surrealdb-documents) for how these values affect `MERGE`.
- A read returns rows from the last statement and checks every statement for errors. Use `select_result_sets` to read all results in order. Project fields explicitly when reading a tuple or an optional field. A wildcard can omit absent fields, and SurrealDB orders object keys by name. Alias computed fields before reading them by name.
- Use `RETURN VALUE id` for an inserted ID, `RETURN AFTER` for a changed record and `RETURN BEFORE` for a deleted record. Use `statement` for `RETURN NONE`. A suppressed result cannot tell Laravel how many records changed.
- A `cursor` can yield rows before the server confirms success. Read it to completion before committing a transaction. Dropping a cursor early inside a transaction prevents the commit. Laravel buffers `ONLY` and `RETURN` results to preserve array-valued fields. The embedded engines can stream rows as they're read. Over WebSocket and HTTP, the 4.1.2 SDK buffers the result before yielding rows. For large jobs, use [`chunk_by_id` or `lazy_by_id`](queries.md#chunking-and-streaming) to limit the number of rows in each request.
- SurrealDB errors can contain query literals and conflicting values. Laravel reports the error category and any unique constraint name, with redacted query text. For a batch, the message includes the failing statement's position, counting from one. An explicit `THROW` keeps its original message. Keep sensitive data out of these messages.

<a name="surrealdb-documents"></a>
#### Storing documents

The [books migration](#surrealdb-books) uses `table.json("details").nullable()` for information that varies from book to book. On SurrealDB this creates a flexible field. For example, you can store an object containing the number of pages and an array of formats, then read just the page count. Add this test to `tests/books.rs`.

```rust
#[laravel::test]
async fn a_book_can_store_its_print_details(_app: Application) -> laravel::Result<()> {
    use laravel::db;

    let book = create!(Book { title: "The Night Sky" }).await?;
    let id = db::RecordId::new("books", book.id);
    let details = json!({ "pages": 240, "formats": ["paperback", "hardcover"] });

    db::query!("UPDATE ONLY {id} MERGE {{ details: {details} }} RETURN AFTER")
        .update()
        .await?;

    let pages = db::query!("SELECT VALUE details.pages FROM ONLY {id}")
        .scalar::<i64>()
        .await?;

    assert_eq!(pages, Some(240));

    Ok(())
}
```

The doubled braces delimit a SurrealQL object. The single braces bind Rust values. When updating an optional field with `MERGE`, choose the value according to the change you want.

| Change | What to put in the object |
| --- | --- |
| Keep the stored value | Omit the field |
| Remove the field | Bind `None::<String>` to send `NONE` |
| Store an explicit null | Bind `serde_json::Value::Null` to send `NULL` if the field's type allows it |

To distinguish the last two cases when reading, select `details IS NONE AS missing` and `details IS NULL AS explicit_null`. Both values decode to `None` in an `Option`.

<a name="surrealdb-relations"></a>
#### Connecting records

When two records are connected through a [relation table](https://surrealdb.com/docs/reference/query-language/statements/relate), the connection itself can have attributes. For example, a reader's review of a book can include a star rating. Once you have defined the [`reviews` relation table](schema.md#surrealdb-records) and created both records, call `db::relate` to save the review and return it.

```rust
use laravel::db::{self, RecordId, Row, values};

async fn review(reader: i64, book: i64, stars: i32) -> laravel::Result<Row> {
    let reader = RecordId::new("readers", reader);
    let review = RecordId::new("reviews", format!("{reader}-{book}"));
    let book = RecordId::new("books", book);

    db::relate(&reader, &review, &book, values! { stars: stars }).await
}
```

With a stable review ID, rating the same book again updates the existing review. The [example index](schema.md#surrealdb-records) also limits each pair to one review. To keep separate reviews, omit that unique index and use a new ID for each review. The first record is the edge's `in` field, and the last record is its `out` field. SurrealDB rejects a change of endpoints. Define the table with `ENFORCED` to require the records to exist.

To manage these edges with `attach`, `sync`, and `detach`, [define a many-to-many relationship](model-relationships.md#surrealdb-edges). You can also call `relate` on a connection or transaction. To get the titles a reader has reviewed, start at the reader, follow the outgoing `reviews` edges, and select the title of each book.

```rust
let reader = RecordId::new("readers", reader_id);
let titles = db::query!("SELECT ->reviews->books.title AS titles FROM ONLY {reader}")
    .scalar::<serde_json::Value>()
    .await?;
```

<a name="surrealdb-live-queries"></a>
#### Listening for changes

On WebSocket connections, call `live` with the number of changes Laravel may buffer for the consumer. Each subscription holds a dedicated writer connection. Leave room in the pool for other queries. To try this with the [catalog](#surrealdb-books), call `next_change` with an existing book's ID. Once the subscription is open, update the title from another connection. The function prints the action and title, then unsubscribes.

```rust
use laravel::db::{self, Connection, RecordId};
use laravel::stream::TryStreamExt;

pub async fn next_change(db: &Connection, id: i64) -> laravel::Result<()> {
    let book = RecordId::new("books", id);
    let mut changes = db::query!(db, "LIVE SELECT * FROM books WHERE id = {book}")
        .live(32)
        .await?;

    if let Some(change) = changes.try_next().await? {
        let title = change.row.try_get::<String>("title")?;
        println!("{:?} {title}", change.action);
    }

    changes.close().await
}
```

Await `close` to confirm cancellation. Dropping the stream schedules cleanup. The SDK has its own transport buffers. A disconnect, evaluation failure or full Laravel buffer ends delivery with a `db::LiveError`. Read the current records again before resuming. For work that must survive a disconnect, store the work in a durable queue.

<a name="surrealdb-services"></a>
#### Using Laravel services

You can use the same SurrealDB connection for your models and Laravel's database stores. Run the [migrations](migrations.md#surrealdb-migrations) for the stores you use. Choose WebSocket or an embedded engine for services that open transactions, including queues and workflows.

| Service | How it uses SurrealDB |
| --- | --- |
| [Queues and batches](queues.md) | Workers claim a job by its ID and attempt number. A worker whose reservation expired can't complete a newer attempt. |
| [Cache](cache.md) | Counters check the previous value and expiration before writing. To acquire a lock from an open transaction, leave a second connection available or set `lock_connection`. |
| [Sessions](session.md) and [feature flags](feature-flags.md) | Session cleanup rechecks expiration before deleting each batch. Concurrent feature checks share the first stored answer for a scope. |
| [Workflows](workflows.md) | Workers check the current lease before saving a step or completing a run. |
| [AI](ai.md) and [search](search.md) | Store [conversation history](ai.md#conversations) for each user. For [hybrid search](search.md#surrealdb-hybrid-search), combine text matches with a vector column whose dimensions match your embedding provider. |
| [Validation](validation.md) and [tests](testing.md) | You can use database rules and assertions with scalar keys. Enable `database-surrealdb-mem` to refresh the database between tests. |

<a name="defining-more-connections"></a>
### Defining more connections

When your application talks to more than one database, such as a separate reporting database, register additional named connections in `src/config/database.rs`. Start from `Database::from_env(env)` so your default connection continues to read `DB_CONNECTION`, `DATABASE_URL`, `DB_MAX_CONNECTIONS`, `DB_TIME_PRECISION`, and the [read and write](#read-and-write-connections) variables from the environment:

```rust
use laravel::config::database::{ConnectionConfig, Database};
use laravel::config::{self, Env};

#[config::section]
fn database(env: &Env) -> Database {
    let mut database = Database::from_env(env);

    database.add_connection(
        "reporting",
        ConnectionConfig::new(env.get::<String>("REPORTING_DATABASE_URL").unwrap_or_default())
            .max_connections(20),
    );

    database
}
```

By default, each connection maintains a pool of up to 10 open connections. Under heavy concurrency, you can raise the default connection's pool size with `DB_MAX_CONNECTIONS`, keeping the combined total across all application instances below your database server's connection limit:

```ini
DB_MAX_CONNECTIONS=20
```

For additional connections, chain `max_connections` on `ConnectionConfig`, as shown on `reporting` above. Queries wait up to 30 seconds to acquire a connection from the pool before returning an error. To adjust pool timeouts, call `acquire_timeout`, `idle_timeout`, or `max_lifetime` on `ConnectionConfig` (for example, `.acquire_timeout(5.seconds())`).

Laravel opens connection pools lazily on the first query, so an unreachable database does not prevent your application from booting unless your own boot hooks query it.

To run a query on a named connection, see [Using multiple connections](#driver-neutral-connections).

<a name="time-precision"></a>
### Time precision

By default, each database connection stores timestamps, date-times, and times with microsecond precision (6 fractional digits of seconds), matching the maximum precision supported by PostgreSQL and MySQL. Before sending a time value to the database, Laravel truncates it to the connection's precision rather than letting the database round it, and the [schema builder's](schema.md#column-types) time columns use the same precision by default. That way, a row written at `laravel::now()` is never rounded forward into the future, so a query for records up to `laravel::now()` always finds it.

Set `DB_TIME_PRECISION` in your `.env` file to a value from `0` to `6` on the SQL drivers or `0` to `9` on SurrealDB. For example, use `0` to store whole seconds.

```ini
DB_TIME_PRECISION=0
```

On SurrealDB, you may set `DB_TIME_PRECISION=9` to keep nanoseconds. Use this setting when [paginating by cursor](pagination.md#cursor-pagination) over timestamps written with nanosecond precision. Truncating a cursor value to microseconds can skip records that fall between the original and truncated times.

For additional connections, chain `time_precision` on `ConnectionConfig` in `src/config/database.rs`:

```rust
database.add_connection(
    "legacy",
    ConnectionConfig::new("mysql://app@10.0.0.5/legacy").time_precision(0),
);
```

When customizing a column with `.precision(n)` in a migration, give it at least the connection's precision. A column with less precision than its connection causes the database to round incoming values instead of truncating them, while a column with higher precision still only receives values truncated to the connection's precision.

> [!NOTE]
> On the SQL drivers, if you change `DB_TIME_PRECISION` in an application that has already run migrations, write a new migration to update your existing time columns with `.precision(n).change()`. On SurrealDB, the connection truncates values before binding them. Changing the setting affects future writes and leaves stored values alone.

<a name="typed-options-and-session-policy"></a>
### Connection options and session initialization

Configure TLS, timeouts, or driver-specific settings through URL query parameters (such as `sslmode=require` on PostgreSQL, `ssl-mode=REQUIRED` on MySQL, or `journal_mode=wal` and `busy_timeout=5000` on SQLite). When you need to run SQL statements each time the pool opens a new physical connection, call `initialize` in `src/config/database.rs`:

```rust
use laravel::config::database::{ConnectionConfig, Database};
use laravel::config::{self, Env};

#[config::section]
fn database(env: &Env) -> Database {
    let mut database = Database::from_env(env);

    let postgres = ConnectionConfig::new(env.string("DATABASE_URL"))
        .initialize("SET search_path TO app, public");

    database.add_connection("postgres", postgres);

    database
}
```

When replacing the default connection in code, set fields such as `max_connections` or `time_precision` on the `ConnectionConfig` if you need values other than the defaults.

PostgreSQL keeps its default `plan_cache_mode` (`auto`), which uses custom plans for the first five runs of a prepared statement and switches to a generic plan when PostgreSQL estimates it is as cheap. That default is right for most applications. If a query on a heavily skewed column, a partial index, or a `LIKE` prefix degrades after repeated executions, you may force custom plans per connection with `initialize("SET plan_cache_mode = 'force_custom_plan'")`. When connecting through a transaction-mode pooler such as PgBouncer, add `statement_cache_capacity=0` to the connection URL (or call `.statement_cache_capacity(0)` on `PostgresOptions`) so Laravel uses unnamed statements.

<a name="short-lived-passwords"></a>
### Short-lived passwords

Some databases log in with a password that expires, such as an [IAM authentication token](https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/UsingWithRDS.IAMDBAuth.html) for Amazon RDS or Aurora, which is valid for 15 minutes, or a password that a secrets manager rotates. Instead of putting the password in `DATABASE_URL`, give the connection a `password_provider`. The pool calls it each time it opens a physical connection, with the host, port, and user that connection logs in to, and logs in with the password it returns:

```rust
use laravel::config::database::{ConnectionConfig, Database};
use laravel::config::{self, Env};

#[config::section]
fn database(env: &Env) -> Database {
    let mut database = Database::from_env(env);

    let postgres = ConnectionConfig::new(env.require::<String>("DATABASE_URL"))
        .password_provider(|request| async move {
            // Retrieve the password from AWS RDS IAM auth, a secrets manager, etc...
            let password = fetch_password(
                &request.host,
                request.port,
                &request.username,
            )
            .await?;

            Ok(password)
        });

    database.add_connection("postgres", postgres).apply_env(env);

    database
}
```

The provider only runs when a connection opens. With an RDS IAM token, a connection that has logged in keeps working after its password expires. SurrealDB can also expire an active session. In that case, the next connection asks the provider for a fresh credential. The connection's `max_lifetime`, 30 minutes by default, still replaces connections as usual, and each replacement asks for a new password. The provider runs within the connection's `acquire_timeout`, and when it returns an error, acquiring the connection fails with that error. Each reader and writer host gets its own request, so a token that's signed for one host isn't used for another. Schema dumps and loads pass the provider's password to `pg_dump`, `psql`, `mysqldump`, and `mysql` as well. SQLite connections don't have a password and refuse a provider. Embedded SurrealDB connections and servers configured with `auth_level=none` also refuse a provider.

For RDS and Aurora IAM authentication, sign tokens inside the provider (for example with `aws-sdk-rds`), leave the password out of `DATABASE_URL`, and require TLS:

```ini
DATABASE_URL=postgres://app@my-db.abc123.us-east-1.rds.amazonaws.com/app?sslmode=verify-full&sslrootcert=/etc/ssl/rds-global-bundle.pem
```

For MySQL or Aurora MySQL IAM authentication, add `enable_cleartext_plugin=true` to the connection URL alongside a TLS mode that encrypts the connection (`ssl-mode=require`, `verify-ca`, or `verify-full`), or call `.enable_cleartext_plugin(true)` on `MySqlOptions`:

```ini
DATABASE_URL=mysql://app@my-db.abc123.us-east-1.rds.amazonaws.com/app?ssl-mode=verify-full&ssl-ca=/etc/ssl/rds-global-bundle.pem&enable_cleartext_plugin=true
```

<a name="raw-queries"></a>
## Running queries

Once your connection is configured, you may run queries with the `db::query!` macro. Write the query in your database's language and wrap any Rust variable in braces. The macro binds each one as a query parameter, so a variable can never inject SQL. This handler finds a user by the ID in the URL, and responds with a `404` when there's no such user:

```rust
use laravel::db;
use laravel::prelude::*;

pub async fn show(Params(id): Params<i64>) -> laravel::Result<String> {
    let user = db::query!("SELECT id, name FROM users WHERE id = {id}")
        .select_one()
        .await?
        .or_abort(404)?;

    let name: String = user.try_get("name")?;

    Ok(name)
}
```

The macro runs the query on your default connection. It doesn't check your schema when you compile. On the SQL drivers, a misspelled column causes an error when the query runs.

On SurrealDB, the macro sends [SurrealQL](#surrealql). To write the same handler, bind a `RecordId` containing the table and key. A [model](models.md#primary-keys) builds this value for you.

```rust
use laravel::db;
use laravel::prelude::*;

pub async fn show(Params(id): Params<i64>) -> laravel::Result<String> {
    let user = db::RecordId::new("users", id);

    db::query!("SELECT VALUE name FROM ONLY {user}")
        .scalar::<String>()
        .await?
        .or_abort(404)
}
```

<a name="running-a-select-query"></a>
### Running a select query

`select` returns every matching row, and `select_one` returns the first, if there is one. Read a row's columns with `try_get`, by name or by zero-based position:

```rust
use laravel::db;

let active = true;

let users = db::query!("SELECT id, name FROM users WHERE active = {active}")
    .select()
    .await?;

for user in users {
    let name: String = user.try_get("name")?;
}
```

Most of the time you'll want rows as structs instead, as [Mapping rows to structs](#mapping-rows-to-structs) shows. When a query returns a single value (like a count), `scalar` returns it directly. It returns `None` when there's no row:

```rust
let count = db::query!("SELECT COUNT(*) FROM users").scalar::<i64>().await?.unwrap_or(0);
```

When calling a stored procedure that returns multiple result sets, use `select_result_sets` to collect each set in order and read its `rows`:

```rust
let account_id = 42;

let sets = db::query!("CALL account_summary({account_id})")
    .select_result_sets()
    .await?;

for row in &sets[0].rows {
    let balance: i64 = row.try_get("balance")?;
}

for row in &sets[1].rows {
    let invoice_id: i64 = row.try_get("id")?;
}
```

<a name="running-insert-update-and-delete-statements"></a>
### Running insert, update, and delete statements

Use the `insert`, `update`, and `delete` methods to execute write statements against the database. Both `update` and `delete` return the number of rows affected by the query:

```rust
use laravel::db;

let (name, email) = ("Taylor", "taylor@example.com");

db::query!("INSERT INTO users (name, email) VALUES ({name}, {email})")
    .insert()
    .await?;

let updated = db::query!("UPDATE users SET votes = 100 WHERE name = {name}")
    .update()
    .await?;

let deleted = db::query!("DELETE FROM users WHERE votes < 10").delete().await?;
```

On SurrealDB, Laravel counts the records returned by the write. Use `UPDATE … RETURN AFTER` or `DELETE … RETURN BEFORE` when you need a count. `RETURN NONE` suppresses the result, so use `statement` when you don't need the count.

To get the new row's ID back, see [Returning inserted IDs and rows](#typed-and-bulk-returning-writes). For statements that return nothing (like `DROP TABLE`), use `statement`:

```rust
db::query!("DROP TABLE users").statement().await?;
```

To run multiple statements separated by semicolons, use `unprepared`. Because it sends the SQL directly as written without preparing it, it cannot bind values and returns an error if the query contains any captured variables:

```rust
db::query!(
    "CREATE TABLE audit_logs (id INTEGER PRIMARY KEY, message TEXT);
     CREATE INDEX audit_logs_message_index ON audit_logs (message);"
)
.unprepared()
.await?;
```

<a name="captured-bindings"></a>
### Binding values

A capture may name a variable or a field (`{email}`, `{user.id}`, or `{form.address.city}`). The macro borrows each one, so you can keep using your variables afterward. It accepts only names and fields, so compute anything else (like a method call) into a variable first.

To match against a list, spread a `Vec`, array, or slice with `{...name}`. It binds one parameter per item:

```rust
use laravel::db;

let roles = vec!["admin", "editor"];

let users = db::query!("SELECT * FROM users WHERE role IN ({...roles})")
    .select()
    .await?;
```

An empty list returns an error without running the query, so check for one first when the list comes from input. Place captures outside SQL quotes and comments, and write a literal brace as `{{` or `}}`.

> [!NOTE]
> On PostgreSQL, string, `Ulid`, JSON, and `Vector` bindings leave their SQL type for PostgreSQL to infer so native enums, `citext`, and `char(n)` indexes work without casts. When a raw SQL expression gives PostgreSQL no column or operator to infer the type from, such as `concat('%', {search}, '%')` or `({status} IS NULL OR status = {status})`, cast the placeholder in SQL:
>
> ```rust
> let search = "taylor";
>
> let users = db::query!(
>     "SELECT * FROM users WHERE name ILIKE concat('%', {search}::text, '%')"
> )
> .select()
> .await?;
> ```

<a name="bulk-row-expansion"></a>
#### Inserting many rows

On the SQL drivers, you can insert a collection in one statement by expanding it with `{...users(name, email)}`. The expansion writes one parenthesized row per item, binding the fields you list:

```rust
use laravel::db;

struct NewUser {
    name: String,
    email: String,
}

let users = vec![
    NewUser { name: "Taylor".into(), email: "taylor@example.com".into() },
    NewUser { name: "Jess".into(), email: "jess@example.com".into() },
];

let inserted = db::query!("INSERT INTO users (name, email) VALUES {...users(name, email)}")
    .insert()
    .await?;

let count = inserted.rows_affected();
```

Put the expansion directly after `VALUES`, without parentheses around it. Each field is a parameter, and PostgreSQL and MySQL allow 65,535 parameters in one query, while SQLite allows 32,766. Insert a larger collection in chunks.

On SurrealDB, use the [query builder](queries.md#inserts) to insert an array of rows. Give each row the same fields. The driver needs the field names and rejects the SQL row expansion above.

```rust
use laravel::db::{self, values};

db::table("books")
    .insert([
        values! { title: "The Night Sky" },
        values! { title: "A Guide to the Moon" },
    ])
    .await?;
```

<a name="mapping-rows-to-structs"></a>
### Mapping rows to structs

To map rows into your own structs, derive `db::FromRow` and call `select_as` or `select_one_as`. Fields map to columns by name, and `#[db(rename = "...")]` maps a field to a column with another name:

```rust
use laravel::db;

#[derive(Debug, db::FromRow)]
struct Subscriber {
    id: i64,
    #[db(rename = "email_address")]
    email: String,
    nickname: Option<String>,
}

let id = 42;

let subscriber: Option<Subscriber> =
    db::query!("SELECT id, email_address, nickname FROM subscribers WHERE id = {id}")
        .select_one_as()
        .await?;

let subscribers = db::query!("SELECT id, email_address, nickname FROM subscribers")
    .select_as::<Subscriber>()
    .await?;
```

Mapping ignores extra columns. A missing column, or a NULL in a field that isn't an `Option`, returns an error. To read one column from every row, map each row to the column's type:

```rust
let ids = db::query!("SELECT id FROM users WHERE active").select_as::<i64>().await?;
```

`#[db(json)]` decodes a JSON column into any field that implements `Deserialize`. On an `Option` field, both SQL NULL and JSON `null` read as `None`:

```rust
#[derive(db::FromRow)]
struct User {
    id: i64,
    #[db(json)]
    roles: Vec<String>,
    #[db(json)]
    preferences: Option<serde_json::Value>,
}
```

To map a column into a single-field wrapper struct, derive `Newtype`, which the [prelude](prelude.md) imports. The struct then binds and decodes as the value it wraps, so it works as a `FromRow` field and as a [model](models.md) column:

```rust
use laravel::db;
use laravel::prelude::*;

#[derive(Debug, Newtype)]
struct Email(String);

#[derive(Debug, db::FromRow)]
struct Subscriber {
    id: i64,
    email: Email,
}
```

For custom conversions, such as parsing an IANA timezone name from a text column into a `TimeZone`, implement `db::Decode`. `index` is the column's zero-based position in the row, which you can pass to `row.try_get` to read the underlying database value:

```rust
use laravel::db::{Decode, Row};
use laravel::time::tz::TimeZone;

struct UserTimeZone(TimeZone);

impl Decode for UserTimeZone {
    fn decode(row: &Row, index: usize) -> laravel::Result<Self> {
        let name: String = row.try_get(index)?;

        Ok(Self(TimeZone::get(&name)?))
    }
}
```

<a name="typed-and-bulk-returning-writes"></a>
### Returning inserted IDs and rows

To retrieve the integer ID of a newly inserted row, call `insert_returning_id`. Include `RETURNING id` on PostgreSQL and SQLite or `RETURN VALUE id` on SurrealDB. On MySQL and MariaDB, omit the clause and Laravel automatically reads the auto-increment ID.

```rust
use laravel::db;

let name = "Taylor";

let id: Option<i64> = db::query!("INSERT INTO users (name) VALUES ({name}) RETURNING id")
    .insert_returning_id()
    .await?;
```

To get whole rows back from a write, write a `RETURNING` clause and use one of the returning methods. The `_as` methods map the rows with `db::FromRow`:

```rust
#[derive(db::FromRow)]
struct User {
    id: i64,
    name: String,
}

let (id, name) = (42, "Taylor Otwell");

let user = db::query!("UPDATE users SET name = {name} WHERE id = {id} RETURNING id, name")
    .update_returning_as::<User>()
    .await?;
```

| Statement | First row, as `Option<T>` | Every row, as `Vec<T>` |
| --- | --- | --- |
| `INSERT` | `insert_returning_as` | `insert_returning_all_as` |
| `UPDATE` | `update_returning_as` | `update_returning_all_as` |
| `DELETE` | `delete_returning_as` | `delete_returning_all_as` |

Each method also has a raw variant without the `_as` suffix (`insert_returning` or `update_returning_all`), which returns `Row` values you can read with `try_get`:

```rust
if let Some(row) = db::query!(
    "UPDATE users SET name = {name} WHERE id = {id} RETURNING id, name"
)
.update_returning()
.await?
{
    let updated_name: String = row.try_get("name")?;
}
```

PostgreSQL and SQLite support `RETURNING` on `INSERT`, `UPDATE`, and `DELETE`, MariaDB supports it on `INSERT` and `DELETE`, and MySQL does not support `RETURNING`. On SurrealDB, use [`RETURN AFTER` or `RETURN BEFORE`](#surrealql).

<a name="json-collections-and-identifiers"></a>
### JSON columns

To store a custom Rust type as JSON, derive `db::Json` alongside Serde's traits. Bind it in queries as a standard parameter and read it back with `try_get` or as a `FromRow` field:

```rust
use laravel::db;
use laravel::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, db::Json)]
struct Preferences {
    theme: String,
    notifications: bool,
}

let id = 42;
let preferences = Preferences { theme: "dark".into(), notifications: true };

db::query!("UPDATE users SET preferences = {preferences} WHERE id = {id}")
    .update()
    .await?;

let row = db::query!("SELECT preferences FROM users WHERE id = {id}")
    .select_one()
    .await?
    .or_abort(404)?;

let preferences: Preferences = row.try_get("preferences")?;
```

A `Vec` or other collection captured as `{roles}` binds as a single JSON value, while `{...roles}` spreads it into one parameter per item. PostgreSQL and MySQL store JSON in native JSON columns, and SQLite stores it as text. On SurrealDB, you can [query nested fields](#surrealdb-documents) directly. Pass `db::RecordId` for a link or `Vec<db::RecordId>` for a list of links to preserve their native types.

<a name="enums-and-ip-addresses"></a>
### Enums, UUIDs, and IP addresses

To store an enum without fields as text, derive `Enum`, which the [prelude](prelude.md) imports. It uses the same names as Serde, so `#[serde(rename_all)]` and `#[serde(rename)]` decide what's stored:

```rust
use laravel::db;
use laravel::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
enum Status {
    PendingReview,
    Active,
}

let id = 42;
let status = Status::PendingReview;

db::query!("UPDATE posts SET status = {status} WHERE id = {id}")
    .update()
    .await?;
```

This stores `pending_review`. Reading a string that matches no variant returns an error. For enums whose variants hold data, derive `db::Json` instead and store them in a JSON column (`table.json("payment_method")` or `table.jsonb("payment_method")`):

```rust
use laravel::db;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, db::Json)]
enum PaymentMethod {
    Card { last4: String },
    BankTransfer,
}

let id = 42;
let method = PaymentMethod::Card { last4: "4242".into() };

db::query!("UPDATE orders SET payment_method = {method} WHERE id = {id}")
    .update()
    .await?;
```

For UUIDs and ULIDs, use `laravel::str::Uuid` and `laravel::str::Ulid`. A `Uuid` binds as a native UUID on PostgreSQL and SurrealDB and as text on MySQL, MariaDB, and SQLite, and a `Ulid` always binds as text. `IpAddr` binds as text too, so store it in a text column, as the schema builder's `ip_address` column does:

```rust
use std::net::IpAddr;

use laravel::db;
use laravel::str::{self, Ulid, Uuid};

let id: Uuid = str::uuid();
let trace_id: Ulid = str::ulid();
let ip_address: IpAddr = "203.0.113.7".parse()?;

db::query!(
    "INSERT INTO logins (id, trace_id, ip_address) VALUES ({id}, {trace_id}, {ip_address})"
)
.insert()
.await?;
```

<a name="dates-and-timestamps"></a>
### Dates and timestamps

Dates and times use the types in [`laravel::time`](time.md):

```rust
use laravel::db;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::civil::Date;

let id = 42;
let ships_on: Date = "2026-11-20".parse()?;
let paid_at = laravel::now().timestamp();

db::query!("UPDATE orders SET ships_on = {ships_on}, paid_at = {paid_at} WHERE id = {id}")
    .update()
    .await?;

let order = db::query!("SELECT ships_on, paid_at FROM orders WHERE id = {id}")
    .select_one()
    .await?
    .or_abort(404)?;

let paid_at: Option<Timestamp> = order.try_get("paid_at")?;
```

| Rust type | What it holds | PostgreSQL | MySQL | SQLite | SurrealDB |
| --- | --- | --- | --- | --- | --- |
| `time::civil::Date` | A calendar date | `DATE` | `DATE` | Text | `date` |
| `time::civil::Time` | A time of day | `TIME` | `TIME` | Text | `time` |
| `time::civil::DateTime` | A date and time, without a timezone | `TIMESTAMP` | `DATETIME` | Text | `timestamp` |
| `time::Timestamp` | An instant | `TIMESTAMPTZ` or `TIMESTAMP` | `TIMESTAMP` or `DATETIME` | Text | `datetime` |

Laravel stores times in UTC, so a `Timestamp` field reads the schema builder's `timestamps()` columns on every database, even though some of those columns have no timezone. On SurrealDB, `timestamp` holds a civil date and time and `datetime` holds an instant. See [time precision](#time-precision) when binding subsecond values.

<a name="decimals"></a>
### Decimals

For exact decimals such as prices or account balances, use `laravel::numeric::Decimal` rather than floating-point numbers:

```rust
use laravel::db;
use laravel::numeric::Decimal;
use laravel::prelude::*;

let id = 42;
let subtotal: Decimal = "149.99".parse()?;
let tax: Decimal = "12.37".parse()?;
let total = (&subtotal + &tax).round(2);

db::query!("UPDATE orders SET total = {total} WHERE id = {id}")
    .update()
    .await?;

let order = db::query!("SELECT total FROM orders WHERE id = {id}")
    .select_one()
    .await?
    .or_abort(404)?;

let total: Decimal = order.try_get("total")?;
```

`Decimal` supports standard arithmetic (`+`, `-`, `*`, `/`), comparisons, and rounding helpers like `.round(2)` and `.with_scale(2)`. Borrow operands like `&subtotal + &tax` when you want to reuse them afterward.

`Decimal` maps to `NUMERIC` on PostgreSQL, `DECIMAL` on MySQL, `NUMERIC` or text on SQLite, and `decimal` on SurrealDB. Parse decimals from strings rather than floats so they preserve every digit. Because SQLite has no native exact decimal type and stores fractional `NUMERIC` values as floating-point numbers (roughly 15 digits of precision), store higher-precision decimals in a text column on SQLite.

<a name="scalars-streaming-and-multiple-results"></a>
### Streaming results

`select` loads every matching row into memory at once, which can exhaust memory when processing large tables like a full subscriber list. To process rows one at a time, call `each` with an async closure; iteration stops immediately on the first error:

```rust
use laravel::db;

db::query!("SELECT email FROM subscribers").each(async |row| {
    let email: String = row.try_get("email")?;

    // Send the newsletter...

    Ok(())
}).await?;
```

With SurrealDB 4.1.2, the embedded engines can stream rows as they are read. Over WebSocket and HTTP, the SDK buffers the result before `each` or `cursor` yields the first row. Use [`chunk_by_id` or `lazy_by_id`](queries.md#chunking-and-streaming) to bound each request.

`each` keeps a connection from the pool until it finishes, so keep slow work out of the closure. The closure can't change variables outside it. To collect rows, keep a running total, or stop early, use `cursor`, which returns a stream of rows:

```rust
use laravel::db;
use laravel::stream::TryStreamExt;

let mut cursor = db::query!("SELECT id, email FROM subscribers ORDER BY id").cursor();
let mut sent = 0;

while let Some(row) = cursor.try_next().await? {
    let email: String = row.try_get("email")?;

    // Send the newsletter...

    sent += 1;
}
```

To map each streamed row directly into a struct deriving `db::FromRow`, use `cursor_as`:

```rust
use laravel::db;
use laravel::stream::TryStreamExt;

#[derive(db::FromRow)]
struct Subscriber {
    id: i64,
    email: String,
}

let mut cursor = db::query!("SELECT id, email FROM subscribers ORDER BY id")
    .cursor_as::<Subscriber>();

while let Some(subscriber) = cursor.try_next().await? {
    tracing::info!(id = subscriber.id, email = %subscriber.email, "Processing subscriber");
}
```

<a name="metadata-errors-and-escaping"></a>
### Handling errors

Query failures return standard `laravel::Error` values, so propagating them with `?` from a handler produces a `500` response. On the SQL drivers, each error message includes the database error, connection name, driver, and SQL query (for example, `no such table: subscribers (Connection: primary, Driver: SQLite, SQL: INSERT INTO subscribers (email) VALUES (?))`). Bound values are omitted from the message, and the error tracks the call site that built the query. To handle specific constraint failures, like a duplicate email address, inspect the error with `db::is_unique_violation`:

```rust
use laravel::db;
use laravel::prelude::*;

#[laravel::input]
#[validate(anyone)]
pub struct Subscribe {
    #[validate(required, email)]
    email: String,
}

pub async fn subscribe(
    Valid(Subscribe { email }): Valid<Subscribe>,
) -> laravel::Result<Redirect> {
    match db::query!("INSERT INTO subscribers (email) VALUES ({email})").insert().await {
        Ok(_) => {}
        Err(error) if db::is_unique_violation(&error) => {
            // Already subscribed...
        }
        Err(error) => return Err(error),
    }

    Ok(Redirect::back())
}
```

Laravel provides helpers to classify common database errors across PostgreSQL, MySQL, MariaDB, SQLite, and SurrealDB.

| Helper | Matches |
| --- | --- |
| `db::is_unique_violation(&error)` | Unique or primary key constraint violation |
| `db::is_foreign_key_violation(&error)` | Foreign key constraint violation |
| `db::is_check_violation(&error)` | `CHECK` constraint violation |
| `db::is_lost_connection(&error)` | Dropped connection, server restart, or failed-over read-only primary |

On SurrealDB, Laravel [redacts the query](#surrealql). An explicit `THROW` keeps its original message. Duplicate record IDs and unique index conflicts count as unique violations. A failed `ASSERT` counts as a check violation and `ON DELETE REJECT` counts as a foreign key violation. A required field that rejects `NONE` or `NULL` can report `db::ErrorKind::NotNullViolation`. Where SurrealDB 4.1 doesn't identify a specific constraint, Laravel recognizes the corresponding engine messages. Ambiguous errors keep `db::ErrorKind::Other`.

On the SQL drivers, if Laravel loses the connection while running a query, it reconnects and tries the query once more. This applies to both reads and writes, except for cursors and queries inside a transaction.

If the database commits a write before the connection drops, the retry can apply it twice. For example, to prevent duplicate orders, give each order a unique reference and enforce it with a unique index.

Laravel never replays a SurrealQL query after a lost connection. A query that returns rows may already have written to the database.

<a name="transactions"></a>
## Transactions

When transferring funds between two accounts, both updates must succeed or fail together. Use `db::transaction` to run an async closure inside a database transaction on the default connection; Laravel commits automatically when the closure returns `Ok` and rolls back on error:

```rust
use laravel::db;

let (from, to, amount) = (1_i64, 2_i64, 25_i64);

db::transaction(async |tx| {
    db::query!(tx, "UPDATE accounts SET balance = balance - {amount} WHERE id = {from}")
        .update()
        .await?;

    db::query!(tx, "UPDATE accounts SET balance = balance + {amount} WHERE id = {to}")
        .update()
        .await?;

    Ok(())
})
.await?;
```

The closure may borrow your variables and return a value, which `db::transaction` returns after the commit:

```rust
let order_id: i64 = db::transaction(async |tx| {
    let order_id = db::query!(
        tx,
        "INSERT INTO orders (user_id, total) VALUES ({user_id}, {total}) RETURNING id"
    )
        .insert_returning_id()
        .await?
        .expect("inserted order ID");

    db::query!(tx, "INSERT INTO order_items (order_id, sku) VALUES ({order_id}, {sku})")
        .insert()
        .await?;

    Ok(order_id)
})
.await?;
```

To run a transaction on another connection, call `transaction` on that connection: `db::connection("reporting")?.transaction(async |tx| { .. })`.

Inside the closure, every query on the transaction's connection joins the transaction, even queries that don't go through `tx`. A helper function can run a plain `db::query!` or a model query and still see uncommitted rows, and its writes roll back with yours. The database session, cache, and queue stores, the `unique` and `exists` [validation rules](validation.md#database-records), and awaited listeners all participate in the active transaction.

On the SQL drivers, calling `db::transaction` inside another transaction's closure creates a savepoint. When the inner closure fails, only its writes roll back, and the outer transaction carries on. A function may wrap its own writes in `db::transaction`, and it works the same whether or not you call it inside your transaction. [SurrealDB](#surrealql) has no savepoints. Use the current transaction for nested work on that connection.

To check whether a transaction is open on the default connection, call `db::in_transaction()`. To check another connection, call `in_transaction()` on that connection.

A few queries behave differently inside a transaction:

- A query from a task started with `task::spawn` fails, because the task could outlive the transaction. Await the work inside the transaction instead, or start it after the commit.
- To keep an audit entry even if the transaction rolls back, write it using `db::default_connection()?.outside_transaction()`. On SQLite, write the entry before or after the transaction instead. Laravel takes the write lock as soon as the transaction begins on a writable SQLite connection.
- On MySQL and SQLite, a query inside an `each` closure fails, because the cursor holds the transaction's connection. Read the rows with `select` first.
- MySQL commits the transaction when it runs a statement that changes a table (`CREATE TABLE`, for example), so keep schema changes out of transactions.

<a name="retrying-concurrency-failures"></a>
### Handling deadlocks

Under high concurrency, two transactions can deadlock and cause the database to abort one of them. `transaction_with_attempts` retries the closure automatically when a deadlock or MySQL/SQLite lock wait timeout occurs, up to the total number of attempts specified:

```rust
use laravel::db;

let id = 42_i64;

db::transaction_with_attempts(3, async |tx| {
    db::query!(tx, "UPDATE accounts SET balance = balance + 1 WHERE id = {id}")
        .update()
        .await?;

    Ok(())
})
.await?;
```

On SurrealDB, `transaction_with_attempts` retries a confirmed write conflict. A lost reply during commit leaves the outcome unknown, so Laravel returns the error without replaying the transaction. See [Running SurrealQL](#surrealql) for an example.

Each attempt runs a fresh copy of the closure, so the closure must be `Clone`. It may borrow your variables, but not change them. Other errors (like a constraint violation) don't retry. Keep side effects that can't run twice, including sending an email, out of the closure, and register them as [after-commit work](#after-commit-work-from-business-logic) instead.

<a name="after-commit-work-from-business-logic"></a>
### After-commit work

Some work should happen only once the data it describes is committed, such as sending an order confirmation. `db::after_commit` registers that work from anywhere inside a transaction, without passing the transaction around. This function records an order, and logs it once the order is committed:

```rust
use laravel::db;

pub async fn place_order(user_id: i64, total: i64) -> laravel::Result<()> {
    db::query!("INSERT INTO orders (user_id, total) VALUES ({user_id}, {total})")
        .insert()
        .await?;

    db::after_commit(async move || {
        tracing::info!(user_id, "Order placed");

        Ok(())
    })
    .await
}

db::transaction(async |_| place_order(1, 4_999).await).await?;
```

When no transaction is active, the callback runs immediately. If the transaction rolls back, Laravel discards it. Inside a nested savepoint, the callback waits until the outermost transaction commits.

The callback runs after the connection is released, so it may query the committed data. Its closure must own what it captures, which is why the example uses `async move`. If the callback fails, `db::transaction` returns an `AfterCommitError`, while the committed data remains saved.

After-commit callbacks are held in memory, so they are lost if the process stops before they run. For durable follow-up work, [dispatch a queued job](queues.md) instead. Jobs dispatched inside a transaction automatically wait for the commit, and so do [events](events.md#database-transactions), except for listeners marked `at_dispatch`.

<a name="observing-a-transaction"></a>
### Observing a transaction

Sometimes you need to know whether a transaction committed or rolled back, such as recording metrics or writing an audit log. Call `db::observe_transaction()` inside a transaction to get a `TransactionObserver` you can await in a [background task](tasks.md#managed-background-work):

```rust
use laravel::db::{self, TransactionOutcome};
use laravel::task;

pub fn track_order_outcome(order_id: i64) -> laravel::Result<()> {
    let Some(observer) = db::observe_transaction() else {
        return Ok(());
    };

    task::background(async move {
        match observer.wait().await {
            TransactionOutcome::Committed => {
                tracing::info!(order_id, "Order committed");
            }
            TransactionOutcome::RolledBack => {
                tracing::warn!(order_id, "Order rolled back");
            }
            TransactionOutcome::Unknown => {
                tracing::warn!(order_id, "Order outcome unknown");
            }
        }

        Ok(())
    })
}
```

`db::observe_transaction()` returns `None` outside a transaction. If you're [managing the transaction yourself](#managing-a-transaction-yourself), call `transaction.observe()` directly.

`observer.wait().await` resolves once the transaction finishes and its connection returns to the pool. It yields `Committed` when the outermost transaction commits, `RolledBack` when it rolls back or is dropped, and `Unknown` if the connection drops before the database replies. Don't call `observer.wait().await` inside the transaction you're observing, since the transaction can't finish until its closure returns.

To check whether a transaction has finished without waiting, call `observer.outcome()`:

```rust
if let Some(outcome) = observer.outcome() {
    // The transaction has already finished...
}
```

<a name="managing-a-transaction-yourself"></a>
### Managing a transaction yourself

`db::transaction` commits and rolls back for you, and it's the right choice for most code. When you need to decide yourself when to commit or roll back, call `db::begin`, or `begin` on a connection. On the SQL drivers, calling `begin` on a transaction creates a savepoint. SurrealDB rejects a nested `begin` and leaves the outer transaction open.

```rust
use laravel::db;

let mut transaction = db::begin().await?;

db::query!(transaction, "INSERT INTO notes (body) VALUES ('Keep this note')")
    .insert()
    .await?;

let mut savepoint = transaction.begin().await?;

db::query!(savepoint, "INSERT INTO notes (body) VALUES ('Discard this note')")
    .insert()
    .await?;

savepoint.rollback().await?;

transaction.commit().await?;
```

Dropping a transaction you haven't committed rolls it back. Queries that don't go through the transaction, and `db::after_commit`, join it only inside `transaction.scope(async |tx| { .. })`.

<a name="driver-neutral-connections"></a>
## Using multiple connections

`db::query!` runs on your default connection. To run a query on another, look the connection up by name with `db::connection` and pass it before the SQL:

```rust
use laravel::db;

let reporting = db::connection("reporting")?;
let month = "2026-10";

let totals = db::query!(
    reporting,
    "SELECT region, SUM(total) FROM sales WHERE month = {month} GROUP BY region"
)
.select()
.await?;
```

`db::default_connection()` returns the default connection. Connection handles are cheap to clone and do not open a pool until the first query runs. Because Laravel does not translate raw SQL across database engines, you can match on `connection.driver()` when writing database-specific SQL. If you enable SurrealDB, include its dialect in the match. For example, you can ask the connection itself for the server version on SurrealDB.

```rust
use laravel::db::{self, Driver};

let connection = db::default_connection()?;

let version = match connection.driver() {
    Driver::SurrealDb => Some(connection.server_version().await?),
    Driver::Postgres => db::query!(connection, "SELECT version()")
        .scalar::<String>()
        .await?,
    Driver::MySql | Driver::MariaDb => db::query!(connection, "SELECT VERSION()")
        .scalar::<String>()
        .await?,
    Driver::Sqlite => db::query!(connection, "SELECT sqlite_version()")
        .scalar::<String>()
        .await?,
};
```

<a name="scoped-default-connections"></a>
### Scoped default connections

Some applications keep each tenant in its own database, so every query in a request must go to that tenant's connection. `db::using_connection` changes the default connection while a future runs, for every query inside it, including the query builder's and your models':

```rust
use laravel::db;

db::using_connection("tenant_42", async {
    let count = db::query!("SELECT COUNT(*) FROM projects").scalar::<i64>().await?;

    // ...

    Ok::<_, laravel::Error>(())
})
.await?;
```

The default goes back to the previous one when the future finishes. Tasks you start with `task::spawn` inherit the override, but raw Tokio tasks don't.

<a name="laziness-and-dynamic-connections"></a>
### Adding connections at runtime

You can register and remove named connections at runtime by injecting `DatabaseManager`. Calling `add_connection` registers a connection lazily without opening its pool until the first query runs, and `remove_connection` unregisters it and closes its pool once active queries finish:

```rust
use laravel::config::database::ConnectionConfig;
use laravel::container::Inject;
use laravel::db::DatabaseManager;

pub async fn connect_shard(database: Inject<DatabaseManager>, shard: &str, url: String) {
    database.add_connection(shard, ConnectionConfig::new(url));
}

pub async fn disconnect_shard(database: Inject<DatabaseManager>, shard: &str) {
    database.remove_connection(shard);
}
```

Registered connections remain in `DatabaseManager` until removed, so keep the number of named connections bounded. For one-off or temporary connections, such as importing from a customer-supplied database, call `database.connect` instead to create an unregistered connection whose pool closes automatically when the handle drops:

```rust
use laravel::config::database::ConnectionConfig;
use laravel::container::Inject;
use laravel::db::{self, DatabaseManager};

pub async fn import_from(
    database: Inject<DatabaseManager>,
    url: String,
) -> laravel::Result<i64> {
    let external = database.connect(ConnectionConfig::new(url))?;

    let count = db::query!(external, "SELECT COUNT(*) FROM customers")
        .scalar::<i64>()
        .await?
        .unwrap_or(0);

    Ok(count)
}
```

<a name="read-and-write-connections"></a>
## Read and write connections

As your traffic grows, you may want to send `SELECT` statements to read replicas and every write to your primary database. List your replicas' hosts in `DB_READ_HOSTS`, separated by commas:

```ini
DATABASE_URL=postgres://app:secret@primary.internal/app
DB_READ_HOSTS=replica-1.internal,replica-2.internal:5433
```

Each replica connects with `DATABASE_URL`'s credentials, database, and options, and changes only the host, and the port when you give one. Laravel picks a replica at random for each new connection.

Sometimes a replica needs its own credentials (for example, a read-only user) or a different database name. For that replica, list its full URL instead of its host, and Laravel uses the URL as written. You may mix both forms in one list:

```ini
DATABASE_URL=postgres://app:secret@primary.internal/app
DB_READ_HOSTS=replica-1.internal,postgres://reader:secret@replica-2.internal/app
```

If your provider gives the primary its own URL (like a writer endpoint that fails over to a new primary), set it in `DB_WRITE_URL`. Writes and transactions then use `DB_WRITE_URL`, while host-only replicas still take their credentials, database, and options from `DATABASE_URL`:

```ini
DATABASE_URL=postgres://app:secret@db.internal/app
DB_WRITE_URL=postgres://app:secret@writer.db.internal/app
DB_READ_HOSTS=reader-1.db.internal,reader-2.db.internal
```

Every URL on a connection must use the same database driver, so you can't pair a PostgreSQL writer with MySQL replicas. Tests that refresh the database still create their databases from `DATABASE_URL`.

These variables configure the default connection. To give another connection replicas, or to configure them in code, give the connection a `read` endpoint, and optionally a `write` endpoint, in `src/config/database.rs`:

```rust
use laravel::config::database::{ConnectionConfig, Endpoint};

database.add_connection(
    "reporting",
    ConnectionConfig::new("postgres://app:password@reporting/app")
        .read(Endpoint::hosts(["reporting-replica-1", "reporting-replica-2"])),
);
```

`Endpoint::hosts` keeps the connection's credentials, database, and options, and changes only the host. To connect with other credentials, use `Endpoint::new(url)` instead. To read a list in the same format as `DB_READ_HOSTS` from a variable of your own, use `env.get::<Endpoint>("REPORTING_READ_HOSTS")`.

When you configure the default connection in code and call `apply_env`, each of these variables that's set replaces the setting it names, and the connection keeps the settings whose variables aren't set.

Laravel normally routes each query by the method that runs it. `select`, `select_one`, `scalar`, and cursors read from a replica. Writes, the returning methods, and every query in a transaction use the writer: `DB_WRITE_URL` when it's set, and `DATABASE_URL` otherwise. Raw queries, the query builder, and models all follow these rules.

A SurrealQL query can return rows and still write to the database. Laravel sends possible writes to the writer, including queries that call a user-defined function or advance a sequence. For example, the [book update](#surrealql) uses `scalar` to read the new count, but it runs on the writer even outside a transaction.

Replicas can lag briefly behind the writer. So once a request, queued job, or console command writes to the connection, subsequent reads use the writer for the remainder of that request, job, or command, and it always reads its own writes. If you'd rather keep those reads on the replicas, set `DB_STICKY` to `false`, or call `.sticky(false)` on a connection you configure in code. To force a single query onto the writer (for example, reading a row written by another request), call `use_write_connection`:

```rust
use laravel::db;

let id = 42_i64;

let order = db::query!("SELECT * FROM orders WHERE id = {id}")
    .use_write_connection()
    .select_one()
    .await?;
```

To send every read to the writer for the rest of the request, call `use_write_connection_when_reading(true)` on the connection.

<a name="preventing-stale-database-reads"></a>
### Preventing stale reads across requests

If a user updates a post and then reloads the page, a read replica may still show the old title. The `sticky` option ends when the update request ends. To send the user's next requests to the writer while replicas catch up, append `PreventStaleDatabaseReads` to the `web` middleware group in `src/app.rs`:

```rust
use laravel::http::middleware::PreventStaleDatabaseReads;

.with_middleware(|middleware, _| {
    middleware.web(|web| {
        web.append(PreventStaleDatabaseReads::default());
    });
})
```

For two seconds after a write to the default connection, the middleware sends reads on that connection to the writer for requests in the same session. If your replicas need more time, pass a duration instead:

```rust
use laravel::time::ToSpan;

web.append(PreventStaleDatabaseReads::new(5.seconds()));
```

The middleware must run after `StartSession`. When you use the database session driver, Laravel loads the session from the writer even before the middleware runs. Reads from other sessions and on other connections keep their usual routing.

<a name="query-diagnostics"></a>
## Listening for queries

To see each query your application runs (for example, to log slow ones), register a listener with `db::listen`. Do it in a `booted` callback in `src/app.rs`, or in a service provider's `boot` method:

```rust
use laravel::db;
use laravel::time::ToSpan;

.booted(async |_| {
    db::listen(|query| {
        if query.elapsed > 500.milliseconds() {
            let types: Vec<_> = query
                .bindings
                .iter()
                .map(|binding| binding.type_name)
                .collect();

            tracing::warn!(
                connection = %query.connection,
                sql = %query.sql,
                bindings = ?types,
                elapsed = %query.elapsed,
                location = %query.location,
                "Slow query",
            );
        }
    });
})
```

The listener receives a `QueryInfo` for every successful query across all connections, including the begins, commits, rollbacks, and savepoints of [transactions](#transactions), exposing `connection`, `sql`, `elapsed`, `location`, and `bindings`. Each entry in `query.bindings` provides the parameter's Rust `type_name` while leaving `value` as `None` by default so passwords and tokens stay out of your logs.

<a name="testing"></a>
## Testing

Tests that touch the database need tables to query and a clean slate each time. New applications call [`refresh_database`](testing.md#refreshing-the-database) in `src/testing.rs` so each test starts from your migrations. On the SQL drivers, the test rolls back when it ends. On [SurrealDB](#surrealdb-books), Laravel discards the isolated in-memory store, so you can test real commits. For a complete overview of database assertions, seeding, and refreshing the database in tests, see [testing the database](testing.md#testing-the-database).
