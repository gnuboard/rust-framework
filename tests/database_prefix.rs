//! A connection's table prefix, which the query builder, the schema builder, the schema's
//! inspection, and the migrator add to every table name.

use crate::support::on_each_database;
use laravel::config::Env;
use laravel::config::database::{ConnectionConfig, Database};
use laravel::db::{self, AssertSqlSafe, Connection, DatabaseManager, Driver, col, values};
use laravel::testing::prelude::*;

fn app(connection: ConnectionConfig) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection.prefix("blog_"));
        })
        .create()
}

fn connect(url: &str, prefix: &str) -> Connection {
    DatabaseManager::new(&Database::default(), "/tmp")
        .connect(ConnectionConfig::new(url).prefix(prefix))
        .unwrap()
}

fn text(connection: &Connection, table: &str) -> String {
    connection
        .table(table)
        .filter(col("posts.id").eq(1))
        .to_sql()
        .unwrap()
        .text()
        .to_owned()
}

/// The SQL of the writes that `connection` sends from now on, captured by a guard that stops each
/// before it reaches a database.
fn written_sql(connection: &Connection) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    let statements = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = std::sync::Arc::clone(&statements);
    connection.before_executing(move |query| {
        captured.lock().unwrap().push(query.sql.clone());
        Err(laravel::abort_with(500, "captured"))
    });

    statements
}

/// The names of the connection's tables, as the database has them.
async fn tables(connection: &Connection) -> laravel::Result<Vec<String>> {
    let tables = connection.schema().tables().await?;
    Ok(tables.into_iter().map(|table| table.name).collect())
}

async fn create_tables(connection: &Connection) -> laravel::Result<()> {
    for table in ["comments", "posts", "page_views", "articles"] {
        connection.schema().drop_if_exists(table).await?;
    }
    connection
        .schema()
        .create("posts", |table| {
            table.id();
            table.string("title").index();
            table.integer("votes").default(0);
        })
        .await?;
    connection
        .schema()
        .create("comments", |table| {
            table.id();
            table.foreign_id("post_id").constrained().cascade_on_delete();
            table.string("body");
        })
        .await?;
    connection
        .schema()
        .create("page_views", |table| {
            table.string("path").primary();
            table.integer("views");
        })
        .await
}

#[test]
fn the_environment_sets_the_default_connections_prefix() {
    let env = Env::from_iter([("DATABASE_URL", "sqlite::memory:"), ("DB_PREFIX", "blog_")]);
    let mut database = Database::from_env(&env);
    database.add_connection("reporting", ConnectionConfig::new("sqlite::memory:"));

    assert_eq!(database.connections[&database.default].prefix, "blog_");
    assert_eq!(database.connections["reporting"].prefix, "");

    let database = Database::from_env(&Env::from_iter([("DATABASE_URL", "sqlite::memory:")]));
    assert_eq!(database.connections[&database.default].prefix, "");
}

#[test]
fn an_invalid_prefix_in_the_environment_stops_the_application() {
    let env = Env::from_iter([("DATABASE_URL", "sqlite::memory:"), ("DB_PREFIX", "blog-")]);
    let database = Database::from_env(&env);

    assert_eq!(
        database.connections[&database.default].prefix, "",
        "the value isn't applied"
    );
    assert_eq!(
        env.validate().unwrap_err().to_string(),
        "the environment is invalid:\n  - `DB_PREFIX` is set to `blog-`, which is invalid: a prefix may contain only letters, digits, and `_`"
    );

    let env = Env::from_iter([("DB_PREFIX", "blog.")]);
    let _ = Database::from_env(&env);
    assert!(env.validate().is_err(), "even without a default connection");
}

