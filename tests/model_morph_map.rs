//! `AnyMorph` relations, which read the models of the morph map that packages fill at boot.
//!
//! The morph map belongs to the process, so these models have names that no other test
//! registers, and only the first test reads names the map doesn't hold or turns on
//! `enforce_morph_map`.

use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::model::{self, AnyMorph, MorphMany, MorphRelation, MorphTo, MorphType, create, model, update};
use laravel::testing::prelude::*;
use serde_json::json;

#[model(morph = "map_article")]
pub struct Article {
    pub id: i64,
    pub title: String,
    #[morph_many(Attachment::attachable)]
    pub attachments: MorphMany<Attachment>,
}

#[model(morph = "map_photo")]
pub struct Photo {
    pub id: i64,
    pub url: String,
}

#[model(morph = "map_note")]
pub struct Note {
    pub id: i64,
    pub body: String,
}

/// Two models with one morph name, which the morph map can't hold together.
#[model(table = "notes", morph = "map_clash")]
pub struct FirstClash {
    pub id: i64,
}

#[model(table = "notes", morph = "map_clash")]
pub struct SecondClash {
    pub id: i64,
}

#[model]
pub struct Attachment {
    pub id: i64,
    pub name: String,
    pub attachable_type: Option<MorphType<AnyMorph<i64>>>,
    pub attachable_id: Option<i64>,
    #[morph_to]
    pub attachable: MorphTo<Option<AnyMorph<i64>>>,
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

/// Article 1, photo 1, and note 1 share a key. Attachment 3 refers to the model of a package that
/// is gone, attachment 5 to an article that no longer exists, and attachment 6 to a note.
async fn seed() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("articles", |table| {
            table.id();
            table.string("title");
        })
        .await?;
    connection
        .schema()
        .create("photos", |table| {
            table.id();
            table.string("url");
        })
        .await?;
    connection
        .schema()
        .create("notes", |table| {
            table.id();
            table.string("body");
        })
        .await?;
    connection
        .schema()
        .create("attachments", |table| {
            table.id();
            table.string("name");
            table.nullable_morphs("attachable");
        })
        .await?;

    db::table("articles").insert(db::values! { title: "One" }).await?;
    db::table("photos").insert(db::values! { url: "a.png" }).await?;
    db::table("notes").insert(db::values! { body: "kept" }).await?;
    db::table("attachments")
        .insert([
            db::values! { name: "to article", attachable_type: "map_article", attachable_id: 1 },
            db::values! { name: "to photo", attachable_type: "map_photo", attachable_id: 1 },
            db::values! { name: "to package", attachable_type: "Modules\\Gone\\Models\\Thing", attachable_id: 7 },
            db::values! { name: "loose", attachable_type: None::<String>, attachable_id: None::<i64> },
            db::values! { name: "to missing article", attachable_type: "map_article", attachable_id: 99 },
            db::values! { name: "to note", attachable_type: "map_note", attachable_id: 1 },
        ])
        .await?;

    Ok(())
}

/// Each attachment's name with what its `attachable` holds.
fn targets(attachments: &[Attachment]) -> Vec<(&str, String)> {
    attachments
        .iter()
        .map(|attachment| {
            let target = match &*attachment.attachable {
                None => "nothing".to_owned(),
                Some(target) => {
                    if let Some(article) = target.model::<Article>() {
                        format!("article {}", article.title)
                    } else if let Some(photo) = target.model::<Photo>() {
                        format!("photo {}", photo.url)
                    } else if let Some(note) = target.model::<Note>() {
                        format!("note {}", note.body)
                    } else {
                        assert!(!target.is_resolved());
                        format!("unresolved {} {}", target.name(), target.key())
                    }
                }
            };
            (attachment.name.as_str(), target)
        })
        .collect()
}

async fn load() -> laravel::Result<Vec<Attachment>> {
    Attachment::query()
        .with(Attachment::attachable)
        .order_by(Attachment::id)
        .get()
        .await
}

