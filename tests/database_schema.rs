use laravel::config::database::{ConnectionConfig, Database, SchemaOptions, TimestampType};
use laravel::db::schema::{Blueprint, Change, Lock, ReferentialAction, TypeKind};
use laravel::db::{self, Connection, DatabaseManager, Driver, col, values};

fn connect(url: &str) -> Connection {
    DatabaseManager::new(&Database::default(), "/tmp")
        .connect(ConnectionConfig::new(url))
        .unwrap()
}

fn sqlite() -> Connection {
    connect("sqlite::memory:")
}

#[cfg(feature = "database-postgres")]
fn postgres() -> Connection {
    connect("postgres://localhost/laravel")
}

#[cfg(feature = "database-mysql")]
fn mysql() -> Connection {
    connect("mysql://localhost/laravel")
}

#[cfg(feature = "database-mysql")]
fn mariadb() -> Connection {
    connect("mariadb://localhost/laravel")
}

#[track_caller]
fn sql(change: &Change<'_>) -> Vec<String> {
    change.to_sql().unwrap()
}

#[track_caller]
fn error(change: &Change<'_>) -> String {
    change.to_sql().unwrap_err().to_string()
}

fn posts(table: &mut Blueprint) {
    table.id();
    table.foreign_id("user_id").constrained().cascade_on_delete();
    table.string("title");
    table.string("slug").length(100).unique();
    table.text("body").nullable().comment("The post's body");
    table.string("status").default("draft");
    table.integer("votes").unsigned().default(0);
    table.decimal("price", 8, 2).default(-1.5);
    table.boolean("featured").default(false);
    table.json("tags").nullable();
    table.integer("quantity").default(1);
    table.integer("total").stored_as(col("price") * col("quantity"));
    table.timestamp("published_at").nullable().use_current();
    table.timestamps();
    table.soft_deletes();
    table.index(["user_id", "published_at"]);
    table.check("posts_votes_check", col("votes").ge(0));
    table.comment("Blog posts");
}

#[test]
fn borrowed_index_columns_keep_the_conventional_name() {
    let columns = vec![String::from("tenant_id"), String::from("email")];
    let array = [String::from("status"), String::from("created_at")];

    assert_eq!(
        sql(&sqlite().schema().alter("users", |table| {
            table.drop_unique(&columns);
            table.drop_unique(columns.as_slice());
            table.drop_index(&array);
        })),
        [
            "drop index `users_tenant_id_email_unique`",
            "drop index `users_tenant_id_email_unique`",
            "drop index `users_status_created_at_index`",
        ]
    );
    assert_eq!(columns, ["tenant_id", "email"]);
}

#[test]
fn creating_a_table_compiles_for_sqlite() {
    assert_eq!(
        sql(&sqlite().schema().create("posts", posts)),
        [
            "create table `posts` (`id` integer primary key autoincrement not null, `user_id` integer not null, `title` varchar not null, `slug` varchar not null, `body` text null, `status` varchar not null default 'draft', `votes` integer not null default 0, `price` numeric not null default -1.5, `featured` tinyint(1) not null default 0, `tags` text null, `quantity` integer not null default 1, `total` integer generated always as (`price` * `quantity`) stored, `published_at` datetime null default current_timestamp, `created_at` datetime null, `updated_at` datetime null, `deleted_at` datetime null, constraint `posts_user_id_foreign` foreign key (`user_id`) references `users` (`id`) on delete cascade, constraint `posts_votes_check` check (`votes` >= 0))",
            "create unique index `posts_slug_unique` on `posts` (`slug`)",
            "create index `posts_user_id_published_at_index` on `posts` (`user_id`, `published_at`)",
        ]
    );
}

#[cfg(feature = "database-postgres")]
#[test]
fn creating_a_table_compiles_for_postgres() {
    assert_eq!(
        sql(&postgres().schema().create("posts", posts)),
        [
            r#"create table "posts" ("id" bigserial not null primary key, "user_id" bigint not null, "title" varchar(255) not null, "slug" varchar(100) not null, "body" text null, "status" varchar(255) not null default E'draft', "votes" integer not null default 0, "price" decimal(8, 2) not null default -1.5, "featured" boolean not null default FALSE, "tags" json null, "quantity" integer not null default 1, "total" integer generated always as ("price" * "quantity") stored, "published_at" timestamp(6) without time zone null default current_timestamp, "created_at" timestamp(6) without time zone null, "updated_at" timestamp(6) without time zone null, "deleted_at" timestamp(6) without time zone null, constraint "posts_user_id_foreign" foreign key ("user_id") references "users" ("id") on delete cascade, constraint "posts_votes_check" check ("votes" >= 0))"#,
            r#"comment on column "posts"."body" is E'The post''s body'"#,
            r#"alter table "posts" add constraint "posts_slug_unique" unique ("slug")"#,
            r#"create index "posts_user_id_published_at_index" on "posts" ("user_id", "published_at")"#,
            r#"comment on table "posts" is E'Blog posts'"#,
        ]
    );
}

#[cfg(feature = "database-mysql")]
#[test]
fn creating_a_table_compiles_for_mysql_and_mariadb() {
    let expected = [
        "create table `posts` (`id` bigint unsigned not null auto_increment primary key, `user_id` bigint unsigned not null, `title` varchar(255) not null, `slug` varchar(100) not null, `body` text null comment 'The post''s body', `status` varchar(255) not null default _utf8mb4 X'6472616674', `votes` int unsigned not null default 0, `price` decimal(8, 2) not null default -1.5, `featured` tinyint(1) not null default 0, `tags` json null, `quantity` int not null default 1, `total` int generated always as (`price` * `quantity`) stored, `published_at` datetime(6) null default current_timestamp(6), `created_at` datetime(6) null, `updated_at` datetime(6) null, `deleted_at` datetime(6) null, constraint `posts_user_id_foreign` foreign key (`user_id`) references `users` (`id`) on delete cascade, constraint `posts_votes_check` check (`votes` >= 0)) comment = 'Blog posts'",
        "alter table `posts` add unique `posts_slug_unique`(`slug`)",
        "alter table `posts` add index `posts_user_id_published_at_index`(`user_id`, `published_at`)",
    ];

    assert_eq!(sql(&mysql().schema().create("posts", posts)), expected);
    assert_eq!(sql(&mariadb().schema().create("posts", posts)), expected);
}

#[cfg(feature = "database-mysql")]
#[test]
fn mysql_options_apply_to_created_tables() {
    let change = |db: Connection| {
        sql(&db.schema().create("events", |table| {
            table.id();
            table.json("payload").default(db::raw!("json_object()"));
            table.text("note").default("none");
            table.engine("InnoDB");
            table.charset("utf8mb4");
            table.collation("utf8mb4_unicode_ci");
        }))
    };
    let expected = |note_default: &str| {
        vec![format!(
            "create table `events` (`id` bigint unsigned not null auto_increment primary key, `payload` json not null default (json_object()), `note` text not null default {note_default}) default character set utf8mb4 collate utf8mb4_unicode_ci engine = InnoDB"
        )]
    };

    assert_eq!(change(mysql()), expected("(_utf8mb4 X'6e6f6e65')"));
    assert_eq!(change(mariadb()), expected("'none'"));
}

/// A connection to `url` whose schema builder follows `options`.
#[cfg(any(feature = "database-mysql", feature = "database-postgres"))]
fn with_schema(url: &str, options: SchemaOptions) -> Connection {
    DatabaseManager::new(&Database::default(), "/tmp")
        .connect(ConnectionConfig::new(url).schema(options))
        .unwrap()
}