#[test]
fn each_connection_has_its_own_prefix() {
    let blog = connect("sqlite::memory:", "blog_");
    let shop = connect("sqlite::memory:", "shop_");
    let plain = connect("sqlite::memory:", "");

    assert_eq!(blog.table_prefix(), "blog_");
    assert_eq!(
        text(&blog, "posts"),
        "select * from `blog_posts` as `posts` where `posts`.`id` = ?"
    );
    assert_eq!(
        text(&shop, "posts"),
        "select * from `shop_posts` as `posts` where `posts`.`id` = ?"
    );
    assert_eq!(text(&plain, "posts"), "select * from `posts` where `posts`.`id` = ?");
    assert_eq!(
        blog.schema().drop("posts").to_sql().unwrap(),
        ["drop table `blog_posts`"]
    );
    assert_eq!(
        shop.schema().drop("posts").to_sql().unwrap(),
        ["drop table `shop_posts`"]
    );
}

#[tokio::test]
async fn a_prefix_has_only_identifier_characters() {
    let connection = connect("sqlite::memory:", "blog-");
    let error = connection.table("posts").count().await.unwrap_err();

    assert!(
        error
            .to_string()
            .contains("database `prefix` must contain only letters, digits, and `_`, not `blog-`"),
        "{error}"
    );
}

#[test]
fn a_prefixed_table_reads_under_its_own_name() {
    let sqlite = connect("sqlite::memory:", "blog_");

    assert_eq!(
        text(&sqlite, "posts as p"),
        "select * from `blog_posts` as `p` where `posts`.`id` = ?"
    );
    assert_eq!(
        sqlite
            .table("posts")
            .join("users", col("users.id").eq(col("posts.user_id")))
            .to_sql()
            .unwrap()
            .text(),
        "select * from `blog_posts` as `posts` inner join `blog_users` as `users` on `users`.`id` = `posts`.`user_id`"
    );
    // A table in another schema takes no alias, and its qualified columns get the prefix...
    assert_eq!(
        sqlite
            .table("analytics.events")
            .filter(col("analytics.events.id").eq(1))
            .to_sql()
            .unwrap()
            .text(),
        "select * from `analytics`.`blog_events` where `analytics`.`blog_events`.`id` = ?"
    );
}

