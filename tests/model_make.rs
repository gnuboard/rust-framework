//! Models built without storing them, from a create builder or a factory.

use std::net::IpAddr;

use crate::support::statements;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::model::{self, BelongsTo, Faker, Fill, HasMany, IntoCreate, create, factory, model};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

#[model(table = "make_authors")]
pub struct Author {
    pub id: i64,
    pub name: String,
}

#[factory(Author)]
pub struct AuthorFactory;

impl AuthorFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<Author> {
        create!(Author { name: fake.name() })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, db::Embed)]
pub struct Money {
    pub amount: i64,
    pub currency: String,
}

#[model(table = "make_articles")]
pub struct Article {
    pub id: i64,
    pub author_id: i64,
    pub title: String,
    pub summary: Option<String>,
    #[default]
    pub votes: i64,
    #[embed]
    pub price: Money,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[belongs_to]
    pub author: BelongsTo<Author>,
    #[has_many]
    pub visits: HasMany<Visit>,
}

#[factory(Article)]
pub struct ArticleFactory;

impl ArticleFactory {
    fn definition(_fake: &mut Faker) -> impl IntoCreate<Article> {
        create!(Article {
            author: Author::factory(),
            title: "From the factory",
            price: (Money {
                amount: 500,
                currency: "USD".to_owned(),
            }),
        })
    }

    pub fn popular(self) -> Self {
        self.state(|article, _| article.votes(100))
    }
}

#[model(table = "make_visits")]
pub struct Visit {
    pub id: laravel::str::Uuid,
    pub article_id: i64,
    /// A column whose type has no empty value.
    pub written_from: IpAddr,
}

#[derive(Fill)]
#[fills(Article)]
pub struct NewArticle {
    pub title: String,
    pub summary: Option<String>,
}

/// An application whose database has no tables, so any statement a test runs fails.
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

#[tokio::test]
async fn a_create_builder_makes_a_model_without_storing_it() -> laravel::Result<()> {
    app()
        .scope(async || {
            let (article, sql) = statements(async || {
                model::make(Article::create().author_id(7).title("Draft").price(Money {
                    amount: 1200,
                    currency: "EUR".to_owned(),
                }))
                .await
            })
            .await?;
            assert!(sql.is_empty(), "making a model runs no statement: {sql:#?}");

            // The columns that were set hold their values...
            assert_eq!((article.author_id, article.title.as_str()), (7, "Draft"));
            assert_eq!((article.price.amount, article.price.currency.as_str()), (1200, "EUR"));
            // ...and the rest hold their types' empty values, with no key and no timestamps.
            assert_eq!((article.id, article.votes, article.summary.as_deref()), (0, 0, None));
            assert_eq!(article.created_at, Timestamp::UNIX_EPOCH);

            // `create!` and a fill struct make a model the same way.
            let article = model::make(create!(Article {
                author_id: 7,
                votes: 3,
                ..NewArticle {
                    title: "Filled".to_owned(),
                    summary: Some("In short".to_owned()),
                }
            }))
            .await?;
            assert_eq!((article.title.as_str(), article.votes), ("Filled", 3));
            assert_eq!(article.summary.as_deref(), Some("In short"));
            assert_eq!((article.price.amount, article.price.currency.as_str()), (0, ""));

            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_factory_makes_a_model_without_creating_its_parents() -> laravel::Result<()> {
    app()
        .scope(async || {
            let (article, sql) = statements(async || Article::factory().popular().make().await).await?;
            assert!(sql.is_empty(), "the definition's author isn't created: {sql:#?}");

            assert_eq!((article.title.as_str(), article.votes), ("From the factory", 100));
            assert_eq!(article.price.amount, 500);
            assert_eq!(
                article.author_id, 0,
                "the parent the definition would create is left out"
            );

            let author = Author::factory().make().await?;
            assert!(!author.name.is_empty());

            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_made_model_gets_a_generated_key_and_needs_columns_without_an_empty_value() -> laravel::Result<()> {
    app()
        .scope(async || {
            let address: IpAddr = "203.0.113.7".parse().unwrap();
            let visit = model::make(Visit::create().article_id(1).written_from(address)).await?;
            assert!(!visit.id.is_nil(), "a key the application generates is generated");
            assert_eq!(visit.written_from, address);

            let error = model::make(Visit::create().article_id(1))
                .await
                .expect_err("`written_from` has no empty value");
            let message = error.to_string();
            assert!(message.contains("`written_from`"), "{message}");

            Ok(())
        })
        .await
}