#[cfg(all(feature = "database-mysql", feature = "database-postgres"))]
#[test]
fn the_connections_string_length_applies_to_strings_and_chars_without_one() {
    let tags = |table: &mut Blueprint| {
        table.string("name");
        table.char("code");
        table.string("slug").length(255);
        table.remember_token();
        table.morphs("taggable");
    };

    assert_eq!(
        sql(
            &with_schema("mysql://localhost/laravel", SchemaOptions::new().string_length(191))
                .schema()
                .create("tags", tags)
        )[0],
        "create table `tags` (`name` varchar(191) not null, `code` char(191) not null, `slug` varchar(255) not null, `remember_token` varchar(100) null, `taggable_type` varchar(191) not null, `taggable_id` bigint unsigned not null)"
    );
    assert_eq!(
        sql(
            &with_schema("postgres://localhost/laravel", SchemaOptions::new().string_length(100))
                .schema()
                .alter("tags", |table| {
                    table.string("label");
                })
        ),
        [r#"alter table "tags" add column "label" varchar(100) not null"#]
    );
    assert!(
        sql(&mysql().schema().create("tags", tags))[0]
            .starts_with("create table `tags` (`name` varchar(255) not null, `code` char(255)"),
        "the default length stays 255"
    );
}

#[cfg(all(feature = "database-mysql", feature = "database-postgres"))]
#[test]
fn the_connections_table_options_apply_to_created_mysql_tables() {
    let options = SchemaOptions::new()
        .charset("utf8mb4")
        .collation("utf8mb4_unicode_ci")
        .engine("InnoDB");
    let flights = |table: &mut Blueprint| {
        table.id();
    };
    let expected = "create table `flights` (`id` bigint unsigned not null auto_increment primary key) default character set utf8mb4 collate utf8mb4_unicode_ci engine = InnoDB";

    assert_eq!(
        sql(&with_schema("mysql://localhost/laravel", options.clone())
            .schema()
            .create("flights", flights)),
        [expected]
    );
    assert_eq!(
        sql(&with_schema("mariadb://localhost/laravel", options.clone())
            .schema()
            .create("flights", flights)),
        [expected]
    );
    assert_eq!(
        sql(&with_schema("mysql://localhost/laravel", options.clone())
            .schema()
            .create("flights", |table| {
                table.id();
                table.charset("latin1");
                table.collation("latin1_swedish_ci");
            })),
        [
            "create table `flights` (`id` bigint unsigned not null auto_increment primary key) default character set latin1 collate latin1_swedish_ci engine = InnoDB"
        ],
        "a table's own options come first"
    );
    assert_eq!(
        sql(&with_schema("mysql://localhost/laravel", options.clone())
            .schema()
            .alter("flights", |table| {
                table.string("name");
            })),
        ["alter table `flights` add `name` varchar(255) not null"],
        "only `create` takes them"
    );
    assert_eq!(
        sql(&with_schema("postgres://localhost/laravel", options)
            .schema()
            .create("flights", flights)),
        [r#"create table "flights" ("id" bigserial not null primary key)"#],
        "other databases ignore them"
    );
}

#[cfg(all(feature = "database-mysql", feature = "database-postgres"))]
#[test]
fn the_connections_timestamp_type_makes_mysql_timestamp_columns() {
    let options = SchemaOptions::new().timestamp_type(TimestampType::Timestamp);
    let events = |table: &mut Blueprint| {
        table.timestamp("starts_at").precision(0).use_current();
        table.date_time("local_at");
        table.timestamps().precision(0);
        table.soft_deletes();
    };
    let expected = "create table `events` (`starts_at` timestamp not null default current_timestamp, `local_at` datetime(6) not null, `created_at` timestamp null, `updated_at` timestamp null, `deleted_at` timestamp(6) null)";

    assert_eq!(
        sql(&with_schema("mysql://localhost/laravel", options.clone())
            .schema()
            .create("events", events)),
        [expected]
    );
    assert_eq!(
        sql(&with_schema("mariadb://localhost/laravel", options.clone())
            .schema()
            .create("events", events)),
        [expected]
    );
    assert_eq!(
        sql(&with_schema("mysql://localhost/laravel", options.clone())
            .schema()
            .alter("events", |table| {
                table.timestamp("ends_at").nullable().precision(3).change();
            })),
        ["alter table `events` modify `ends_at` timestamp(3) null"]
    );
    assert!(
        sql(&mysql().schema().create("events", events))[0].contains("`created_at` datetime null"),
        "the default stays datetime"
    );
    assert!(
        sql(&with_schema("postgres://localhost/laravel", options)
            .schema()
            .create("events", events))[0]
            .contains(r#""created_at" timestamp(0) without time zone null"#),
        "other databases ignore it"
    );
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn timestamp_columns_store_and_read_times_on_mysql() -> laravel::Result<()> {
    use laravel::time::Timestamp;

    let url = crate::support::mysql_or_mariadb_url().await?;
    let db = DatabaseManager::new(&Database::default(), "/tmp")
        .connect(ConnectionConfig::new(url).schema(SchemaOptions::new().timestamp_type(TimestampType::Timestamp)))?;
    db.schema().drop_if_exists("sb_timestamps").await?;
    db.schema()
        .create("sb_timestamps", |table| {
            table.id();
            table.timestamp("seen_at").nullable();
            table.timestamps();
        })
        .await?;

    let columns = db.schema().columns("sb_timestamps").await?;
    assert_eq!(columns[1].type_name, "timestamp(6)");
    let seen: Timestamp = "2026-12-10T05:06:07.123456Z".parse().expect("a valid time");
    db.query("insert into sb_timestamps (seen_at) values (?)")
        .bind(seen)
        .statement()
        .await?;
    let read: Option<Timestamp> = db.query("select seen_at from sb_timestamps").scalar().await?;
    assert_eq!(read, Some(seen));

    db.schema().drop("sb_timestamps").await
}

#[cfg(all(feature = "database-mysql", feature = "database-postgres"))]
#[test]
fn generated_columns_compute_if_null_per_driver() {
    let extensions = |table: &mut Blueprint| {
        table.string("target").nullable();
        table.string("target_key").virtual_as(col("target").if_null(""));
    };

    assert_eq!(
        sql(&mysql().schema().create("extensions", extensions)),
        [
            "create table `extensions` (`target` varchar(255) null, `target_key` varchar(255) generated always as (ifnull(`target`, _utf8mb4 X'')) virtual)"
        ]
    );
    assert_eq!(
        sql(&mariadb().schema().create("extensions", extensions)),
        [
            "create table `extensions` (`target` varchar(255) null, `target_key` varchar(255) generated always as (ifnull(`target`, '')) virtual)"
        ]
    );
    assert_eq!(
        sql(&postgres().schema().create("extensions", extensions)),
        [
            r#"create table "extensions" ("target" varchar(255) null, "target_key" varchar(255) generated always as (coalesce("target", E'')) virtual)"#
        ]
    );
    assert_eq!(
        sql(&sqlite().schema().create("extensions", extensions)),
        [
            "create table `extensions` (`target` varchar null, `target_key` varchar generated always as (ifnull(`target`, '')) virtual)"
        ]
    );
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn if_null_generated_columns_run_on_mysql() -> laravel::Result<()> {
    let db = connect(&crate::support::mysql_or_mariadb_url().await?);
    db.schema().drop_if_exists("sb_if_null").await?;
    db.schema()
        .create("sb_if_null", |table| {
            table.string("target").nullable();
            table.string("target_key").virtual_as(col("target").if_null(""));
            table.unique("target_key");
        })
        .await?;

    db.table("sb_if_null")
        .insert(values! { target: None::<String> })
        .await?;
    let duplicate = db.table("sb_if_null").insert(values! { target: "" }).await;
    assert!(duplicate.is_err(), "NULL and '' share a key");
    let keys: Vec<String> = db.table("sb_if_null").pluck("target_key").await?;
    assert_eq!(keys, [""]);

    db.schema().drop("sb_if_null").await
}

#[cfg(all(feature = "database-mysql", feature = "database-postgres"))]
#[test]
fn index_columns_take_lengths_and_orders_per_driver() {
    let fragments = |table: &mut Blueprint| {
        table
            .unique(["template_id", "source", "fragment"])
            .name("uk_fragment")
            .length("source", 128)
            .length("fragment", 191);
        table.index(["template_id", "created_at"]).descending("created_at");
    };

    assert_eq!(
        sql(&mysql().schema().alter("fragments", fragments)),
        [
            "alter table `fragments` add unique `uk_fragment`(`template_id`, `source`(128), `fragment`(191))",
            "alter table `fragments` add index `fragments_template_id_created_at_index`(`template_id`, `created_at` desc)",
        ]
    );
    assert_eq!(
        sql(&sqlite().schema().alter("fragments", fragments)),
        [
            "create unique index `uk_fragment` on `fragments` (`template_id`, `source`, `fragment`)",
            "create index `fragments_template_id_created_at_index` on `fragments` (`template_id`, `created_at` desc)",
        ]
    );
    assert_eq!(
        sql(&postgres().schema().alter("fragments", |table| {
            table.unique(["template_id", "source"]).length("source", 128);
            table.index(["template_id", "created_at"]).descending("created_at");
        })),
        [
            r#"alter table "fragments" add constraint "fragments_template_id_source_unique" unique ("template_id", "source")"#,
            r#"create index "fragments_template_id_created_at_index" on "fragments" ("template_id", "created_at" desc)"#,
        ]
    );
}

#[cfg(all(feature = "database-mysql", feature = "database-postgres"))]
#[test]
fn full_text_parsers_apply_on_mysql_alone() {
    let ngram = |table: &mut Blueprint| {
        table
            .full_text(["title", "body"])
            .name("posts_text")
            .parser("ngram")
            .lock(Lock::Shared);
    };
    assert_eq!(
        sql(&mysql().schema().alter("posts", ngram)),
        ["alter table `posts` add fulltext `posts_text`(`title`, `body`) with parser ngram, lock=shared"]
    );
    assert_eq!(
        sql(&mariadb().schema().alter("posts", ngram)),
        ["alter table `posts` add fulltext `posts_text`(`title`, `body`), lock=shared"]
    );
    assert_eq!(
        sql(&postgres().schema().alter("posts", |table| {
            table.full_text("body").parser("ngram");
        })),
        [r#"create index "posts_body_fulltext" on "posts" using gin ((to_tsvector('english', coalesce("body", ''))))"#]
    );
    assert_eq!(
        error(&mysql().schema().alter("posts", |table| {
            table.full_text("body").parser("ngram; drop table posts");
        })),
        "`ngram; drop table posts` must contain only letters, digits, and `_`"
    );
    assert_eq!(
        error(&mysql().schema().alter("posts", |table| {
            table.index("title").parser("ngram");
        })),
        "`parser` applies only to `full_text`, not to `posts_title_index`"
    );
}

#[cfg(all(feature = "database-mysql", feature = "database-postgres"))]
#[test]
fn index_column_options_fail_where_they_dont_apply() {
    assert_eq!(
        error(&mysql().schema().alter("posts", |table| {
            table.index("title").length("body", 10);
        })),
        "`length` and `descending` name columns of their index, and `posts_title_index` has no column `body`"
    );
    assert_eq!(
        error(&mysql().schema().alter("posts", |table| {
            table.full_text("body").length("body", 10);
        })),
        "`length` and `descending` apply to `index` and `unique`, not to `posts_body_fulltext`"
    );
    assert_eq!(
        error(&mysql().schema().create("posts", |table| {
            table.string("slug");
            table.primary("slug").length("slug", 10);
        })),
        "`length` and `descending` apply to `index` and `unique`, not to a primary key"
    );
    assert_eq!(
        error(&postgres().schema().alter("posts", |table| {
            table.unique("slug").descending("slug");
        })),
        "PostgreSQL unique constraints can't order their columns, as `descending` asks of `posts_slug_unique`; use `index`"
    );
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn index_column_lengths_and_orders_run_on_mysql() -> laravel::Result<()> {
    let db = connect(&crate::support::mysql_or_mariadb_url().await?);
    db.schema().drop_if_exists("sb_fragments").await?;
    db.schema()
        .create("sb_fragments", |table| {
            table.id();
            table.big_integer("template_id");
            table.string("source").length(255);
            table.string("fragment").length(255).nullable();
            table.string("target").length(255);
            table.timestamp("created_at");
            // Without lengths, four `varchar(255)` columns of `utf8mb4` exceed InnoDB's 3072-byte key...
            table
                .unique(["template_id", "source", "fragment", "target"])
                .name("uk_fragment")
                .length("source", 128)
                .length("fragment", 191)
                .length("target", 128);
            table.index(["template_id", "created_at"]).descending("created_at");
        })
        .await?;

    let indexes = db.schema().indexes("sb_fragments").await?;
    let unique = indexes
        .iter()
        .find(|index| index.name == "uk_fragment")
        .expect("the unique index");
    assert_eq!(unique.columns, ["template_id", "source", "fragment", "target"]);
    assert!(unique.unique);
    let lengths: Vec<(String, Option<i64>)> = db
        .query(
            "select column_name, sub_part from information_schema.statistics where table_schema = database() \
             and table_name = ? and index_name = ? order by seq_in_index",
        )
        .bind("sb_fragments")
        .bind("uk_fragment")
        .select_as()
        .await?;
    assert_eq!(
        lengths,
        [
            ("template_id".to_owned(), None),
            ("source".to_owned(), Some(128)),
            ("fragment".to_owned(), Some(191)),
            ("target".to_owned(), Some(128)),
        ]
    );
    let order: Vec<(String, String)> = db
        .query(
            "select column_name, collation from information_schema.statistics where table_schema = database() \
             and table_name = ? and index_name = ? order by seq_in_index",
        )
        .bind("sb_fragments")
        .bind("sb_fragments_template_id_created_at_index")
        .select_as()
        .await?;
    assert_eq!(
        order,
        [
            ("template_id".to_owned(), "A".to_owned()),
            ("created_at".to_owned(), "D".to_owned())
        ]
    );

    db.schema().drop("sb_fragments").await
}

#[tokio::test]
async fn sqlite_reports_no_index_type() -> laravel::Result<()> {
    let db = sqlite();
    db.schema()
        .create("tags", |table| {
            table.id();
            table.string("name").unique();
        })
        .await?;

    let indexes = db.schema().indexes("tags").await?;
    assert_eq!(indexes.len(), 2);
    assert!(indexes.iter().all(|index| index.type_name.is_none()));
    Ok(())
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn index_types_and_starting_values_on_mysql() -> laravel::Result<()> {
    let db = connect(&crate::support::mysql_or_mariadb_url().await?);
    db.schema().drop_if_exists("sb_articles").await?;
    db.schema()
        .create("sb_articles", |table| {
            table.id().starting_value(1000);
            table.string("title");
            table.text("body");
            table.index("title");
            table.full_text(["title", "body"]);
        })
        .await?;

    let types: Vec<(String, Option<String>)> = db
        .schema()
        .indexes("sb_articles")
        .await?
        .into_iter()
        .map(|index| (index.name, index.type_name))
        .collect();
    assert_eq!(
        types,
        [
            ("PRIMARY".to_owned(), Some("btree".to_owned())),
            (
                "sb_articles_title_body_fulltext".to_owned(),
                Some("fulltext".to_owned())
            ),
            ("sb_articles_title_index".to_owned(), Some("btree".to_owned())),
        ]
    );

    let id = db
        .table("sb_articles")
        .insert_get_id(values! { title: "First", body: "Text" }, "id")
        .await?;
    assert_eq!(id, 1000, "the first key is the starting value");

    db.schema().drop("sb_articles").await
}

#[cfg(all(feature = "database-mysql", feature = "database-postgres"))]
#[test]
fn foreign_keys_after_create_follow_the_blueprints_order() {
    let options = SchemaOptions::new().foreign_keys_after_create(true);
    let members = |table: &mut Blueprint| {
        table.id();
        table.foreign_id("team_id").references("teams").cascade_on_delete();
        table.foreign_id("role_id");
        table.index(["role_id", "joined_at"]);
        table.foreign(["role_id"]).references("roles", ["id"]);
    };

    assert_eq!(
        sql(&with_schema("mysql://localhost/laravel", options.clone())
            .schema()
            .create("members", members)),
        [
            "create table `members` (`id` bigint unsigned not null auto_increment primary key, `team_id` bigint unsigned not null, `role_id` bigint unsigned not null)",
            "alter table `members` add constraint `members_team_id_foreign` foreign key (`team_id`) references `teams` (`id`) on delete cascade",
            "alter table `members` add index `members_role_id_joined_at_index`(`role_id`, `joined_at`)",
            "alter table `members` add constraint `members_role_id_foreign` foreign key (`role_id`) references `roles` (`id`)",
        ]
    );
    assert_eq!(
        sql(&with_schema("postgres://localhost/laravel", options.clone())
            .schema()
            .create("members", members))[1],
        r#"alter table "members" add constraint "members_team_id_foreign" foreign key ("team_id") references "teams" ("id") on delete cascade"#
    );
    let sqlite = DatabaseManager::new(&Database::default(), "/tmp")
        .connect(ConnectionConfig::new("sqlite::memory:").schema(options))
        .unwrap();
    assert!(
        sql(&sqlite.schema().create("members", members))[0]
            .contains("constraint `members_role_id_foreign` foreign key"),
        "SQLite keeps them in `create table`"
    );
    assert!(
        sql(&mysql().schema().create("members", members))[0]
            .contains("constraint `members_team_id_foreign` foreign key"),
        "by default they stay in `create table`"
    );
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn foreign_keys_after_create_use_earlier_indexes_on_mysql() -> laravel::Result<()> {
    let url = crate::support::mysql_or_mariadb_url().await?;
    let db = DatabaseManager::new(&Database::default(), "/tmp")
        .connect(ConnectionConfig::new(url).schema(SchemaOptions::new().foreign_keys_after_create(true)))?;
    let names = async |table: &str| -> laravel::Result<Vec<String>> {
        Ok(db
            .schema()
            .indexes(table)
            .await?
            .into_iter()
            .map(|index| index.name)
            .collect())
    };
    for table in ["sb_members", "sb_roles"] {
        db.schema().drop_if_exists(table).await?;
    }
    db.schema()
        .create("sb_roles", |table| {
            table.id();
        })
        .await?;

    // The index comes first, so the foreign key uses it and makes no index of its own...
    db.schema()
        .create("sb_members", |table| {
            table.id();
            table.foreign_id("role_id");
            table.timestamp("joined_at");
            table.index(["role_id", "joined_at"]);
            table.foreign(["role_id"]).references("sb_roles", ["id"]);
        })
        .await?;
    assert_eq!(
        names("sb_members").await?,
        ["PRIMARY", "sb_members_role_id_joined_at_index"]
    );

    for table in ["sb_members", "sb_roles"] {
        db.schema().drop(table).await?;
    }
    Ok(())
}

fn types(table: &mut Blueprint) {
    table.increments("a");
    table.tiny_integer("b");
    table.small_integer("c");
    table.medium_integer("d");
    table.big_integer("e");
    table.float("f");
    table.double("g");
    table.char("h").length(2);
    table.tiny_text("i");
    table.medium_text("j");
    table.long_text("k");
    table.enumeration("l", ["x", "y"]);
    table.jsonb("m");
    table.date("n");
    table.date_time("o").precision(3);
    table.timestamp("p");
    table.time("q");
    table.time_tz("r");
    table.timestamp_tz("s");
    table.year("t");
    table.binary("u");
    table.binary("v").length(16);
    table.uuid("w");
    table.ulid("x");
    table.ip_address("y");
    table.mac_address("z");
    table.foreign_uuid("aa");
    table.binary("ab").length(16).fixed();
    table.morphs("taggable");
    table.remember_token();
}

#[test]
fn column_types_compile_for_sqlite() {
    assert_eq!(
        sql(&sqlite().schema().create("types", types)),
        [
            "create table `types` (`a` integer primary key autoincrement not null, `b` integer not null, `c` integer not null, `d` integer not null, `e` integer not null, `f` float not null, `g` double not null, `h` varchar not null, `i` text not null, `j` text not null, `k` text not null, `l` varchar check (`l` in ('x', 'y')) not null, `m` text not null, `n` date not null, `o` datetime not null, `p` datetime not null, `q` time not null, `r` time not null, `s` datetime not null, `t` integer not null, `u` blob not null, `v` blob not null, `w` varchar not null, `x` varchar not null, `y` varchar not null, `z` varchar not null, `aa` varchar not null, `ab` blob not null, `taggable_type` varchar not null, `taggable_id` integer not null, `remember_token` varchar null)",
            "create index `types_taggable_type_taggable_id_index` on `types` (`taggable_type`, `taggable_id`)",
        ]
    );
}

#[cfg(feature = "database-postgres")]
#[test]
fn column_types_compile_for_postgres() {
    assert_eq!(
        sql(&postgres().schema().create("types", types)),
        [
            r#"create table "types" ("a" serial not null primary key, "b" smallint not null, "c" smallint not null, "d" integer not null, "e" bigint not null, "f" float(53) not null, "g" double precision not null, "h" char(2) not null, "i" text not null, "j" text not null, "k" text not null, "l" varchar(255) check ("l" in (E'x', E'y')) not null, "m" jsonb not null, "n" date not null, "o" timestamp(3) without time zone not null, "p" timestamp(6) without time zone not null, "q" time(6) without time zone not null, "r" time(6) with time zone not null, "s" timestamp(6) with time zone not null, "t" integer not null, "u" bytea not null, "v" bytea not null, "w" uuid not null, "x" varchar(26) not null, "y" varchar(45) not null, "z" varchar(17) not null, "aa" uuid not null, "ab" bytea not null, "taggable_type" varchar(255) not null, "taggable_id" bigint not null, "remember_token" varchar(100) null)"#,
            r#"create index "types_taggable_type_taggable_id_index" on "types" ("taggable_type", "taggable_id")"#,
        ]
    );
}

#[cfg(feature = "database-postgres")]
#[test]
fn timestamps_with_a_time_zone_compile_for_postgres() {
    assert_eq!(
        sql(&postgres().schema().create("events", |table| {
            table.timestamps_tz().precision(3);
            table.soft_deletes_tz();
        })),
        [
            r#"create table "events" ("created_at" timestamp(3) with time zone null, "updated_at" timestamp(3) with time zone null, "deleted_at" timestamp(6) with time zone null)"#,
        ]
    );
}

#[test]
fn timestamps_with_a_time_zone_are_timestamps_on_sqlite() {
    assert_eq!(
        sql(&sqlite().schema().create("events", |table| {
            table.timestamps_tz();
            table.soft_deletes_tz();
        })),
        ["create table `events` (`created_at` datetime null, `updated_at` datetime null, `deleted_at` datetime null)"]
    );
}

#[cfg(feature = "database-mysql")]
#[test]
fn column_types_compile_for_mysql_and_mariadb() {
    // MariaDB has a `uuid` type, and MySQL stores UUIDs as text...
    let expected = |uuid: &str| {
        vec![
            format!(
                "create table `types` (`a` int unsigned not null auto_increment primary key, `b` tinyint not null, `c` smallint not null, `d` mediumint not null, `e` bigint not null, `f` float(53) not null, `g` double not null, `h` char(2) not null, `i` tinytext not null, `j` mediumtext not null, `k` longtext not null, `l` enum('x', 'y') not null, `m` json not null, `n` date not null, `o` datetime(3) not null, `p` datetime(6) not null, `q` time(6) not null, `r` time(6) not null, `s` datetime(6) not null, `t` year not null, `u` blob not null, `v` varbinary(16) not null, `w` {uuid} not null, `x` char(26) not null, `y` varchar(45) not null, `z` varchar(17) not null, `aa` {uuid} not null, `ab` binary(16) not null, `taggable_type` varchar(255) not null, `taggable_id` bigint unsigned not null, `remember_token` varchar(100) null)"
            ),
            "alter table `types` add index `types_taggable_type_taggable_id_index`(`taggable_type`, `taggable_id`)"
                .to_owned(),
        ]
    };

    assert_eq!(sql(&mysql().schema().create("types", types)), expected("char(36)"));
    assert_eq!(sql(&mariadb().schema().create("types", types)), expected("uuid"));
}

fn added_columns(table: &mut Blueprint) {
    table
        .string("nickname")
        .nullable()
        .after("name")
        .comment("Shown name")
        .charset("utf8mb4")
        .collation("utf8mb4_bin")
        .instant();
    table
        .timestamp("seen_at")
        .precision(6)
        .use_current()
        .use_current_on_update();
    table.integer("score").virtual_as(col("votes") + 1).invisible();
    table.string("code").first();
    table.integer("legacy_id").default(db::raw!("42")).lock(Lock::None);
}

#[cfg(feature = "database-mysql")]
#[test]
fn column_modifiers_compile_for_mysql_and_mariadb() {
    let expected = [
        "alter table `users` add `nickname` varchar(255) character set utf8mb4 collate utf8mb4_bin null comment 'Shown name' after `name`, algorithm=instant",
        "alter table `users` add `seen_at` datetime(6) not null default current_timestamp(6) on update current_timestamp(6)",
        "alter table `users` add `score` int generated always as (`votes` + 1) virtual invisible",
        "alter table `users` add `code` varchar(255) not null first",
        "alter table `users` add `legacy_id` int not null default (42), lock=none",
    ];

    assert_eq!(sql(&mysql().schema().alter("users", added_columns)), expected);
    assert_eq!(sql(&mariadb().schema().alter("users", added_columns)), expected);
}

#[cfg(feature = "database-mysql")]
#[test]
fn grouped_columns_and_keys_compile_for_mysql() {
    assert_eq!(
        sql(&mysql().schema().alter("users", |table| {
            table.after("password", |table| {
                table.string("line1");
                table.string("line2").nullable();
                table.string("city").first();
                table.string("zip");
            });
            table.timestamps().precision(6);
            table.foreign_uuid("team_uuid").references("teams").column("uuid");
        })),
        [
            "alter table `users` add `line1` varchar(255) not null after `password`",
            "alter table `users` add `line2` varchar(255) null after `line1`",
            "alter table `users` add `city` varchar(255) not null first",
            "alter table `users` add `zip` varchar(255) not null after `city`",
            "alter table `users` add `created_at` datetime(6) null",
            "alter table `users` add `updated_at` datetime(6) null",
            "alter table `users` add `team_uuid` char(36) not null",
            "alter table `users` add constraint `users_team_uuid_foreign` foreign key (`team_uuid`) references `teams` (`uuid`)",
        ]
    );
}

/// PostgreSQL 18 added virtual generated columns, and earlier versions reject them.
#[cfg(feature = "database-postgres")]
#[test]
fn column_modifiers_compile_for_postgres() {
    assert_eq!(
        sql(&postgres().schema().alter("users", added_columns)),
        [
            r#"alter table "users" add column "nickname" varchar(255) collate "utf8mb4_bin" null"#,
            r#"alter table "users" add column "seen_at" timestamp(6) without time zone not null default current_timestamp"#,
            r#"alter table "users" add column "score" integer generated always as ("votes" + 1) virtual"#,
            r#"alter table "users" add column "code" varchar(255) not null"#,
            r#"alter table "users" add column "legacy_id" integer not null default (42)"#,
            r#"comment on column "users"."nickname" is E'Shown name'"#,
        ]
    );
}

fn changed_columns(table: &mut Blueprint) {
    table.string("name").length(50).nullable().instant().change();
    table.integer("votes").default(5).comment("Up minus down").change();
}

#[cfg(feature = "database-postgres")]
#[test]
fn changing_columns_compiles_for_postgres() {
    assert_eq!(
        sql(&postgres().schema().alter("users", changed_columns)),
        [
            r#"alter table "users" alter column "name" type varchar(50), alter column "name" drop not null, alter column "name" drop default"#,
            r#"alter table "users" alter column "votes" type integer, alter column "votes" set not null, alter column "votes" drop default, alter column "votes" set default 5"#,
            r#"comment on column "users"."name" is null"#,
            r#"comment on column "users"."votes" is E'Up minus down'"#,
        ]
    );
    assert_eq!(
        sql(&postgres().schema().alter("users", |table| {
            table.date("birthday").change().using(db::raw!("birthday::date"));
        })),
        [
            r#"alter table "users" alter column "birthday" type date using birthday::date, alter column "birthday" set not null, alter column "birthday" drop default"#,
            r#"comment on column "users"."birthday" is null"#,
        ]
    );
}

/// PostgreSQL creates a serial column's sequence in its table's schema, not on the search path.
#[cfg(feature = "database-postgres")]
#[test]
fn starting_values_restart_the_sequence_in_the_tables_schema() {
    assert_eq!(
        sql(&postgres().schema().create("billing.invoices", |table| {
            table.id().starting_value(1000);
        })),
        [
            r#"create table "billing"."invoices" ("id" bigserial not null primary key)"#,
            r#"alter sequence "billing"."invoices_id_seq" restart with 1000"#,
        ]
    );
}

#[cfg(feature = "database-mysql")]
#[test]
fn changing_columns_compiles_for_mysql_and_mariadb() {
    let expected = [
        "alter table `users` modify `name` varchar(50) null, algorithm=instant",
        "alter table `users` modify `votes` int not null default 5 comment 'Up minus down'",
    ];

    assert_eq!(sql(&mysql().schema().alter("users", changed_columns)), expected);
    assert_eq!(sql(&mariadb().schema().alter("users", changed_columns)), expected);
}

fn dropped(table: &mut Blueprint) {
    table.rename_column("bio", "about");
    table
        .drop_column(["legacy_flags", "legacy_notes"])
        .instant()
        .lock(Lock::None);
    table.drop_index(["team_id"]);
    table.drop_unique("users_slug_unique");
    table.drop_full_text(["name", "about"]);
    table.rename_index("users_email_index", "users_mail_index");
    table.drop_foreign(["team_id"]);
    table.drop_check("users_votes_check");
    table.drop_primary();
}

/// A column's index exists before the blueprint's other commands run, so they can refer to it.
#[cfg(feature = "database-postgres")]
#[test]
fn column_indexes_come_before_the_blueprints_commands() {
    let change = |table: &mut Blueprint| {
        table.rename_index("users_email_unique", "users_mail_unique");
        table.string("email").unique();
    };
    assert_eq!(
        sql(&postgres().schema().alter("users", change)),
        [
            r#"alter table "users" add column "email" varchar(255) not null"#,
            r#"alter table "users" add constraint "users_email_unique" unique ("email")"#,
            r#"alter index "users_email_unique" rename to "users_mail_unique""#,
        ]
    );
}

#[cfg(feature = "database-postgres")]
#[test]
fn dropping_and_renaming_compiles_for_postgres() {
    assert_eq!(
        sql(&postgres().schema().alter("users", dropped)),
        [
            r#"alter table "users" rename column "bio" to "about""#,
            r#"alter table "users" drop column "legacy_flags", drop column "legacy_notes""#,
            r#"drop index "users_team_id_index""#,
            r#"alter table "users" drop constraint "users_slug_unique""#,
            r#"drop index "users_name_about_fulltext""#,
            r#"alter index "users_email_index" rename to "users_mail_index""#,
            r#"alter table "users" drop constraint "users_team_id_foreign""#,
            r#"alter table "users" drop constraint "users_votes_check""#,
            r#"alter table "users" drop constraint "users_pkey""#,
        ]
    );
    assert_eq!(
        sql(&postgres().schema().alter("analytics.events", |table| {
            table.drop_index("events_kind_index");
            table.rename_index("events_at_index", "events_seen_at_index");
        })),
        [
            r#"drop index "analytics"."events_kind_index""#,
            r#"alter index "analytics"."events_at_index" rename to "events_seen_at_index""#,
        ]
    );
}

#[cfg(feature = "database-mysql")]
#[test]
fn dropping_and_renaming_compiles_for_mysql_and_mariadb() {
    let expected = |drop_check: &str| {
        vec![
            "alter table `users` rename column `bio` to `about`".to_owned(),
            "alter table `users` drop `legacy_flags`, drop `legacy_notes`, algorithm=instant, lock=none".to_owned(),
            "alter table `users` drop index `users_team_id_index`".to_owned(),
            "alter table `users` drop index `users_slug_unique`".to_owned(),
            "alter table `users` drop index `users_name_about_fulltext`".to_owned(),
            "alter table `users` rename index `users_email_index` to `users_mail_index`".to_owned(),
            "alter table `users` drop foreign key `users_team_id_foreign`".to_owned(),
            format!("alter table `users` {drop_check} `users_votes_check`"),
            "alter table `users` drop primary key".to_owned(),
        ]
    };

    assert_eq!(sql(&mysql().schema().alter("users", dropped)), expected("drop check"));
    assert_eq!(
        sql(&mariadb().schema().alter("users", dropped)),
        expected("drop constraint")
    );
}

#[test]
fn sqlite_adds_and_renames_columns_in_place() {
    assert_eq!(
        sql(&sqlite().schema().alter("users", |table| {
            table.rename_column("bio", "about");
            table.drop_index(["team_id"]);
            table.string("nickname").nullable().unique();
        })),
        [
            "alter table `users` add column `nickname` varchar null",
            "create unique index `users_nickname_unique` on `users` (`nickname`)",
            "alter table `users` rename column `bio` to `about`",
            "drop index `users_team_id_index`",
        ]
    );
}

#[test]
fn sqlite_rebuilds_a_table_from_its_definition_when_it_runs() {
    assert_eq!(
        error(&sqlite().schema().alter("users", |table| {
            table.string("name").nullable().change();
        })),
        "SQLite makes this change from the table's current definition, so it has no SQL until it runs"
    );
    assert_eq!(
        error(&sqlite().schema().alter("users", |table| {
            table.drop_column("legacy_flags");
        })),
        "SQLite makes this change from the table's current definition, so it has no SQL until it runs"
    );
}

fn keys(table: &mut Blueprint) {
    table
        .unique("email")
        .name("users_mail_unique")
        .online()
        .lock(Lock::None);
    table.full_text(["name", "bio"]).language("simple");
    table.primary(["id", "team_id"]);
    table
        .foreign(["team_id"])
        .references("teams", ["id"])
        .null_on_delete()
        .cascade_on_update()
        .initially_deferred()
        .lock(Lock::Shared);
    table.check("users_name_check", col("name").ne(""));
    table.comment("People");
}

#[cfg(feature = "database-postgres")]
#[test]
fn indexes_and_constraints_compile_for_postgres() {
    assert_eq!(
        sql(&postgres().schema().alter("users", keys)),
        [
            r#"create unique index concurrently "users_mail_unique" on "users" ("email")"#,
            r#"alter table "users" add constraint "users_mail_unique" unique using index "users_mail_unique""#,
            r#"create index "users_name_bio_fulltext" on "users" using gin ((to_tsvector('simple', coalesce("name", '')) || to_tsvector('simple', coalesce("bio", ''))))"#,
            r#"alter table "users" add primary key ("id", "team_id")"#,
            r#"alter table "users" add constraint "users_team_id_foreign" foreign key ("team_id") references "teams" ("id") on delete set null on update cascade deferrable initially deferred"#,
            r#"alter table "users" add constraint "users_name_check" check ("name" <> E'')"#,
            r#"comment on table "users" is E'People'"#,
        ]
    );
}

#[cfg(feature = "database-mysql")]
#[test]
fn indexes_and_constraints_compile_for_mysql_and_mariadb() {
    let expected = |empty: &str| {
        [
            "alter table `users` add unique `users_mail_unique`(`email`), lock=none".to_owned(),
            "alter table `users` add fulltext `users_name_bio_fulltext`(`name`, `bio`)".to_owned(),
            "alter table `users` add primary key (`id`, `team_id`)".to_owned(),
            "alter table `users` add constraint `users_team_id_foreign` foreign key (`team_id`) references `teams` (`id`) on delete set null on update cascade, lock=shared".to_owned(),
            format!("alter table `users` add constraint `users_name_check` check (`name` <> {empty})"),
            "alter table `users` comment = 'People'".to_owned(),
        ]
    };

    assert_eq!(sql(&mysql().schema().alter("users", keys)), expected("_utf8mb4 X''"));
    assert_eq!(sql(&mariadb().schema().alter("users", keys)), expected("''"));
}

#[cfg(all(feature = "database-postgres", feature = "database-mysql"))]
#[test]
fn index_algorithms_actions_and_constrained_drops_compile_per_driver() {
    let change = |table: &mut Blueprint| {
        table.index("attributes").algorithm("gin");
        table
            .foreign_id("plan_id")
            .default(1)
            .references("plans")
            .on_delete(ReferentialAction::SetDefault)
            .on_update(ReferentialAction::Cascade);
        table.drop_constrained_foreign_id("team_id").instant();
    };
    assert_eq!(
        sql(&postgres().schema().alter("users", change)),
        [
            r#"alter table "users" add column "plan_id" bigint not null default 1"#,
            r#"alter table "users" add constraint "users_plan_id_foreign" foreign key ("plan_id") references "plans" ("id") on delete set default on update cascade"#,
            r#"create index "users_attributes_index" on "users" using gin ("attributes")"#,
            r#"alter table "users" drop constraint "users_team_id_foreign""#,
            r#"alter table "users" drop column "team_id""#,
        ]
    );
    assert_eq!(
        sql(&mysql().schema().alter("users", change)),
        [
            "alter table `users` add `plan_id` bigint unsigned not null default 1",
            "alter table `users` add constraint `users_plan_id_foreign` foreign key (`plan_id`) references `plans` (`id`) on delete set default on update cascade",
            "alter table `users` add index `users_attributes_index`(`attributes`) using gin",
            "alter table `users` drop foreign key `users_team_id_foreign`",
            "alter table `users` drop `team_id`, algorithm=instant",
        ]
    );
    assert_eq!(
        error(&postgres().schema().alter("users", |table| {
            table.unique("email").algorithm("hash");
        })),
        "`algorithm` applies only to `index`, not to `users_email_unique`"
    );
}

fn documents(table: &mut Blueprint) {
    table.id();
    table.vector("embedding", 3).index();
    table.geography("place").spatial_index();
}

#[cfg(feature = "database-postgres")]
#[test]
fn vectors_compile_for_postgres() {
    assert_eq!(
        sql(&postgres().schema().ensure_vector_extension()),
        ["create extension if not exists vector"]
    );
    assert_eq!(
        sql(&postgres().schema().create("documents", documents)),
        [
            r#"create table "documents" ("id" bigserial not null primary key, "embedding" vector(3) not null, "place" geography(geometry, 4326) not null)"#,
            r#"create index "documents_embedding_vectorindex" on "documents" using hnsw ("embedding" vector_cosine_ops)"#,
            r#"create index "documents_place_spatialindex" on "documents" using gist ("place")"#,
        ]
    );
}

/// MariaDB 11.7 added vectors. The local MariaDB is 10.11, so only the SQL is checked.
#[cfg(feature = "database-mysql")]
#[test]
fn vectors_compile_for_mariadb_only() {
    assert_eq!(
        sql(&mariadb().schema().create("documents", documents)),
        [
            "create table `documents` (`id` bigint unsigned not null auto_increment primary key, `embedding` vector(3) not null, `place` geometry ref_system_id=4326 not null)",
            "alter table `documents` add vector index `documents_embedding_vectorindex`(`embedding`) distance=cosine",
            "alter table `documents` add spatial index `documents_place_spatialindex`(`place`)",
        ]
    );
    assert_eq!(
        error(&mysql().schema().create("documents", documents)),
        "vector columns run only on PostgreSQL with pgvector and on MariaDB 11.7 or later"
    );
    assert_eq!(
        error(&mariadb().schema().ensure_vector_extension()),
        "the vector extension is a PostgreSQL extension"
    );
}

#[test]
fn sqlite_has_no_vectors() {
    assert_eq!(
        error(&sqlite().schema().create("documents", documents)),
        "vector columns run only on PostgreSQL with pgvector and on MariaDB 11.7 or later"
    );
}

#[test]
fn tables_drop_and_rename() {
    let changes = |db: Connection| {
        [
            sql(&db.schema().drop("flights")),
            sql(&db.schema().drop_if_exists("analytics.flights")),
            sql(&db.schema().rename("flights", "trips")),
        ]
        .concat()
    };

    assert_eq!(
        changes(sqlite()),
        [
            "drop table `flights`",
            "drop table if exists `analytics`.`flights`",
            "alter table `flights` rename to `trips`",
        ]
    );
    #[cfg(feature = "database-postgres")]
    assert_eq!(
        changes(postgres()),
        [
            r#"drop table "flights""#,
            r#"drop table if exists "analytics"."flights""#,
            r#"alter table "flights" rename to "trips""#,
            r#"alter index if exists "flights_pkey" rename to "trips_pkey""#,
        ]
    );
    #[cfg(feature = "database-mysql")]
    assert_eq!(
        changes(mysql()),
        [
            "drop table `flights`",
            "drop table if exists `analytics`.`flights`",
            "rename table `flights` to `trips`",
        ]
    );
}

#[test]
fn misused_blueprints_fail_with_the_fix() {
    let db = sqlite();

    assert_eq!(
        error(&db.schema().create("users", |table| {
            table.string("name").unsigned();
        })),
        "`unsigned` doesn't apply to the string column `name`"
    );
    assert_eq!(
        error(&db.schema().create("users", |table| {
            table.drop_column("name");
        })),
        "`drop_column` can't run in `create`; use `alter`"
    );
    assert_eq!(
        error(&db.schema().create("users", |table| {
            table.string("name").change();
        })),
        "`change` can't run in `create`, as on column `name`"
    );
    assert_eq!(
        error(&db.schema().alter("users", |table| {
            table.engine("InnoDB");
        })),
        "`temporary`, `engine`, `charset`, and `collation` apply only to `create`"
    );
    assert_eq!(
        error(&db.schema().create("users", |table| {
            table.full_text("bio");
        })),
        "full-text indexes run on PostgreSQL, MySQL, and MariaDB, not SQLite"
    );
    assert_eq!(
        error(&db.schema().alter("users", |table| {
            table.date("birthday").using(db::raw!("birthday::date"));
        })),
        "`using` converts the values of a column that `change` changes; add `change` to column `birthday`"
    );
    assert_eq!(
        error(&db.schema().create("users", |table| {
            table.integer("number").starting_value(1000);
        })),
        "`starting_value` needs an auto-incrementing column; add `auto_increment` to column `number`"
    );
    let numbered = db.schema().create("invoices", |table| {
        table.integer("number").starting_value(1000).auto_increment();
    });
    assert!(numbered.to_sql().is_ok(), "the modifiers' order doesn't matter");
}

#[cfg(feature = "database-mysql")]
#[test]
fn backslashes_in_mysql_comments_and_mariadb_expressions_need_the_session_mode() {
    assert_eq!(
        error(&mysql().schema().create("files", |table| {
            table.string("path").comment(r"C:\files");
        })),
        r"MySQL and MariaDB read a `\` in comments and enumeration values by the session's `NO_BACKSLASH_ESCAPES` mode, which `to_sql` can't read, as in `C:\files`; await the change instead, which reads the mode"
    );
    assert_eq!(
        error(&mariadb().schema().create("files", |table| {
            table.text("path").default(r"C:\files");
        })),
        r"MySQL and MariaDB read a `\` in checks, generated columns, and the defaults of text and JSON columns, which MariaDB stores as expressions, by the session's `NO_BACKSLASH_ESCAPES` mode, which `to_sql` can't read, as in `C:\files`; await the change instead, which reads the mode"
    );
    assert_eq!(
        error(&mysql().schema().create("files", |table| {
            table.string("path").comment("a\0b");
        })),
        r"MySQL and MariaDB comments and enumeration values can't contain NUL, as in `a\u{0}b`"
    );
    assert_eq!(
        sql(&mysql().schema().create("files", |table| {
            table.string("path").comment("Owner's path");
        })),
        ["create table `files` (`path` varchar(255) not null comment 'Owner''s path')"]
    );
}

#[cfg(feature = "database-mysql")]
#[test]
fn a_connection_that_sets_the_sql_mode_writes_backslashes_for_it() {
    let comment = |url: &str| {
        sql(&connect(url).schema().create("files", |table| {
            table.string("path").comment(r"C:\files");
        }))
    };

    assert_eq!(
        comment("mysql://localhost/laravel?strict=true"),
        [r"create table `files` (`path` varchar(255) not null comment 'C:\\files')"]
    );
    assert_eq!(
        comment("mariadb://localhost/laravel?sql_mode=NO_BACKSLASH_ESCAPES,STRICT_TRANS_TABLES"),
        [r"create table `files` (`path` varchar(255) not null comment 'C:\files')"]
    );

    let initialized = ConnectionConfig::new("mysql://localhost/laravel?strict=true")
        .initialize("SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'");
    let changed = DatabaseManager::new(&Database::default(), "/tmp")
        .connect(initialized)
        .unwrap();
    assert!(
        changed
            .schema()
            .create("files", |table| {
                table.string("path").comment(r"C:\files");
            })
            .to_sql()
            .is_err(),
        "SQL that runs after the mode is set may change it"
    );
}

/// Comments and enumeration values with backslashes, which a session reads by its SQL mode.
#[cfg(feature = "database-mysql")]
async fn backslashes_contract(db: Connection) -> laravel::Result<()> {
    db.schema().drop_if_exists("sb_backslashes").await?;
    db.schema()
        .create("sb_backslashes", |table| {
            table.string("model").comment(r"For example, App\Models\Post");
            table.enumeration("separator", [r"\", "/"]).comment(r"Ends with \");
            table.comment(r"Paths such as C:\files and 'quoted' \n text");
        })
        .await?;

    let columns = db.schema().columns("sb_backslashes").await?;
    assert_eq!(columns[0].comment.as_deref(), Some(r"For example, App\Models\Post"));
    assert_eq!(columns[1].comment.as_deref(), Some(r"Ends with \"));
    assert_eq!(columns[1].type_name, r"enum('\\','/')");
    let table: Option<String> = db
        .query("select table_comment from information_schema.tables where table_schema = database() and table_name = ?")
        .bind("sb_backslashes")
        .scalar()
        .await?;
    assert_eq!(table.as_deref(), Some(r"Paths such as C:\files and 'quoted' \n text"));

    db.schema().drop("sb_backslashes").await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn backslashes_follow_the_session_mode_on_mysql() -> laravel::Result<()> {
    let url = crate::support::mysql_or_mariadb_url().await?;
    backslashes_contract(connect(&url)).await?;
    let literal = DatabaseManager::new(&Database::default(), "/tmp").connect(
        ConnectionConfig::new(url)
            .initialize("SET SESSION sql_mode = CONCAT(@@session.sql_mode, ',NO_BACKSLASH_ESCAPES')"),
    )?;
    backslashes_contract(literal).await
}

/// Create, change, inspect, and drop tables on a real database. The tables start with `sb_`, and
/// the contract drops them first, so it can run again on the same database.
async fn execution_contract(db: Connection) -> laravel::Result<()> {
    let driver = db.driver();
    for table in ["sb_comments", "sb_articles", "sb_posts", "sb_users"] {
        db.schema().drop_if_exists(table).await?;
    }

    db.schema()
        .create("sb_users", |table| {
            table.id();
            table.string("name").comment("Shown on posts");
            table.string("email").unique();
            table.string("motto").default("a, (b");
            table.text("bio").default("it's \"mine\"");
            table.enumeration("role", ["admin", "member"]).default("member");
            table.integer("votes").default(0);
            table.boolean("admin").default(false);
            table.json("settings").nullable();
            table.timestamps();
            table.check("sb_users_votes_check", col("votes").ge(0));
            table.check("sb_users_name_check", col("name").ne("it's nobody"));
        })
        .await?;
    assert!(db.schema().has_table("sb_users").await?);
    assert!(!db.schema().has_table("sb_missing").await?);
    assert!(db.schema().has_column("sb_users", "EMAIL").await?);
    assert!(db.schema().has_index("sb_users", "sb_users_email_unique").await?);
    let columns = db.schema().columns("sb_users").await?;
    let names: Vec<&str> = columns.iter().map(|column| column.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "id",
            "name",
            "email",
            "motto",
            "bio",
            "role",
            "votes",
            "admin",
            "settings",
            "created_at",
            "updated_at"
        ]
    );
    assert!(columns[0].auto_increment);
    assert!(!columns[1].nullable && columns[8].nullable);
    assert!(columns[3].default.is_some() && columns[1].default.is_none());
    let tables: Vec<String> = db
        .schema()
        .tables()
        .await?
        .into_iter()
        .map(|table| table.name)
        .collect();
    assert!(tables.iter().any(|name| name == "sb_users"), "{tables:?}");

    let checks = db.schema().check_constraints("sb_users").await?;
    let votes = checks
        .iter()
        .find(|check| check.name.as_deref() == Some("sb_users_votes_check"))
        .unwrap_or_else(|| panic!("the votes check: {checks:?}"));
    assert!(
        votes.clause.contains("votes") && votes.clause.contains(">="),
        "{votes:?}"
    );
    let name = checks
        .iter()
        .find(|check| check.name.as_deref() == Some("sb_users_name_check"))
        .unwrap_or_else(|| panic!("the name check: {checks:?}"));
    assert!(name.clause.contains("nobody"), "{name:?}");
    let names: Vec<_> = checks.iter().map(|check| check.name.clone()).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
    assert!(db.schema().check_constraints("sb_missing").await?.is_empty());

    let users = || db.table("sb_users");
    users()
        .insert(values! { name: "Taylor", email: "taylor@example.com" })
        .await?;
    let (motto, bio, role, votes): (String, String, String, i64) =
        users().select(["motto", "bio", "role", "votes"]).sole().await?;
    assert_eq!(
        (motto.as_str(), bio.as_str(), role.as_str(), votes),
        ("a, (b", "it's \"mine\"", "member", 0)
    );
    assert!(
        users()
            .insert(values! { name: "Negative", email: "n@example.com", votes: -1 })
            .await
            .is_err()
    );
    assert!(
        users()
            .insert(values! { name: "it's nobody", email: "nobody@example.com" })
            .await
            .is_err()
    );

    db.schema()
        .create("sb_posts", |table| {
            table.id();
            table
                .foreign_id("user_id")
                .references("sb_users")
                .cascade_on_delete()
                .deferrable();
            table.string("title");
            table.text("body").nullable();
            table.integer("price");
            table.integer("quantity").default(1);
            table.integer("total").stored_as(col("price") * col("quantity"));
            table.timestamps();
            table.index(["user_id", "created_at"]).online();
            if driver != Driver::Sqlite {
                table.full_text(["title", "body"]);
            }
        })
        .await?;
    let posts = || db.table("sb_posts");
    posts()
        .insert(values! { user_id: 1, title: "Hello", price: 3, quantity: 4 })
        .await?;
    assert_eq!(posts().value::<i64>("total").await?, Some(12));
    let indexes = db.schema().indexes("sb_posts").await?;
    let index = indexes
        .iter()
        .find(|index| index.name == "sb_posts_user_id_created_at_index")
        .unwrap();
    assert_eq!(index.columns, ["user_id", "created_at"]);
    assert!(!index.unique && !index.primary);
    assert!(indexes.iter().any(|index| index.primary), "{indexes:?}");

    let keys = db.schema().foreign_keys("sb_posts").await?;
    let [key] = keys.as_slice() else {
        panic!("one foreign key: {keys:?}")
    };
    assert_eq!(
        (
            key.columns.as_slice(),
            key.foreign_table.as_str(),
            key.foreign_columns.as_slice()
        ),
        (&["user_id".to_owned()][..], "sb_users", &["id".to_owned()][..])
    );
    assert_eq!(key.on_delete, ReferentialAction::Cascade);
    // MySQL and MariaDB restrict by default, and PostgreSQL and SQLite take no action...
    assert!(
        matches!(key.on_update, ReferentialAction::NoAction | ReferentialAction::Restrict),
        "{key:?}"
    );
    let expected_name = (driver != Driver::Sqlite).then(|| "sb_posts_user_id_foreign".to_owned());
    assert_eq!(key.name, expected_name);
    assert!(db.schema().has_columns("sb_posts", ["TITLE", "body"]).await?);
    assert!(!db.schema().has_columns("sb_posts", ["title", "subtitle"]).await?);

    db.query("create view sb_titles as select title from sb_posts")
        .statement()
        .await?;
    let views = db.schema().views().await?;
    assert!(
        views
            .iter()
            .any(|view| view.name == "sb_titles" && view.definition.contains("title")),
        "{views:?}"
    );
    assert!(db.schema().has_view("SB_TITLES").await?);
    assert!(!db.schema().has_view("sb_posts").await?);
    db.query("drop view sb_titles").statement().await?;
    match driver {
        Driver::Postgres => {
            db.query("create type sb_mood as enum ('happy', 'sad')")
                .statement()
                .await?;
            let types = db.schema().types().await?;
            db.query("drop type sb_mood").statement().await?;
            let mood = types.iter().find(|kind| kind.name == "sb_mood");
            assert_eq!(mood.map(|mood| mood.kind), Some(TypeKind::Enum), "{types:?}");
            assert!(
                !types.iter().any(|kind| kind.name == "_sb_mood"),
                "array types are left out"
            );
        }
        _ => assert_eq!(
            db.schema().types().await.unwrap_err().to_string(),
            "only PostgreSQL has user-defined types"
        ),
    }

    // Child rows can come before their parents, and the checks are back on afterwards...
    if driver != Driver::Postgres {
        db.schema()
            .without_foreign_key_constraints(async |_| {
                db.table("sb_posts")
                    .insert(values! { user_id: 900, title: "Early", price: 1 })
                    .await?;
                db.table("sb_users")
                    .insert(values! { id: 900, name: "Late", email: "late@example.com" })
                    .await?;
                Ok(())
            })
            .await?;
        assert_eq!(posts().filter(col("user_id").eq(900)).count().await?, 1);
    }
    assert!(
        posts()
            .insert(values! { user_id: 901, title: "Orphan", price: 1 })
            .await
            .is_err(),
        "foreign key checks are on again"
    );
    // Inside a transaction, such as a seeder's, the callback runs in a savepoint, and PostgreSQL...
    // checks the references it deferred when it ends...
    {
        db.transaction(async |_| {
            db.schema()
                .without_foreign_key_constraints(async |_| {
                    db.table("sb_posts")
                        .insert(values! { user_id: 903, title: "Seeded", price: 1 })
                        .await?;
                    db.table("sb_users")
                        .insert(values! { id: 903, name: "Seeder", email: "seeder@example.com" })
                        .await?;
                    Ok(())
                })
                .await?;
            let orphan = db
                .transaction(async |_| {
                    posts()
                        .insert(values! { user_id: 904, title: "Orphan", price: 1 })
                        .await
                })
                .await;
            assert!(
                orphan.is_err(),
                "foreign key checks are on again inside the transaction"
            );
            Ok(())
        })
        .await?;
        assert_eq!(posts().filter(col("user_id").eq(903)).count().await?, 1);
        posts().filter(col("user_id").eq(903)).delete().await?;
        db.table("sb_users").filter(col("id").eq(903)).delete().await?;
    }
    if driver == Driver::Sqlite {
        let broken = db
            .schema()
            .without_foreign_key_constraints(async |_| {
                db.table("sb_posts")
                    .insert(values! { user_id: 902, title: "Orphan", price: 1 })
                    .await
            })
            .await;
        assert!(broken.is_err(), "SQLite checks every reference before it commits");
        assert_eq!(posts().filter(col("user_id").eq(902)).count().await?, 0);
    }
    posts().filter(col("user_id").eq(900)).delete().await?;
    db.table("sb_users").filter(col("id").eq(900)).delete().await?;

    // SQLite rebuilds `sb_users` to change a column. Dropping the old table mustn't cascade to the post...
    db.schema()
        .alter("sb_users", |table| {
            table.string("name").length(100).nullable().change();
        })
        .await?;
    assert_eq!(posts().count().await?, 1);
    assert!(
        posts()
            .insert(values! { user_id: 404, title: "Orphan", price: 1 })
            .await
            .is_err(),
        "foreign keys are enforced again after the change"
    );
    if driver == Driver::Sqlite {
        let refused = db
            .transaction(async |tx| {
                tx.schema()
                    .alter("sb_users", |table| {
                        table.string("name").length(120).nullable().change();
                    })
                    .await
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.starts_with(
                "SQLite can't rebuild table `sb_users` inside a transaction while rows in `sb_posts` reference it"
            ),
            "{refused}"
        );
        assert_eq!(posts().count().await?, 1);
    }
    let name = &db.schema().columns("sb_users").await?[1];
    assert!(name.nullable);
    assert_eq!(name.comment, None, "the changed column keeps no comment");
    assert_eq!(users().value::<String>("motto").await?.as_deref(), Some("a, (b"));
    assert!(db.schema().has_index("sb_users", "sb_users_email_unique").await?);
    assert!(
        users()
            .insert(values! { name: "Negative", email: "n@example.com", votes: -1 })
            .await
            .is_err()
    );
    users()
        .insert(values! { name: None::<String>, email: "nameless@example.com" })
        .await?;

    db.schema()
        .alter("sb_users", |table| {
            table.string("nickname").nullable().instant();
            // A negative default is a literal too, which MySQL adds without copying the table...
            table.integer("rank").default(-1).instant();
            table.rename_column("motto", "tagline");
            table.rename_index("sb_users_email_unique", "sb_users_mail_unique");
        })
        .await?;
    let ranks = users().pluck::<i64>("rank").await?;
    assert!(!ranks.is_empty() && ranks.iter().all(|rank| *rank == -1), "{ranks:?}");
    assert!(db.schema().has_column("sb_users", "tagline").await?);
    assert!(db.schema().has_index("sb_users", "sb_users_mail_unique").await?);
    assert!(!db.schema().has_index("sb_users", "sb_users_email_unique").await?);
    db.schema()
        .alter("sb_users", |table| {
            table.timestamp("seen_at").nullable().use_current();
            table.integer("double_votes").stored_as(col("votes") * 2);
            table.string("source").default(db::raw!("lower('WEB')"));
            table.string("code").nullable().unique();
            table.index(["name", "code"]).lock(Lock::None);
        })
        .await?;
    assert!(db.schema().has_index("sb_users", ["name", "code"]).await?);
    assert!(!db.schema().has_index("sb_users", ["code", "name"]).await?);
    assert!(db.schema().has_unique("sb_users", ["code"]).await?);
    assert!(!db.schema().has_unique("sb_users", ["name", "code"]).await?);
    let (source, double_votes): (String, i64) = users()
        .select(["source", "double_votes"])
        .filter(col("email").eq("taylor@example.com"))
        .sole()
        .await?;
    assert_eq!((source.as_str(), double_votes), ("web", 0));
    db.schema()
        .alter("sb_users", |table| {
            table.drop_column(["seen_at", "double_votes", "source", "code"]);
        })
        .await?;
    assert!(!db.schema().has_column("sb_users", "code").await?);
    db.schema()
        .alter("sb_users", |table| {
            table.drop_unique("sb_users_mail_unique");
            table.drop_column("nickname");
            table.drop_check("sb_users_votes_check");
        })
        .await?;
    assert!(!db.schema().has_column("sb_users", "nickname").await?);
    users()
        .insert(values! { name: "Negative", email: "n@example.com", votes: -1 })
        .await?;

    db.schema()
        .alter("sb_posts", |table| {
            table.drop_foreign(["user_id"]);
        })
        .await?;
    posts()
        .insert(values! { user_id: 404, title: "Orphan", price: 1 })
        .await?;
    let constrain = db
        .schema()
        .alter("sb_posts", |table| {
            table.foreign(["user_id"]).references("sb_users", ["id"]);
        })
        .await;
    assert!(constrain.is_err(), "the orphan fails the new foreign key");
    assert_eq!(posts().filter(col("user_id").eq(404)).count().await?, 1);
    db.schema().rename("sb_posts", "sb_articles").await?;
    assert!(db.schema().has_table("sb_articles").await?);
    assert!(!db.schema().has_table("sb_posts").await?);
    if driver != Driver::Sqlite {
        db.schema()
            .alter("sb_articles", |table| {
                table.big_integer("id").change();
                table.drop_primary();
            })
            .await?;
        assert!(
            !db.schema()
                .indexes("sb_articles")
                .await?
                .iter()
                .any(|index| index.primary)
        );
    }

    // Adding an enumeration value and widening an auto-incrementing key are common changes...
    db.schema().drop_if_exists("sb_tickets").await?;
    db.schema()
        .create("sb_tickets", |table| {
            table.increments("id");
            table.enumeration("status", ["open", "closed"]).default("open");
        })
        .await?;
    let tickets = || db.table("sb_tickets");
    tickets().insert(values! { status: "closed" }).await?;
    db.schema()
        .alter("sb_tickets", |table| {
            table.big_increments("id").change();
            table
                .enumeration("status", ["open", "closed", "archived"])
                .default("open")
                .change();
        })
        .await?;
    tickets().insert(values! { status: "archived" }).await?;
    assert!(
        tickets().insert(values! { status: "lost" }).await.is_err(),
        "the new values are still checked"
    );
    assert_eq!(tickets().pluck::<i64>("id").await?, [1, 2]);
    // So is turning an integer flag into a boolean, whose old default PostgreSQL can't cast to it...
    db.schema()
        .alter("sb_tickets", |table| {
            table.integer("urgent").default(1);
        })
        .await?;
    db.schema()
        .alter("sb_tickets", |table| {
            table
                .boolean("urgent")
                .default(false)
                .change()
                .using(db::raw!("urgent <> 0"));
        })
        .await?;
    tickets().insert(values! { status: "open" }).await?;
    assert_eq!(tickets().filter(col("urgent").eq(true)).count().await?, 2);
    assert_eq!(
        tickets()
            .filter(col("status").eq("open"))
            .value::<bool>("urgent")
            .await?,
        Some(false)
    );

    db.schema()
        .alter("sb_tickets", |table| {
            table.foreign_id("owner_id").nullable().references("sb_users");
            table.index("owner_id").algorithm("btree");
        })
        .await?;
    assert!(db.schema().has_index("sb_tickets", ["owner_id"]).await?);
    db.schema()
        .alter("sb_tickets", |table| {
            table.drop_constrained_foreign_id("owner_id");
        })
        .await?;
    assert!(!db.schema().has_column("sb_tickets", "owner_id").await?);
    assert!(!db.schema().has_index("sb_tickets", ["owner_id"]).await?);
    assert!(db.schema().foreign_keys("sb_tickets").await?.is_empty());
    db.schema().drop("sb_tickets").await?;

    db.schema().drop("sb_articles").await?;
    db.schema().drop("sb_users").await?;
    assert!(!db.schema().has_table("sb_users").await?);

    Ok(())
}

/// Changes in a transaction roll back with it on PostgreSQL and SQLite.
async fn transaction_contract(db: Connection) -> laravel::Result<()> {
    db.schema().drop_if_exists("sb_tags").await?;
    let failed = db
        .transaction(async |tx| {
            tx.schema()
                .create("sb_tags", |table| {
                    table.id();
                    table.string("name");
                })
                .await?;
            tx.query("insert into sb_tags (name) values ('rust')").insert().await?;
            tx.schema()
                .alter("sb_tags", |table| {
                    table.string("name").nullable().change();
                })
                .await?;
            assert!(tx.schema().has_table("sb_tags").await?);
            Err::<(), _>(laravel::abort_with(500, "roll back"))
        })
        .await;

    assert_eq!(failed.unwrap_err().to_string(), "roll back");
    assert!(!db.schema().has_table("sb_tags").await?);

    Ok(())
}

#[tokio::test]
async fn schema_builder_runs_on_sqlite() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let url = format!("sqlite://{}?mode=rwc", directory.path().join("schema.sqlite").display());
    execution_contract(connect(&url)).await?;
    transaction_contract(connect(&url)).await
}

#[tokio::test]
async fn sqlite_can_truncate_related_tables_with_foreign_key_checks_off() -> laravel::Result<()> {
    let db = sqlite();
    db.schema()
        .create("users", |table| {
            table.id();
        })
        .await?;
    db.schema()
        .create("posts", |table| {
            table.id();
            table.foreign_id("user_id").constrained();
        })
        .await?;
    db.table("users").insert(values! { id: 41 }).await?;
    db.table("posts").insert(values! { id: 17, user_id: 41 }).await?;

    db.schema()
        .without_foreign_key_constraints(async |_| {
            db.table("users").truncate().await?;
            db.table("posts").truncate().await
        })
        .await?;

    assert_eq!(db.table("users").count().await?, 0);
    assert_eq!(db.table("posts").count().await?, 0);
    assert!(db.table("posts").insert(values! { user_id: 41 }).await.is_err());
    let user = db
        .table("users")
        .insert_get_id(values! { id: None::<i64> }, "id")
        .await?;
    assert_eq!(user, 1);
    assert_eq!(
        db.table("posts").insert_get_id(values! { user_id: user }, "id").await?,
        1
    );
    Ok(())
}

/// A virtual table is one table to an application. SQLite keeps its data in shadow tables.
#[tokio::test]
async fn sqlite_lists_a_virtual_table_without_its_shadow_tables() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let db = connect(&format!(
        "sqlite://{}?mode=rwc",
        directory.path().join("schema.sqlite").display()
    ));
    db.query("create table users (id integer primary key); create virtual table users_search using fts5(email)")
        .unprepared()
        .await?;

    let tables: Vec<String> = db
        .schema()
        .tables()
        .await?
        .into_iter()
        .map(|table| table.name)
        .collect();
    assert_eq!(tables, ["users", "users_search"]);
    Ok(())
}

/// A rebuild keeps what the table had besides its definition: the views that select from it, the
/// keys its `autoincrement` sequence handed out, and a primary key on the column it changes.
#[tokio::test]
async fn sqlite_rebuilds_keep_views_sequences_and_keys() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let db = connect(&format!(
        "sqlite://{}?mode=rwc",
        directory.path().join("rebuild.sqlite").display()
    ));
    db.schema()
        .create("receipts", |table| {
            table.id();
            table.string("number");
        })
        .await?;
    db.query("create view receipt_numbers as select number from receipts")
        .statement()
        .await?;
    db.table("receipts")
        .insert([
            values! { number: "1" },
            values! { number: "2" },
            values! { number: "3" },
        ])
        .await?;
    db.table("receipts").filter(col("id").eq(3)).delete().await?;

    db.schema()
        .alter("receipts", |table| {
            table.string("number").length(20).change();
        })
        .await?;
    assert_eq!(db.table("receipt_numbers").count().await?, 2);
    assert_eq!(
        db.table("receipts")
            .insert_get_id(values! { number: "4" }, "id")
            .await?,
        4
    );

    db.schema()
        .alter("receipts", |table| {
            table.big_integer("id").change();
        })
        .await?;
    let primary: Vec<Vec<String>> = db
        .schema()
        .indexes("receipts")
        .await?
        .into_iter()
        .filter(|index| index.primary)
        .map(|index| index.columns)
        .collect();
    assert_eq!(primary, [["id"]]);

    Ok(())
}

/// SQLite keeps a table's definition as it was written, comments included.
#[tokio::test]
async fn sqlite_rebuilds_tables_whose_definitions_have_comments() -> laravel::Result<()> {
    let db = sqlite();
    db.query(
        "create table notes (\n  id integer primary key, -- the key, (always set)\n  \
         body text /* the note, if any */ -- the last column\n)",
    )
    .statement()
    .await?;
    db.table("notes").insert(values! { id: 1, body: "Hi" }).await?;

    db.schema()
        .alter("notes", |table| {
            table.string("body").nullable().change();
            table.integer("votes").default(0);
            table.check("notes_votes_check", col("votes").ge(0));
        })
        .await?;

    let columns: Vec<(String, bool)> = db
        .schema()
        .columns("notes")
        .await?
        .into_iter()
        .skip(1)
        .map(|column| (column.name, column.nullable))
        .collect();
    assert_eq!(columns, [("body".to_owned(), true), ("votes".to_owned(), false)]);
    assert_eq!(db.table("notes").value::<String>("body").await?.as_deref(), Some("Hi"));
    assert!(db.table("notes").insert(values! { votes: -1 }).await.is_err());

    Ok(())
}

/// Each SQLite connection caches the schema. A connection that last read it before another
/// connection changed a table still finds the columns that change added.
#[tokio::test]
async fn sqlite_changes_see_columns_another_connection_added() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let url = format!("sqlite://{}?mode=rwc", directory.path().join("shared.sqlite").display());
    let single = || {
        let mut config = ConnectionConfig::new(&url);
        config.max_connections = 1;
        DatabaseManager::new(&Database::default(), "/tmp")
            .connect(config)
            .unwrap()
    };
    let (first, second) = (single(), single());
    first
        .schema()
        .create("visits", |table| {
            table.id();
        })
        .await?;
    assert_eq!(second.table("visits").count().await?, 0);
    first
        .schema()
        .alter("visits", |table| {
            table.string("path").nullable();
            table.string("referrer").nullable();
        })
        .await?;

    second
        .schema()
        .alter("visits", |table| {
            table.rename_column("path", "url");
        })
        .await?;
    second
        .schema()
        .alter("visits", |table| {
            table.drop_column("referrer");
        })
        .await?;
    let columns: Vec<String> = second
        .schema()
        .columns("visits")
        .await?
        .into_iter()
        .map(|column| column.name)
        .collect();
    assert_eq!(columns, ["id", "url"]);

    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn schema_builder_runs_on_postgres() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    execution_contract(connect(&url)).await?;
    transaction_contract(connect(&url)).await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn schema_builder_runs_on_mysql() -> laravel::Result<()> {
    execution_contract(connect(&crate::support::mysql_or_mariadb_url().await?)).await
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database with the pgvector extension available"]
async fn vector_columns_run_on_postgres_with_pgvector() -> laravel::Result<()> {
    let config =
        crate::support::fresh_database(&std::env::var("LARAVEL_TEST_POSTGRES_URL")?, "laravel_schema_vector").await?;
    let db = DatabaseManager::new(&Database::default(), "/tmp").connect(config)?;
    db.schema().ensure_vector_extension().await?;
    db.schema()
        .create("sb_documents", |table| {
            table.id();
            table.vector("embedding", 3).index();
        })
        .await?;
    db.table("sb_documents")
        .insert([
            values! { embedding: db::vector([1.0, 0.0, 0.0]) },
            values! { embedding: db::vector([0.0, 1.0, 0.0]) },
        ])
        .await?;
    let nearest: Vec<i64> = db
        .table("sb_documents")
        .similar_to("embedding", [0.9, 0.1, 0.0], 0.5)
        .pluck("id")
        .await?;
    assert_eq!(nearest, [1]);
    assert!(
        db.schema()
            .has_index("sb_documents", "sb_documents_embedding_vectorindex")
            .await?
    );

    Ok(())
}

/// A `Ulid` binds as text. PostgreSQL compares a `char(26)` column with text as text, which no
/// index on the column serves, so a lookup by ULID would read the whole table. A `varchar(26)`
/// column compares with text as itself and uses its index.
#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn ulid_lookups_use_the_columns_index_on_postgres() -> laravel::Result<()> {
    let db = connect(&std::env::var("LARAVEL_TEST_POSTGRES_URL")?);
    db.schema().drop_if_exists("sb_ulids").await?;
    db.schema()
        .create("sb_ulids", |table| {
            table.ulid("id").primary();
            table.ulid("code").unique();
        })
        .await?;
    let id: laravel::str::Ulid = "01ARZ3NDEKTSV4RRFFQ69G5FAV".parse()?;
    db.table("sb_ulids").insert(values! { id: id, code: id }).await?;
    assert_eq!(
        db.table("sb_ulids")
            .filter(col("id").eq(id))
            .value::<laravel::str::Ulid>("code")
            .await?,
        Some(id)
    );

    // With sequential scans off, the table's size doesn't decide the plan: an index the condition...
    // can use shows as an index condition, and one it can't as a filter...
    let plans = db
        .transaction(async |tx| {
            tx.query("SET LOCAL enable_seqscan = off").statement().await?;
            let by_key = db::query!(tx, "EXPLAIN (COSTS OFF) SELECT 1 FROM sb_ulids WHERE id = {id}")
                .select_as::<String>()
                .await?;
            let by_unique = db::query!(tx, "EXPLAIN (COSTS OFF) SELECT 1 FROM sb_ulids WHERE code = {id}")
                .select_as::<String>()
                .await?;
            Ok([by_key, by_unique])
        })
        .await?;
    for plan in plans {
        assert!(
            plan.iter().any(|line| line.trim_start().starts_with("Index Cond:")),
            "a lookup by ULID should use the column's index: {plan:#?}"
        );
    }
    db.schema().drop("sb_ulids").await
}

/// Each column type reads back as its Rust type on every database. Timestamps read as both
/// `Timestamp` and `DateTime`, whether or not the column stores a time zone.
async fn column_values_round_trip(db: Connection) -> laravel::Result<()> {
    use laravel::numeric::Decimal;
    use laravel::time::Timestamp;
    use laravel::time::civil::DateTime;
    use std::net::IpAddr;

    db.schema().drop_if_exists("sb_values").await?;
    db.schema()
        .create("sb_values", |table| {
            table.decimal("price", 8, 2);
            table.date_time("starts_at");
            table.timestamp("ends_at");
            table.timestamps();
            table.timestamp_tz("checked_at");
            table.uuid("token");
            table.ip_address("ip");
            table.mac_address("mac");
        })
        .await?;
    let at: Timestamp = "2026-11-02T13:45:10Z".parse()?;
    db.table("sb_values")
        .insert(values! {
            price: "19.99".parse::<Decimal>()?,
            starts_at: at,
            ends_at: at,
            created_at: at,
            updated_at: at,
            checked_at: at,
            token: "67e55044-10b1-426f-9247-bb680e5fe0c8".parse::<uuid::Uuid>()?,
            ip: "192.168.1.1".parse::<IpAddr>()?,
            mac: "00:1b:44:11:3a:b7",
        })
        .await?;
    let row = || db.table("sb_values");
    let civil: DateTime = "2026-11-02T13:45:10".parse()?;

    assert_eq!(row().value::<Decimal>("price").await?, Some("19.99".parse()?));
    row().increment("price", "0.20".parse::<Decimal>()?).await?;
    assert_eq!(row().value::<Decimal>("price").await?, Some("20.19".parse()?));
    for column in ["starts_at", "ends_at", "created_at", "updated_at", "checked_at"] {
        assert_eq!(row().value::<Timestamp>(column).await?, Some(at), "{column}");
        assert_eq!(row().value::<DateTime>(column).await?, Some(civil), "{column}");
    }
    assert_eq!(
        row().value::<String>("token").await?.as_deref(),
        Some("67e55044-10b1-426f-9247-bb680e5fe0c8")
    );
    assert_eq!(row().value::<IpAddr>("ip").await?, Some("192.168.1.1".parse()?));
    assert_eq!(row().value::<String>("ip").await?.as_deref(), Some("192.168.1.1"));
    assert_eq!(
        row().value::<String>("mac").await?.as_deref(),
        Some("00:1b:44:11:3a:b7")
    );
    db.schema().drop("sb_values").await
}

#[tokio::test]
async fn column_values_round_trip_on_sqlite() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let url = format!("sqlite://{}?mode=rwc", directory.path().join("values.sqlite").display());
    column_values_round_trip(connect(&url)).await
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn column_values_round_trip_on_postgres() -> laravel::Result<()> {
    column_values_round_trip(connect(&std::env::var("LARAVEL_TEST_POSTGRES_URL")?)).await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn column_values_round_trip_on_mysql() -> laravel::Result<()> {
    column_values_round_trip(connect(&crate::support::mysql_or_mariadb_url().await?)).await
}

#[cfg(feature = "database-sqlite")]
#[tokio::test]
async fn schema_transactions_on_sqlite_keep_rows_that_reference_a_rebuilt_table() -> laravel::Result<()> {
    let directory = crate::support::TempDir::new("schema-transaction");
    let db = connect(&format!(
        "sqlite://{}?mode=rwc",
        directory.join("schema.sqlite").display()
    ));
    db.query("CREATE TABLE parents (id INTEGER PRIMARY KEY)")
        .statement()
        .await?;
    db.query(
        "CREATE TABLE children (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parents (id) ON DELETE CASCADE)",
    )
    .statement()
    .await?;
    db.query("INSERT INTO parents (id) VALUES (1)").statement().await?;
    db.query("INSERT INTO children (id, parent_id) VALUES (1, 1)")
        .statement()
        .await?;

    laravel::db::schema::transaction(&db, async |tx| {
        tx.query("CREATE TABLE parents_new (id INTEGER PRIMARY KEY)")
            .statement()
            .await?;
        tx.query("INSERT INTO parents_new SELECT id FROM parents")
            .statement()
            .await?;
        tx.query("DROP TABLE parents").statement().await?;
        tx.query("ALTER TABLE parents_new RENAME TO parents")
            .statement()
            .await?;
        Ok(())
    })
    .await?;
    let children = db.query("SELECT COUNT(*) FROM children").scalar::<i64>().await?;
    assert_eq!(children, Some(1), "dropping the old table doesn't cascade");

    let orphaned = laravel::db::schema::transaction(&db, async |tx| {
        tx.query("DELETE FROM parents").statement().await?;
        Ok(())
    })
    .await;
    assert!(
        orphaned.is_err(),
        "a row that references a missing row fails the transaction"
    );
    let parents = db.query("SELECT COUNT(*) FROM parents").scalar::<i64>().await?;
    assert_eq!(parents, Some(1), "the failed transaction rolls back");
    Ok(())
}

/// The details of tables, columns, and indexes that a schema comparison reads.
#[cfg(any(feature = "database-sqlite", feature = "database-mysql"))]
async fn inspection_details_contract(db: &Connection) -> laravel::Result<()> {
    use laravel::db::schema::GenerationKind;

    let driver = db.driver();
    let mysql = matches!(driver, laravel::db::Driver::MySql | laravel::db::Driver::MariaDb);
    db.schema().drop_if_exists("sb_details").await?;
    let create = if mysql {
        "CREATE TABLE sb_details (id INT PRIMARY KEY, email VARCHAR(255) COLLATE utf8mb4_bin NOT NULL, \
         price INT NOT NULL, doubled INT GENERATED ALWAYS AS (price * 2) STORED, \
         halved INT GENERATED ALWAYS AS (price DIV 2) VIRTUAL, UNIQUE KEY sb_details_email (email(191)), \
         KEY sb_details_price (price DESC)) ENGINE=InnoDB COMMENT='Price list'"
    } else {
        "CREATE TABLE sb_details (id INTEGER PRIMARY KEY, email TEXT NOT NULL, price INTEGER NOT NULL, \
         doubled INTEGER GENERATED ALWAYS AS (price * 2) STORED, halved INTEGER GENERATED ALWAYS AS (price / 2) VIRTUAL)"
    };
    db.query(laravel::db::AssertSqlSafe(create.to_owned()))
        .statement()
        .await?;
    if !mysql {
        db.query("CREATE INDEX sb_details_price ON sb_details (price DESC)")
            .statement()
            .await?;
    }

    let tables = db.schema().tables().await?;
    let table = tables
        .iter()
        .find(|table| table.name == "sb_details")
        .expect("the table");
    assert!(!table.partitioned);
    if mysql {
        assert_eq!(table.comment.as_deref(), Some("Price list"));
        assert_eq!(table.engine.as_deref(), Some("InnoDB"));
        assert!(table.collation.is_some());
        // InnoDB allots pages of 16 KB, and each index of an empty table takes one...
        assert!(table.size.is_some_and(|size| size >= 3 * 16 * 1024), "{table:?}");
    } else {
        assert_eq!((table.comment.as_deref(), table.engine.as_deref()), (None, None));
        assert_eq!(table.size, None);
    }

    let columns = db.schema().columns("sb_details").await?;
    let column = |name: &str| {
        columns
            .iter()
            .find(|column| column.name == name)
            .expect("the column")
            .clone()
    };
    let doubled = column("doubled").generation.expect("a generated column");
    assert_eq!(doubled.kind, GenerationKind::Stored);
    assert_eq!(
        column("halved").generation.expect("a generated column").kind,
        GenerationKind::Virtual
    );
    assert_eq!(column("price").generation, None);
    if mysql {
        assert!(doubled.expression.expect("an expression").contains("price"));
        assert_eq!(column("email").collation.as_deref(), Some("utf8mb4_bin"));
    }

    let indexes = db.schema().indexes("sb_details").await?;
    let price = indexes
        .iter()
        .find(|index| index.name == "sb_details_price")
        .expect("the index");
    assert_eq!(price.descending, [true]);
    assert_eq!(price.lengths, [None]);
    if mysql {
        let email = indexes
            .iter()
            .find(|index| index.name == "sb_details_email")
            .expect("the index");
        assert_eq!(email.lengths, [Some(191)]);
        assert_eq!(email.descending, [false]);
    }

    db.schema().drop_if_exists("sb_details").await?;
    Ok(())
}

#[cfg(feature = "database-sqlite")]
#[tokio::test]
async fn sqlite_reports_generated_columns_and_index_orders() -> laravel::Result<()> {
    let directory = crate::support::TempDir::new("schema-details");
    let db = connect(&format!(
        "sqlite://{}?mode=rwc",
        directory.join("details.sqlite").display()
    ));
    inspection_details_contract(&db).await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn mysql_reports_table_details_generated_columns_and_prefix_lengths() -> laravel::Result<()> {
    let url = crate::support::mysql_or_mariadb_url().await?;
    inspection_details_contract(&connect(&url)).await
}

#[test]
fn databases_are_created_and_dropped_as_php_laravel_writes_them() {
    let utf8 = || SchemaOptions::new().charset("utf8mb4").collation("utf8mb4_unicode_ci");

    #[cfg(feature = "database-mysql")]
    {
        // The name is one identifier, so a dot or a backtick stays inside it, and no table prefix applies...
        let server = DatabaseManager::new(&Database::default(), "/tmp")
            .connect(ConnectionConfig::new("mysql://localhost").prefix("blog_"))
            .unwrap();
        assert_eq!(
            sql(&server.schema().create_database("app.v2")),
            ["create database `app.v2`"]
        );
        assert_eq!(
            sql(&server.schema().drop_database_if_exists("odd`name")),
            ["drop database if exists `odd``name`"]
        );
        for url in ["mysql://localhost", "mariadb://localhost"] {
            assert_eq!(
                sql(&with_schema(url, utf8()).schema().create_database("app")),
                ["create database `app` default character set `utf8mb4` default collate `utf8mb4_unicode_ci`"]
            );
        }
        assert!(error(&mysql().schema().create_database("")).contains("a database needs a name"));
    }

    #[cfg(feature = "database-postgres")]
    {
        // PostgreSQL takes the character set as the encoding, and has no collation clause...
        assert_eq!(
            sql(&with_schema("postgres://localhost/postgres", utf8().charset("utf8"))
                .schema()
                .create_database("app")),
            [r#"create database "app" encoding "utf8""#]
        );
        assert_eq!(
            sql(&postgres().schema().create_database("app")),
            [r#"create database "app""#]
        );
        assert_eq!(
            sql(&postgres().schema().drop_database_if_exists("app")),
            [r#"drop database if exists "app""#]
        );
    }

    // A SQLite database is a file, which the change writes or deletes when it runs...
    assert!(error(&sqlite().schema().create_database("app.sqlite")).contains("as a file"));
    assert!(
        error(
            &with_schema("sqlite::memory:", utf8())
                .schema()
                .drop_database_if_exists("app.sqlite")
        )
        .contains("as a file")
    );
}

#[tokio::test]
async fn sqlite_databases_are_files_under_the_base_path() -> laravel::Result<()> {
    let root = crate::support::TempDir::new("schema-databases");
    let db = DatabaseManager::new(&Database::default(), root.to_path_buf())
        .connect(ConnectionConfig::new("sqlite::memory:"))?;
    let file = root.join("app.sqlite");

    db.schema().create_database("app.sqlite").await?;
    assert_eq!(std::fs::read(&file)?, b"");

    // Unlike PHP Laravel's `File::put`, creating it again fails and keeps the file's rows, as creating
    // a server database that exists does.
    std::fs::write(&file, b"rows")?;
    let error = db.schema().create_database(file.to_str().unwrap()).await.unwrap_err();
    assert!(
        error.to_string().contains("couldn't create the SQLite database"),
        "{error}"
    );
    assert_eq!(std::fs::read(&file)?, b"rows");

    db.schema().drop_database_if_exists("app.sqlite").await?;
    assert!(!file.exists());
    db.schema().drop_database_if_exists("app.sqlite").await?;

    let error = db.schema().create_database(":memory:").await.unwrap_err();
    assert!(error.to_string().contains("isn't a path"), "{error}");
    let error = db.schema().create_database("missing/app.sqlite").await.unwrap_err();
    assert!(
        error.to_string().contains("couldn't create the SQLite database"),
        "{error}"
    );

    let mut tx = db.begin().await?;
    let error = tx.schema().create_database("app.sqlite").await.unwrap_err();
    assert!(error.to_string().contains("outside a transaction"), "{error}");
    tx.rollback().await?;
    assert!(!file.exists());

    let error = db.schema().databases().await.unwrap_err();
    assert!(error.to_string().contains("a SQLite database is a file"), "{error}");

    Ok(())
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn mysql_creates_and_drops_databases_from_a_server_connection() -> laravel::Result<()> {
    let url = crate::support::mysql_or_mariadb_url().await?;
    let (server_url, _) = url.rsplit_once('/').expect("the URL names a database");
    // A connection that selects no database, as a tool that makes the application's database has...
    let server = with_schema(
        server_url,
        SchemaOptions::new().charset("utf8mb4").collation("utf8mb4_unicode_ci"),
    );
    let name = "laravel_schema_created";

    server.schema().drop_database_if_exists(name).await?;
    server.schema().create_database(name).await?;
    let created: Vec<(String, String)> = server
        .query(
            "select default_character_set_name, default_collation_name from information_schema.schemata \
             where schema_name = ?",
        )
        .bind(name)
        .select_as()
        .await?;
    assert_eq!(created, [("utf8mb4".to_owned(), "utf8mb4_unicode_ci".to_owned())]);

    let again = server.schema().create_database(name).await;
    assert!(again.is_err(), "a database that exists isn't created again");

    let listed = server.schema().databases().await?;
    assert!(listed.iter().any(|listed| listed == name), "{listed:?}");
    assert!(
        !listed
            .iter()
            .any(|listed| ["information_schema", "mysql", "performance_schema", "sys"].contains(&listed.as_str())),
        "the server's own databases are left out: {listed:?}"
    );
    let mut sorted = listed.clone();
    sorted.sort();
    assert_eq!(listed, sorted);

    server.schema().drop_database_if_exists(name).await?;
    server.schema().drop_database_if_exists(name).await?;
    assert!(!server.schema().databases().await?.iter().any(|listed| listed == name));
    let left: Option<String> = server
        .query("select schema_name from information_schema.schemata where schema_name = ?")
        .bind(name)
        .scalar()
        .await?;
    assert!(left.is_none());
    server.close().await;

    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_lists_the_databases_on_the_server() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let (server_url, _) = url.rsplit_once('/').expect("the URL names a database");
    let server = connect(&format!("{server_url}/postgres"));
    let name = "laravel_schema_listed";

    server.schema().drop_database_if_exists(name).await?;
    server.schema().create_database(name).await?;
    let listed = server.schema().databases().await?;
    assert!(listed.iter().any(|listed| listed == name), "{listed:?}");
    assert!(listed.iter().any(|listed| listed == "postgres"), "{listed:?}");
    assert!(
        !listed.iter().any(|listed| listed.starts_with("template")),
        "the template databases are left out: {listed:?}"
    );

    server.schema().drop_database_if_exists(name).await?;
    assert!(!server.schema().databases().await?.iter().any(|listed| listed == name));
    server.close().await;

    Ok(())
}