#[cfg(all(feature = "database-postgres", feature = "database-mysql"))]
#[tokio::test]
async fn each_database_writes_a_prefixed_table() {
    let connections = [
        connect("sqlite::memory:", "blog_"),
        connect("postgres://localhost/laravel", "blog_"),
        connect("mysql://localhost/laravel", "blog_"),
        connect("mariadb://localhost/laravel", "blog_"),
    ];
    let filtered = |connection: &Connection| connection.table("posts").filter(col("posts.id").eq(1));
    let mut selects = Vec::new();
    let mut updates = Vec::new();
    let mut deletes = Vec::new();
    let mut upserts = Vec::new();
    let mut truncates = Vec::new();
    for connection in &connections {
        selects.push(filtered(connection).to_sql().unwrap().text().to_owned());

        let written = written_sql(connection);
        let update = filtered(connection).update(values! { votes: col("posts.votes") + 1 });
        assert!(update.await.is_err());
        assert!(filtered(connection).delete().await.is_err());
        let upsert = connection.table("posts").upsert(
            [values! { id: 1, votes: 1 }],
            ["id"],
            values! { votes: col("posts.votes") + db::excluded("votes") },
        );
        assert!(upsert.await.is_err());
        assert!(connection.table("posts").truncate().await.is_err());

        let written = written.lock().unwrap().clone();
        let [update, delete, upsert, truncate] = written.try_into().expect("each write sends one statement");
        updates.push(update);
        deletes.push(delete);
        upserts.push(upsert);
        truncates.push(truncate);
    }

    assert_eq!(
        selects,
        [
            "select * from `blog_posts` as `posts` where `posts`.`id` = ?",
            "select * from \"blog_posts\" as \"posts\" where \"posts\".\"id\" = $1",
            "select * from `blog_posts` as `posts` where `posts`.`id` = ?",
            "select * from `blog_posts` as `posts` where `posts`.`id` = ?",
        ]
    );
    assert_eq!(
        updates,
        [
            "update `blog_posts` as `posts` set `votes` = `posts`.`votes` + ? where `posts`.`id` = ?",
            "update \"blog_posts\" as \"posts\" set \"votes\" = \"posts\".\"votes\" + $1 where \"posts\".\"id\" = $2",
            "update `blog_posts` as `posts` set `votes` = `posts`.`votes` + ? where `posts`.`id` = ?",
            "update `blog_posts` as `posts` set `votes` = `posts`.`votes` + ? where `posts`.`id` = ?",
        ]
    );
    assert_eq!(
        deletes,
        [
            "delete from `blog_posts` as `posts` where `posts`.`id` = ?",
            "delete from \"blog_posts\" as \"posts\" where \"posts\".\"id\" = $1",
            "delete `posts` from `blog_posts` as `posts` where `posts`.`id` = ?",
            "delete `posts` from `blog_posts` as `posts` where `posts`.`id` = ?",
        ]
    );
    // MySQL and MariaDB have no alias on an insert's table, so the column gets the prefix there...
    assert_eq!(
        upserts,
        [
            "insert into `blog_posts` as `posts` (`id`, `votes`) values (?, ?) on conflict (`id`) do update set \
             `votes` = `posts`.`votes` + `excluded`.`votes`",
            "insert into \"blog_posts\" as \"posts\" (\"id\", \"votes\") values ($1, $2) on conflict (\"id\") do \
             update set \"votes\" = \"posts\".\"votes\" + \"excluded\".\"votes\"",
            "insert into `blog_posts` (`id`, `votes`) values (?, ?) as `excluded` on duplicate key update \
             `votes` = `blog_posts`.`votes` + `excluded`.`votes`",
            "insert into `blog_posts` (`id`, `votes`) values (?, ?) on duplicate key update \
             `votes` = `blog_posts`.`votes` + values(`votes`)",
        ]
    );
    assert_eq!(
        truncates,
        [
            "delete from `blog_posts`",
            "truncate \"blog_posts\" restart identity cascade",
            "truncate table `blog_posts`",
            "truncate table `blog_posts`",
        ]
    );
}

#[cfg(all(feature = "database-postgres", feature = "database-mysql"))]
#[test]
fn each_database_names_constraints_after_the_prefixed_table() {
    let create = |connection: &Connection| {
        connection
            .schema()
            .create("comments", |table| {
                table.id();
                table.foreign_id("post_id").constrained();
                table.string("body").index();
            })
            .to_sql()
            .unwrap()
            .join("; ")
    };
    let postgres = create(&connect("postgres://localhost/laravel", "blog_"));
    let mysql = create(&connect("mysql://localhost/laravel", "blog_"));
    let sqlite = create(&connect("sqlite::memory:", "blog_"));

    for sql in [&postgres, &mysql, &sqlite] {
        assert!(sql.contains("blog_comments_post_id_foreign"), "{sql}");
        assert!(sql.contains("blog_comments_body_index"), "{sql}");
        assert!(!sql.contains(" comments"), "{sql}");
    }
    assert!(postgres.contains("references \"blog_posts\" (\"id\")"), "{postgres}");
    assert!(mysql.contains("references `blog_posts` (`id`)"), "{mysql}");
    assert!(sqlite.contains("references `blog_posts` (`id`)"), "{sqlite}");
    assert_eq!(
        connect("postgres://localhost/laravel", "blog_")
            .schema()
            .rename("posts", "articles")
            .to_sql()
            .unwrap(),
        [
            "alter table \"blog_posts\" rename to \"blog_articles\"",
            "alter index if exists \"blog_posts_pkey\" rename to \"blog_articles_pkey\"",
        ]
    );
}