#[tokio::test]
async fn an_any_morph_loads_the_models_of_the_morph_map_and_reads_other_names_unresolved() -> laravel::Result<()> {
    model::register_morph::<Article>();
    model::register_morph::<Photo>();
    model::register_morph::<Photo>();
    model::forget_morph::<Note>();

    app()
        .scope(async || {
            seed().await?;
            let attachments = load().await?;
            assert_eq!(
                targets(&attachments),
                [
                    ("to article", "article One".to_owned()),
                    ("to photo", "photo a.png".to_owned()),
                    ("to package", "unresolved Modules\\Gone\\Models\\Thing 7".to_owned()),
                    ("loose", "nothing".to_owned()),
                    ("to missing article", "nothing".to_owned()),
                    ("to note", "unresolved map_note 1".to_owned()),
                ]
            );
            assert_eq!(
                attachments[2].attachable_type.as_ref().map(MorphType::name),
                Some("Modules\\Gone\\Models\\Thing")
            );
            let first = attachments[0].attachable().first().await?.expect("article 1");
            assert_eq!(first.model::<Article>().map(|article| article.id), Some(1));
            let gone = attachments[2].attachable().first().await?.expect("an unresolved value");
            assert!(!gone.is_resolved());
            assert_eq!(
                serde_json::to_value(&attachments[2])?["attachable"],
                serde_json::Value::Null,
                "an unresolved value serializes as null"
            );

            assert_eq!(
                Attachment::query().has(Attachment::attachable).count().await?,
                2,
                "`has` reaches only the models that the morph map holds"
            );
            let titled = Attachment::query()
                .has_where(Attachment::attachable.of::<Article>(), Article::title.eq("One"))
                .pluck(Attachment::name)
                .await?;
            assert_eq!(titled, ["to article"]);

            model::register_morph::<Note>();
            assert_eq!(targets(&load().await?)[5], ("to note", "note kept".to_owned()));
            assert!(model::morph_names().contains(&"map_note"));

            assert!(model::forget_morph::<Note>());
            assert!(!model::forget_morph::<Note>());
            assert!(!model::morph_names().contains(&"map_note"));
            assert_eq!(
                targets(&load().await?)[5],
                ("to note", "unresolved map_note 1".to_owned()),
                "a forgotten model reads as unresolved again"
            );

            let gone = MorphType::<AnyMorph<i64>>::from_name("Modules\\Gone\\Models\\Thing");
            assert_eq!(gone.as_ref().map(MorphType::name), Some("Modules\\Gone\\Models\\Thing"));
            assert_eq!(MorphType::<AnyMorph<i64>>::parse("Modules\\Gone\\Models\\Thing"), None);

            model::enforce_morph_map(true);
            let enforced_name = MorphType::<AnyMorph<i64>>::from_name("Modules\\Gone\\Models\\Thing");
            let enforced = Attachment::query().get().await;
            let listed = Attachment::query()
                .filter(Attachment::id.is_in([1, 2]))
                .with(Attachment::attachable)
                .get()
                .await;
            model::enforce_morph_map(false);
            assert_eq!(enforced_name, None);
            let error = enforced.expect_err("the morph map doesn't hold `Modules\\Gone\\Models\\Thing`");
            assert!(
                error
                    .to_string()
                    .contains("`Modules\\Gone\\Models\\Thing` isn't a morph name of `AnyMorph<i64>`"),
                "{error}"
            );
            assert_eq!(listed?.len(), 2);

            // More names outside the map than the process keeps, 1,024, still read: the values
            // past the limit own their names.
            let overflow: Vec<String> = (0..1100)
                .map(|i| format!("Modules\\Overflow{i}\\Models\\Thing"))
                .collect();
            for name in &overflow {
                let morph = MorphType::<AnyMorph<i64>>::from_name(name);
                assert_eq!(morph.as_ref().map(MorphType::name), Some(name.as_str()));
            }
            db::table("attachments")
                .insert(
                    overflow
                        .iter()
                        .map(|name| db::values! { name: "overflow", attachable_type: name.clone(), attachable_id: 1 })
                        .collect::<Vec<_>>(),
                )
                .await?;
            let read = Attachment::query()
                .filter(Attachment::name.eq("overflow"))
                .with(Attachment::attachable)
                .order_by(Attachment::id)
                .get()
                .await?;
            assert_eq!(read.len(), 1100);
            for (attachment, name) in read.iter().zip(&overflow) {
                assert_eq!(
                    attachment.attachable_type.as_ref().map(MorphType::name),
                    Some(name.as_str())
                );
                let target = attachment.attachable.as_ref().expect("an unresolved value");
                assert!(!target.is_resolved());
                assert_eq!((target.name(), *target.key()), (name.as_str(), 1));
            }

            Ok(())
        })
        .await
}

