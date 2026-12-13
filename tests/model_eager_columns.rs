//! Eager loads that read only some of the related model's columns.

use std::net::IpAddr;

use crate::support::statements;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::model::{BelongsTo, BelongsToMany, HasMany, ModelList, Relation, join_row, model};
use laravel::testing::prelude::*;

#[model(table = "authors")]
pub struct Author {
    pub id: i64,
    pub name: String,
    #[has_many]
    pub articles: HasMany<Article>,
    #[belongs_to_many]
    pub badges: BelongsToMany<Badge, Award>,
}

#[model(table = "articles")]
pub struct Article {
    pub id: i64,
    pub author_id: i64,
    pub title: String,
    pub body: String,
    pub summary: Option<String>,
    pub votes: i64,
    pub featured: bool,
    #[belongs_to]
    pub author: BelongsTo<Author>,
    #[has_many]
    pub notes: HasMany<Note>,
}

#[model(table = "notes")]
pub struct Note {
    pub id: i64,
    pub article_id: i64,
    pub body: String,
    /// A column whose type has no placeholder.
    pub written_from: IpAddr,
}

#[model(table = "badges")]
pub struct Badge {
    pub id: i64,
    pub name: String,
    pub description: String,
}

#[join_row(table = "author_badge")]
pub struct Award {
    pub level: String,
}

fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .create()
}

/// Taylor wrote "One" (10 votes) and "Two" (30 votes), and Abigail wrote "Three". "One" has two
/// notes. Taylor holds the gold "Founder" badge.
async fn seed() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("authors", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    connection
        .schema()
        .create("articles", |table| {
            table.id();
            table.big_integer("author_id");
            table.string("title");
            table.text("body");
            table.string("summary").nullable();
            table.big_integer("votes");
            table.boolean("featured");
        })
        .await?;
    connection
        .schema()
        .create("notes", |table| {
            table.id();
            table.big_integer("article_id");
            table.string("body");
            table.string("written_from");
        })
        .await?;
    connection
        .schema()
        .create("badges", |table| {
            table.id();
            table.string("name");
            table.text("description");
        })
        .await?;
    connection
        .schema()
        .create("author_badge", |table| {
            table.big_integer("author_id");
            table.big_integer("badge_id");
            table.string("level");
        })
        .await?;

    db::table("authors")
        .insert([db::values! { name: "Taylor" }, db::values! { name: "Abigail" }])
        .await?;
    db::table("articles")
        .insert([
            db::values! { author_id: 1, title: "One", body: "long one", summary: "s1", votes: 10, featured: true },
            db::values! { author_id: 1, title: "Two", body: "long two", summary: "s2", votes: 30, featured: true },
            db::values! { author_id: 2, title: "Three", body: "long three", summary: "s3", votes: 20, featured: true },
        ])
        .await?;
    db::table("notes")
        .insert([
            db::values! { article_id: 1, body: "a", written_from: "203.0.113.7" },
            db::values! { article_id: 1, body: "b", written_from: "203.0.113.8" },
        ])
        .await?;
    db::table("badges")
        .insert(db::values! { name: "Founder", description: "long description" })
        .await?;
    db::table("author_badge")
        .insert(db::values! { author_id: 1, badge_id: 1, level: "gold" })
        .await?;

    Ok(())
}

/// The one statement among `sql` that reads `table`.
fn reading<'a>(sql: &'a [String], table: &str) -> &'a str {
    let from = format!("from `{table}`");
    let mut reads = sql.iter().filter(|statement| statement.to_lowercase().contains(&from));
    let statement = reads
        .next()
        .unwrap_or_else(|| panic!("no statement reads `{table}`: {sql:#?}"));
    assert!(
        reads.next().is_none(),
        "more than one statement reads `{table}`: {sql:#?}"
    );
    statement
}