async fn queries_and_writes_use_the_prefix(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        let connection = db::default_connection()?;
        let driver = connection.driver();
        create_tables(&connection).await?;

        db::table("posts")
            .insert([
                values! { title: "First", votes: 1 },
                values! { title: "Second", votes: 2 },
                values! { title: "Third", votes: 3 },
            ])
            .await?;
        let first = db::table("posts")
            .insert_get_id(values! { title: "Fourth" }, "id")
            .await?;
        assert_eq!(first, 4);
        db::table("comments")
            .insert([values! { post_id: 1, body: "a" }, values! { post_id: 1, body: "b" }])
            .await?;

        // SQL that the application writes names the tables as the database does...
        let quoted = if driver == Driver::Postgres {
            "\"blog_posts\""
        } else {
            "`blog_posts`"
        };
        let raw = connection
            .query(AssertSqlSafe(format!("select count(*) from {quoted}")))
            .scalar::<i64>()
            .await?;
        assert_eq!(raw, Some(4));

        let joined: Vec<(String, String)> = db::table("posts")
            .join("comments", col("comments.post_id").eq(col("posts.id")))
            .select(["posts.title", "comments.body"])
            .order_by("comments.body")
            .get()
            .await?;
        assert_eq!(
            joined,
            [
                ("First".to_owned(), "a".to_owned()),
                ("First".to_owned(), "b".to_owned())
            ]
        );
        assert_eq!(db::table("posts as p").filter(col("p.votes").ge(2)).count().await?, 2);

        let updated = db::table("posts")
            .filter(col("posts.id").eq(2))
            .update(values! { votes: col("posts.votes") + 10 })
            .await?;
        assert_eq!(updated, 1);
        assert_eq!(
            db::table("posts")
                .filter(col("posts.id").eq(2))
                .value::<i64>("votes")
                .await?,
            Some(12)
        );

        let deleted = db::table("posts").filter(col("posts.id").eq(3)).delete().await?;
        assert_eq!(deleted, 1);
        let deleted = db::table("posts as p").filter(col("p.id").eq(4)).delete().await?;
        assert_eq!(deleted, 1);
        assert_eq!(db::table("posts").count().await?, 2);

        // An upsert's update reads the table by its own name on every database...
        let record = |views: i64| {
            db::table("page_views").upsert(
                [
                    values! { path: "/", views: views },
                    values! { path: "/about", views: views },
                ],
                ["path"],
                values! { views: col("page_views.views") + db::excluded("views") },
            )
        };
        record(2).await?;
        record(3).await?;
        let views: Vec<(String, i64)> = db::table("page_views")
            .select(["path", "views"])
            .order_by("path")
            .get()
            .await?;
        assert_eq!(views, [("/".to_owned(), 5), ("/about".to_owned(), 5)]);

        db::table("page_views").truncate().await?;
        assert_eq!(db::table("page_views").count().await?, 0);

        // Truncating resets the counter of the prefixed table...
        connection.schema().drop("comments").await?;
        db::table("posts").truncate().await?;
        let fresh = db::table("posts")
            .insert_get_id(values! { title: "Fresh" }, "id")
            .await?;
        assert_eq!(fresh, 1);

        Ok(())
    })
    .await
}

