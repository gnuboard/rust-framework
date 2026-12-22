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
- [Check constraints](#check-constraints)
- [Vector columns](#vector-columns)
- [Changing large tables](#changing-large-tables)
- [Creating and dropping databases](#creating-and-dropping-databases)
- [Inspecting the schema](#inspecting-the-schema)

<a name="introduction"></a>
## Introduction

Every database engine uses slightly different DDL syntax for `CREATE TABLE` and `ALTER TABLE`, so raw schema SQL written for PostgreSQL may fail against the SQLite database used in local tests. Laravel's schema builder lets you define tables, columns, and indexes once in Rust while generating database-specific SQL for PostgreSQL, MySQL, MariaDB, and SQLite.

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

<a name="changing-tables"></a>
### Changing tables

To modify an existing table, call `alter` with the table name and a `Blueprint` closure. Defining columns inside `alter` adds them to the table, while methods such as `rename_column` and `drop_column` modify existing columns:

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

Use `rename` to rename an existing table, and `drop` or `drop_if_exists` to remove a table and its data:

```rust
tx.schema().rename("posts", "articles").await?;
tx.schema().drop("articles").await?;
tx.schema().drop_if_exists("drafts").await?;
```

Calling `drop` returns an error if the table does not exist, while `drop_if_exists` succeeds silently. Because renaming a table does not rename its existing indexes or foreign keys (such as `posts_user_id_foreign`), reference them by their original names if you drop them in a later migration.

<a name="table-options"></a>
### Table options

You may configure these table options inside `create`. MySQL and MariaDB honor all of them, while other databases ignore options they do not support:

| Method | Effect |
| --- | --- |
| `table.temporary()` | Creates a temporary table, which only this database session sees |
| `table.engine("InnoDB")` | Sets the MySQL and MariaDB storage engine |
| `table.charset("utf8mb4")` | Sets the MySQL and MariaDB default character set |
| `table.collation("utf8mb4_unicode_ci")` | Sets the MySQL and MariaDB default collation |
| `table.comment("Blog posts")` | Adds a comment on PostgreSQL, MySQL, and MariaDB. It works in `alter` too |

To give every table that a connection creates the same character set, collation, or engine, set them once on the connection with `SchemaOptions` in `src/config/database.rs`, as Laravel's `charset`, `collation`, and `engine` connection settings do. A table's own `charset`, `collation`, or `engine` still comes first. `SchemaOptions::string_length` sets the length of `string` and `char` columns that don't set one, as Laravel's `Schema::defaultStringLength` does:

```rust
use laravel::config::database::{ConnectionConfig, SchemaOptions};

database.add_connection(
    "legacy",
    ConnectionConfig::new("mysql://app@10.0.0.5/legacy").schema(
        SchemaOptions::new()
            .string_length(191)
            .charset("utf8mb4")
            .collation("utf8mb4_unicode_ci"),
    ),
);
```

Laravel's PHP schema builder makes `timestamp` columns MySQL and MariaDB `timestamp` columns, which hold the years 1970 to 2038 and convert values through the session's time zone. To make the same columns, such as for tables that must match a schema a PHP application made, set `.timestamp_type(TimestampType::Timestamp)` on `SchemaOptions`. `date_time` columns stay `datetime`.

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
| `char`, `string` | Text of up to 255 characters, or the connection's [`string_length`](#table-options). Set another length with `.length(n)` |
| `tiny_text`, `text`, `medium_text`, `long_text` | Longer text. Only MySQL and MariaDB distinguish the sizes |
| `enumeration(name, ["draft", "published"])` | Text restricted to the listed allowed values |
| `set(name, values)` | A MySQL and MariaDB `set` |
| `json`, `jsonb` | A JSON document. Only PostgreSQL distinguishes `jsonb` |
| `date`, `time`, `time_tz` | A calendar date or a time of day. Only PostgreSQL stores the time zone of `time_tz` |
| `date_time` | A wall-clock date and time without a time zone, such as an appointment at 9:00 wherever it takes place |
| `timestamp` | A moment in time, which Laravel writes in UTC: `timestamp` on PostgreSQL, and `datetime` on MySQL, MariaDB, and SQLite, unless the connection's [`timestamp_type`](#table-options) asks for MySQL and MariaDB `timestamp` columns |
| `timestamps()` | Nullable `created_at` and `updated_at` timestamps |
| `soft_deletes()` | A nullable `deleted_at` timestamp |
| `timestamp_tz`, `timestamps_tz()`, `soft_deletes_tz()` | The same columns with a time zone: `timestamp with time zone` on PostgreSQL, and the same as `timestamp` on other databases |
| `year` | A year |
| `binary` | Binary data |
| `uuid`, `ulid` | A UUID or ULID |
| `foreign_id`, `foreign_uuid`, `foreign_ulid` | A key of another table, ready for [a foreign key](#foreign-keys) |
| `ip_address`, `mac_address` | A network address, stored as text |
| `geometry`, `geography` | A spatial value. PostgreSQL needs the PostGIS extension |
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
| `.nullable()` | Allows NULL |
| `.default(value)` | Sets a column's [default value](#defaults) when omitted on insert |
| `.use_current()` | Defaults a date or time column to the current time |
| `.use_current_on_update()` | On MySQL and MariaDB, sets a timestamp to the current time whenever its row changes |
| `.stored_as(expr)`, `.virtual_as(expr)` | Defines a [generated column](#generated-columns) |
| `.unsigned()` | Makes an integer unsigned on MySQL and MariaDB |
| `.auto_increment()` | Makes an integer auto-incrementing, which also makes it the primary key |
| `.starting_value(1000)` | Sets the first value of an auto-incrementing column on PostgreSQL, MySQL, and MariaDB |
| `.length(n)` | Sets the length of a `string`, `char`, or `binary` column |
| `.precision(n)` | Sets the fractional digits of seconds for a time column (overriding the connection's [time precision](database.md#time-precision)), or sets the bits of a float |
| `.comment(text)` | Adds a comment on PostgreSQL, MySQL, and MariaDB |
| `.charset(name)`, `.collation(name)` | Sets a text column's character set on MySQL and MariaDB, or its collation |
| `.after(column)`, `.first()` | Places a new column on MySQL and MariaDB |
| `.invisible()` | Leaves the column out of `select *` on MySQL and MariaDB |
| `.instant()`, `.lock(Lock::None)` | On MySQL and MariaDB, alters [large tables](#changing-large-tables) without copying rows or blocking writes |
| `.primary()`, `.unique()`, `.index()`, `.full_text()`, `.spatial_index()` | Adds an [index](#indexes) on the column |

MySQL and MariaDB accept comments and enumeration values only as quoted strings, where a backslash means what the session's `NO_BACKSLASH_ESCAPES` SQL mode says. When such text contains a backslash, as in `.comment(r"For example, App\Models\Post")`, awaiting the change first reads the session's SQL mode and escapes the backslash to match, so the database stores the text as written. `to_sql()` can't read the mode, so it returns an error for such a change, unless the connection's settings set the session's SQL mode, as `MySqlOptions::strict`, `MySqlOptions::modes`, or a URL's `strict` and `sql_mode` parameters do. Then `to_sql()` escapes the backslash for that mode.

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

A generated column may compute any expression of the query builder, such as `if_null`, which replaces NULL with a fallback. A unique index on the column below treats rows without a `region` as one group, which a unique index on `region` itself would not:

```rust
table.string("region").nullable();
table.string("region_key").virtual_as(col("region").if_null(""));
table.unique(["user_id", "region_key"]);
```

`stored_as` computes and persists the value whenever a row is inserted or updated. `virtual_as` computes the value on read and requires PostgreSQL 18 or later when used on PostgreSQL.

<a name="changing-columns"></a>
### Changing columns

To modify an existing column's type or attributes, redefine it inside `alter` and chain `.change()`:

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

Use `rename_column` and `drop_column` inside `alter` to rename or remove existing columns on a table:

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
| `full_text(columns)` | A full-text index for [`db::search`](queries.md#full-text-search), on PostgreSQL, MySQL, and MariaDB |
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

On MySQL and MariaDB, an index key may hold at most 3072 bytes, which four `utf8mb4` columns of 255 characters exceed. Chain `.length(column, n)` to index only the first `n` characters of a column, as a prefix index. Other databases index the whole column. To order a column from its largest value in the index, chain `.descending(column)`:

```rust
table.unique(["site", "path"]).length("path", 191);
table.index(["user_id", "created_at"]).descending("created_at");
```

On PostgreSQL, full-text indexes use the `english` text search configuration by default. To use a different configuration, chain `.language("simple")` on the index and pass the same language to [`db::search`](queries.md#full-text-search) so queries can use the index.

On MySQL, a full-text index splits text into words at spaces by default. For languages written without spaces between words, chain `.parser("ngram")`. Other databases ignore the parser:

```rust
table.full_text(["title", "body"]).parser("ngram");
```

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

`create` defines a new table's foreign keys in its `create table` statement. Laravel's PHP schema builder instead adds them with `alter table` after it creates the table, in the order of the blueprint's indexes and foreign keys. On MySQL and MariaDB, that order decides which index each foreign key uses: a foreign key added after an index that starts with its columns uses that index, while one added before creates an index of its own named after the foreign key. To match tables that a PHP application made, set `.foreign_keys_after_create(true)` on the connection's [`SchemaOptions`](#table-options). SQLite can't add foreign keys to an existing table, so it keeps them in `create table`.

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

<a name="check-constraints"></a>
## Check constraints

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

Vector columns store fixed-length embeddings for [vector similarity](queries.md#vector-similarity) queries. They are supported on PostgreSQL (with the `pgvector` extension) and MariaDB 11.7 or later. On PostgreSQL, install `pgvector` on the server, then call `ensure_vector_extension` to enable it for your database. MariaDB has built-in vector support, so skip that call:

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

Chaining `.index()` directly on a `vector` column automatically creates a cosine-distance vector index (HNSW with `vector_cosine_ops` on PostgreSQL, or `VECTOR INDEX ... DISTANCE=cosine` on MariaDB). When adding a vector index to an existing column inside `alter`, call `table.vector_index("embedding")` instead of `table.index("embedding")`. MariaDB supports indexing at most one vector column per table, and the column must be `NOT NULL`.

<a name="changing-large-tables"></a>
## Changing large tables

A change that completes instantly on a new table can block a busy production table for minutes if the database rewrites rows or locks writes. Each database engine provides specific options to keep tables available during alterations.

On PostgreSQL, creating an index normally blocks writes to the table until the index finishes building. Chain `.online()` to emit `CREATE INDEX CONCURRENTLY` so writes can continue. Because PostgreSQL does not allow concurrent index creation inside a transaction, place it in a [non-transactional migration](migrations.md#running-a-migration-without-a-transaction) that accepts `&Connection`. Other databases ignore `.online()`:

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

<a name="creating-and-dropping-databases"></a>
## Creating and dropping databases

A tool that prepares a database, such as an installer or a test runner, can create and drop whole databases. Connect to the server without selecting a database, and call `create_database` or `drop_database_if_exists`, as PHP Laravel's `Schema::createDatabase` and `Schema::dropDatabaseIfExists` do:

```rust
let server = db::connection("server")?;

server.schema().drop_database_if_exists("app_testing").await?;
server.schema().create_database("app_testing").await?;
```

The name is one quoted identifier, and the connection's table prefix doesn't apply to it. On MySQL and MariaDB, the new database's default character set and collation are the connection's schema options `charset` and `collation`, when set. On PostgreSQL, the `charset` becomes the database's `encoding`, and PostgreSQL can't create or drop a database inside a transaction. Creating a database that exists fails.

On SQLite, a database is a file. The name is its path, relative to the application's base path as a connection's file is. `create_database` writes an empty file there and fails when a file is already at that path (PHP Laravel overwrites it; failing keeps a wrongly named database from being emptied, as on the server databases), and `drop_database_if_exists` deletes the file when it exists. Call them on the connection's schema, not a transaction's.

`databases` lists the databases on the server by name, in order, such as to find and drop the ones a test runner made:

```rust
for name in server.schema().databases().await? {
    if name.starts_with("app_testing_") {
        server.schema().drop_database_if_exists(name).await?;
    }
}
```

On MySQL and MariaDB, the list leaves out the server's own databases (`information_schema`, `mysql`, `ndbinfo`, `performance_schema`, and `sys`), as PHP Laravel's `Schema::getSchemas` does there. On PostgreSQL, where `getSchemas` lists a database's schemas instead, `databases` lists the databases and leaves out the template databases. SQLite has no server to ask, so `databases` fails there.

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
| `tables()`, `views()`, `types()` | The database's tables, views, and PostgreSQL types |
| `columns(table)`, `indexes(table)`, `foreign_keys(table)` | The table's columns, indexes, and foreign keys |
| `check_constraints(table)` | The table's check constraints, each with its name and condition. MariaDB keeps a JSON column as `longtext` with a `json_valid` check, so this is how to tell that a column holds JSON there |

Column type names and default expressions are returned in each database engine's native format, so they vary across PostgreSQL, MySQL, MariaDB, and SQLite. Each index that `indexes(table)` returns also has a `type_name`, the index's type in lowercase as the database reports it, such as `btree` or `fulltext` on MySQL and MariaDB and `btree` or `gin` on PostgreSQL. SQLite reports none, so the list of a table's full-text indexes needs no database-specific query:

```rust
let full_text: Vec<String> = tx
    .schema()
    .indexes("posts")
    .await?
    .into_iter()
    .filter(|index| index.type_name.as_deref() == Some("fulltext"))
    .map(|index| index.name)
    .collect();
```

The other details match what PHP Laravel's `getTables`, `getColumns`, and `getIndexes` return. A table has its `comment`, whether it's `partitioned`, and on MySQL and MariaDB its `engine`, its `collation`, and its `size`, the bytes that its rows and indexes take. A column has its `collation` and, for a generated column, a `generation` with its `kind` (`Stored` or `Virtual`) and, except on SQLite, its `expression`. An index has, for each of its columns, the prefix length in `lengths`, as a MySQL index on `email(191)` has, and whether it sorts the column in `descending` order.

To run your own schema changes the way the migrator does, call `schema::transaction`. On SQLite, it turns foreign key enforcement off while the transaction runs, so rebuilding a table doesn't delete the rows that reference it, and checks every foreign key before it commits.