#[tokio::test]
async fn an_eager_load_reads_only_the_named_columns_and_the_key() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let (authors, sql) = statements(async || {
                Author::query()
                    .with(Author::articles.only((Article::title, Article::votes)))
                    .order_by(Author::id)
                    .get()
                    .await
            })
            .await?;

            let articles = reading(&sql, "articles");
            for read in ["`articles`.`id`", "`articles`.`title`", "`articles`.`votes`"] {
                assert!(articles.contains(read), "{read} is read: {articles}");
            }
            for left_out in ["body", "summary", "featured"] {
                assert!(!articles.contains(left_out), "`{left_out}` is left out: {articles}");
            }

            // The named columns and the key hold the rows' values...
            let read: Vec<(i64, &str, i64)> = authors[0]
                .articles
                .iter()
                .map(|article| (article.id, article.title.as_str(), article.votes))
                .collect();
            assert_eq!(read, [(1, "One", 10), (2, "Two", 30)]);
            assert_eq!(authors[1].articles.len(), 1);

            // ...and the other fields hold placeholders, not the rows' values.
            let article = &authors[0].articles[0];
            assert_eq!(article.body, "");
            assert_eq!(article.summary, None);
            assert_eq!(article.author_id, 0);
            assert!(!article.featured);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn an_array_of_columns_of_one_type_names_them_too() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let mut authors = Author::query().order_by(Author::id).get().await?;
            let ((), sql) = statements(async || authors.load(Author::articles.only([Article::title])).await).await?;

            assert!(!reading(&sql, "articles").contains("votes"));
            assert_eq!(authors[0].articles[1].title, "Two");
            assert_eq!(authors[0].articles[1].votes, 0);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn nested_relations_still_find_their_rows() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let (authors, sql) = statements(async || {
                Author::query()
                    .with(
                        Author::articles
                            .only([Article::title])
                            .with((Article::author, Article::notes)),
                    )
                    .order_by(Author::id)
                    .get()
                    .await
            })
            .await?;

            // `Article::author` matches by `author_id`, so the load reads it without being asked...
            let articles = reading(&sql, "articles");
            assert!(articles.contains("`articles`.`author_id`, "), "{articles}");
            assert!(!articles.contains("body"), "{articles}");

            let article = &authors[0].articles[0];
            assert_eq!(article.author_id, 1);
            assert_eq!(article.author.name, "Taylor");
            // ...and `Article::notes` matches by the key, which every load reads.
            assert_eq!(article.notes.len(), 2);
            assert_eq!(authors[0].articles[1].notes.len(), 0);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn clauses_and_per_parent_limits_combine_with_named_columns() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let top = |authors: &[Author]| -> Vec<Vec<String>> {
                authors
                    .iter()
                    .map(|author| author.articles.iter().map(|article| article.title.clone()).collect())
                    .collect()
            };

            // The clauses may name a column that the load doesn't read...
            let authors = Author::query()
                .with(
                    Author::articles
                        .only([Article::title])
                        .query(|articles| articles.order_by(Article::votes.desc()).limit(1)),
                )
                .order_by(Author::id)
                .get()
                .await?;
            assert_eq!(top(&authors), [vec!["Two"], vec!["Three"]]);
            assert_eq!(authors[0].articles[0].votes, 0);

            // ...and `only` may come after `query`.
            let authors = Author::query()
                .with(
                    Author::articles
                        .query(|articles| articles.filter(Article::votes.lt(25)))
                        .only([Article::title]),
                )
                .order_by(Author::id)
                .get()
                .await?;
            assert_eq!(top(&authors), [vec!["One"], vec!["Three"]]);
            assert_eq!(authors[0].articles[0].body, "");

            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_many_to_many_load_keeps_its_whole_join_row() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let (authors, sql) = statements(async || {
                Author::query()
                    .with(Author::badges.only([Badge::name]))
                    .order_by(Author::id)
                    .get()
                    .await
            })
            .await?;

            let badges = reading(&sql, "badges");
            assert!(!badges.contains("description"), "{badges}");

            let badge = &authors[0].badges[0];
            assert_eq!((badge.id, badge.name.as_str()), (1, "Founder"));
            assert_eq!(badge.description, "");
            assert_eq!(badge.join.level, "gold");
            assert!(authors[1].badges.is_empty());

            Ok(())
        })
        .await
}

#[tokio::test]
async fn mentions_of_one_relation_read_the_columns_of_them_all() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let (authors, sql) = statements(async || {
                Author::query()
                    .with(Author::articles.only([Article::title]))
                    .with(Author::articles.only([Article::votes]))
                    .order_by(Author::id)
                    .get()
                    .await
            })
            .await?;
            let articles = reading(&sql, "articles");
            assert!(!articles.contains("body"), "{articles}");
            assert_eq!(
                (authors[0].articles[0].title.as_str(), authors[0].articles[0].votes),
                ("One", 10)
            );

            // A mention that names no columns needs them all.
            let authors = Author::query()
                .with(Author::articles.only([Article::title]))
                .with(Author::articles.with(Article::notes))
                .order_by(Author::id)
                .get()
                .await?;
            assert_eq!(authors[0].articles[0].body, "long one");

            // A later `only` on one mention replaces the earlier one.
            let authors = Author::query()
                .with(Author::articles.only([Article::title]).only([Article::votes]))
                .order_by(Author::id)
                .get()
                .await?;
            assert_eq!(
                (authors[0].articles[0].title.as_str(), authors[0].articles[0].votes),
                ("", 10)
            );

            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_column_without_a_placeholder_cant_be_left_out() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let error = Article::query()
                .with(Article::notes.only([Note::body]))
                .get()
                .await
                .expect_err("`written_from` has no placeholder");
            let message = error.to_string();
            assert!(
                message.contains("`only` can't leave out `Note::written_from`"),
                "{message}"
            );

            // Naming the column loads it.
            let articles = Article::query()
                .with(Article::notes.only((Note::body, Note::written_from)))
                .order_by(Article::id)
                .get()
                .await?;
            let note = &articles[0].notes[0];
            assert_eq!(note.written_from.to_string(), "203.0.113.7");
            assert_eq!(note.article_id, 0);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn saving_a_partly_loaded_model_writes_only_what_changed() -> laravel::Result<()> {
    app()
        .scope(async || {
            seed().await?;
            let mut authors = Author::query()
                .with(Author::articles.only([Article::title]))
                .order_by(Author::id)
                .get()
                .await?;
            let article = &mut authors[0].articles[0];
            article.update().title("Renamed").await?;

            let stored = Article::query().find_or_fail(1).await?;
            assert_eq!(stored.title, "Renamed");
            assert_eq!(
                (stored.body.as_str(), stored.votes, stored.featured),
                ("long one", 10, true)
            );

            Ok(())
        })
        .await
}