async fn the_schema_reads_and_changes_prefixed_tables(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        let connection = db::default_connection()?;
        create_tables(&connection).await?;

        let names = tables(&connection).await?;
        for table in ["blog_posts", "blog_comments", "blog_page_views"] {
            assert!(names.contains(&table.to_owned()), "{names:?}");
        }
        assert!(connection.schema().has_table("posts").await?);
        assert!(!connection.schema().has_table("blog_posts").await?);
        assert!(!connection.schema().has_table("missing").await?);

        let columns = connection.schema().columns("posts").await?;
        let columns: Vec<&str> = columns.iter().map(|column| column.name.as_str()).collect();
        assert_eq!(columns, ["id", "title", "votes"]);
        assert!(connection.schema().has_column("comments", "post_id").await?);

        assert!(connection.schema().has_index("posts", "blog_posts_title_index").await?);
        assert!(connection.schema().has_index("posts", ["title"]).await?);
        let indexes = connection.schema().indexes("posts").await?;
        assert!(indexes.iter().any(|index| index.primary), "{indexes:?}");

        let foreign_keys = connection.schema().foreign_keys("comments").await?;
        assert_eq!(foreign_keys.len(), 1, "{foreign_keys:?}");
        assert_eq!(foreign_keys[0].foreign_table, "blog_posts");
        assert_eq!(foreign_keys[0].columns, ["post_id"]);
        if connection.driver() != Driver::Sqlite {
            assert_eq!(foreign_keys[0].name.as_deref(), Some("blog_comments_post_id_foreign"));
        }

        connection
            .schema()
            .alter("posts", |table| {
                table.string("slug").nullable();
                table.drop_index(["title"]);
            })
            .await?;
        assert!(connection.schema().has_column("posts", "slug").await?);
        assert!(!connection.schema().has_index("posts", ["title"]).await?);
        connection
            .schema()
            .alter("comments", |table| {
                table.drop_foreign(["post_id"]);
                table.string("body").nullable().change();
            })
            .await?;
        assert!(connection.schema().foreign_keys("comments").await?.is_empty());

        connection.schema().rename("posts", "articles").await?;
        assert!(connection.schema().has_table("articles").await?);
        assert!(!connection.schema().has_table("posts").await?);
        assert!(tables(&connection).await?.contains(&"blog_articles".to_owned()));
        connection.schema().drop("articles").await?;
        assert!(!connection.schema().has_table("articles").await?);

        Ok(())
    })
    .await
}

on_each_database! {
    queries_and_writes_use_the_prefix => "laravel_prefix_queries",
    the_schema_reads_and_changes_prefixed_tables => "laravel_prefix_schema",
}

mod migrator {
    use super::*;

    db::migrations!(fn migrations = "tests/fixtures/migrations/prefix");

    fn app(connection: ConnectionConfig) -> Application {
        Application::configure()
            .replace_env(Env::from_iter([("APP_ENV", "local")]))
            .with_config(move |config, _| {
                config.database.default = "app".into();
                config.database.add_connection("app", connection.prefix("blog_"));
            })
            .with_migrations(migrations())
            .create()
    }

    async fn migrations_are_recorded_in_the_prefixed_table(app: Application) -> laravel::Result<()> {
        let migrate = app.command("migrate").await;
        migrate.assert_successful();
        migrate.assert_error_output_contains("Migrating `2026_01_02_000000_index_users_email`...");
        app.command("migrate").await.assert_successful();

        app.scope(async || {
            let connection = db::default_connection()?;
            let names = tables(&connection).await?;
            assert!(names.contains(&"blog_migrations".to_owned()), "{names:?}");
            assert!(names.contains(&"blog_users".to_owned()), "{names:?}");
            assert!(!names.contains(&"migrations".to_owned()), "{names:?}");
            assert!(connection.schema().has_index("users", "blog_users_email_index").await?);

            let recorded: Vec<(String, i64)> = db::table("migrations")
                .select(["migration", "batch"])
                .order_by("migration")
                .get()
                .await?;
            assert_eq!(
                recorded,
                [
                    ("2026_01_01_000000_create_users_table".to_owned(), 1),
                    ("2026_01_02_000000_index_users_email".to_owned(), 1),
                ]
            );

            Ok::<(), laravel::Error>(())
        })
        .await?;

        let status = app.command("migrate:status").await;
        status.assert_successful();
        app.command("migrate:fresh").await.assert_successful();
        app.scope(async || {
            assert_eq!(db::table("migrations").count().await?, 2);
            Ok(())
        })
        .await
    }

    on_each_database! {
        migrations_are_recorded_in_the_prefixed_table => "laravel_prefix_migrations",
    }
}