#[tokio::test]
async fn an_any_morph_relation_writes_finds_and_serializes_the_models_of_the_morph_map() -> laravel::Result<()> {
    model::register_morph::<Article>();
    model::register_morph::<Photo>();

    app()
        .scope(async || {
            seed().await?;
            let article = Article::find_or_fail(1).await?;
            let photo = Photo::find_or_fail(1).await?;

            let through = create!(article.attachments() { name: "through" }).await?;
            assert_eq!(
                (
                    through.attachable_type.as_ref().map(MorphType::name),
                    through.attachable_id
                ),
                (Some("map_article"), Some(1))
            );

            let mut direct = create!(Attachment {
                name: "direct",
                attachable: &photo
            })
            .await?;
            assert_eq!(direct.attachable_type.as_ref().map(MorphType::name), Some("map_photo"));
            update!(direct { attachable: &article }).await?;
            assert_eq!(direct.attachable_type, Some(MorphType::of::<Article>()));

            let names = article
                .attachments()
                .order_by(Attachment::id)
                .pluck(Attachment::name)
                .await?;
            assert_eq!(names, ["to article", "through", "direct"]);

            let loaded = Attachment::query()
                .with(Attachment::attachable)
                .find_or_fail(direct.id)
                .await?;
            assert_eq!(
                serde_json::to_value(&loaded)?,
                json!({
                    "id": direct.id,
                    "name": "direct",
                    "attachable_type": "map_article",
                    "attachable_id": 1,
                    "attachable": { "id": 1, "title": "One" },
                })
            );
            let held = loaded.attachable.as_ref().cloned().expect("article 1");
            assert!(held.is::<Article>());
            assert_eq!(
                held.into_model::<Article>().map(|article| article.title).ok(),
                Some("One".to_owned())
            );

            let found = AnyMorph::<i64>::find("map_photo", 1).await?.expect("photo 1");
            assert_eq!(found.model::<Photo>().map(|photo| photo.url.as_str()), Some("a.png"));
            assert!(AnyMorph::<i64>::find("map_photo", 99).await?.is_none());
            assert_eq!(
                MorphType::<AnyMorph<i64>>::from_name("map_photo"),
                Some(MorphType::of::<Photo>())
            );

            assert_eq!(model::register_morph::<FirstClash>(), None);
            let replaced = model::register_morph::<SecondClash>().expect("`FirstClash` had the name");
            assert!(replaced.ends_with("FirstClash"), "{replaced}");
            assert_eq!(
                model::morph_names().iter().filter(|name| **name == "map_clash").count(),
                1,
                "the later model replaces the earlier one, as a later `Relation::morphMap` call does"
            );
            assert_eq!(
                model::register_morph::<SecondClash>(),
                None,
                "registering again changes nothing"
            );
            assert!(
                AnyMorph::<i64>::find("Modules\\Gone\\Models\\Thing", 7)
                    .await?
                    .is_none()
            );

            Ok(())
        })
        .await
}
