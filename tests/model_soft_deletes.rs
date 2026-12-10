use std::sync::Mutex;

use crate::support::on_each_database;
use futures_util::TryStreamExt;
use laravel::config::database::ConnectionConfig;
use laravel::container::Inject;
use laravel::db::{self, col};
use laravel::event::Event;
use laravel::model::{
    BelongsTo, BelongsToMany, Deleted, HasMany, HasManyThrough, HasOne, Hooks, ModelList, ModelNotFound, MorphMany,
    MorphTo, MorphType, Relation, SoftDeletes, Updated, model, morph,
};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

#[model(soft_deletes)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub deleted_at: Option<Timestamp>,
    #[has_many]
    pub posts: HasMany<Post>,
    #[has_one(latest_of_many)]
    pub latest_post: HasOne<Option<Post>>,
    #[has_many_through(User::posts, Post::comments)]
    pub comments: HasManyThrough<Comment>,
}

#[model(soft_deletes, hooks)]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub votes: i64,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub deleted_at: Option<Timestamp>,
    #[belongs_to]
    pub user: BelongsTo<Option<User>>,
    #[has_many]
    pub comments: HasMany<Comment>,
    #[belongs_to_many]
    pub tags: BelongsToMany<Tag>,
    #[morph_many(Reaction::reactable)]
    pub reactions: MorphMany<Reaction>,
}

impl Hooks for Post {
    async fn deleting(&self) -> laravel::Result<()> {
        laravel::abort_if(self.title == "Locked", 409)
    }
}

/// A model without soft deletes, whose `delete` removes its row.
#[model]
pub struct Comment {
    pub id: i64,
    pub post_id: i64,
    pub body: String,
    #[belongs_to]
    pub post: BelongsTo<Option<Post>>,
}

#[model(soft_deletes)]
pub struct Tag {
    pub id: i64,
    pub name: String,
    pub deleted_at: Option<Timestamp>,
    #[belongs_to_many]
    pub posts: BelongsToMany<Post>,
}

#[morph]
pub enum Reactable {
    Post(Post),
}

/// Its type and key columns always hold a value, and the post they name may be soft deleted, so
/// the relation is an `Option`.
#[model(soft_deletes)]
pub struct Reaction {
    pub id: i64,
    pub kind: String,
    pub reactable_type: MorphType<Reactable>,
    pub reactable_id: i64,
    pub deleted_at: Option<Timestamp>,
    #[morph_to]
    pub reactable: MorphTo<Option<Reactable>>,
}

/// A soft-deleting model that relates to its own table.
#[model(soft_deletes)]
pub struct Category {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub deleted_at: Option<Timestamp>,
    #[has_many(foreign_key = "parent_id")]
    pub children: HasMany<Category>,
}

/// A model whose `deleted_at` field is the column `removed_at`.
#[model(soft_deletes)]
pub struct Note {
    pub id: i64,
    pub body: String,
    #[column("removed_at")]
    pub deleted_at: Option<Timestamp>,
}

#[derive(Default)]
struct Recorded(Mutex<Vec<String>>);

impl Recorded {
    fn push(&self, event: String) {
        self.0.lock().unwrap().push(event);
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

fn app(connection: ConnectionConfig) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .with_services(|app| {
            app.instance(Recorded::default());
        })
        .with_events(|events, _| {
            events.listen(|event: Event<Deleted<Post>>, recorded: Inject<Recorded>| async move {
                recorded.push(format!(
                    "deleted {} trashed={}",
                    event.model.title,
                    event.model.trashed()
                ));
            });
            events.listen(|event: Event<Updated<Post>>, recorded: Inject<Recorded>| async move {
                let columns: Vec<&str> = event.changes.iter().map(|change| change.column).collect();
                recorded.push(format!("updated {} {columns:?}", event.model.title));
            });
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/posts/{post}", |post: Post| async move { post.title });
                route.scope_bindings().group(|route| {
                    route.get("/users/{user}/posts/{post}", |user: User, post: Post| async move {
                        format!("{}: {}", user.name, post.title)
                    });
                });
            });
        })
        .create()
}

/// Rows marked with `*` are soft deleted.
///
/// | User | Posts |
/// | --- | --- |
/// | 1 Taylor | 1 `One` (10 votes), 2 `Two`* (20) |
/// | 2 Abigail* | 3 `Three` (30) |
/// | 3 Jess | 4 `Four` (40), 5 `Locked` (50) |
///
/// Post 1 has the comments `a` and `d`, post 2 has `b`, and post 3 has `c`. Post 1 has the tags
/// `rust` and `php`*, post 2 has `rust`, and post 4 has `go`. Post 1 has the reactions `like` and
/// `love`*, post 2 has `wow`, and `loose` names a post that doesn't exist. The category `root` has the children `a`
/// and `b`*, and `a` has the child `x`*.
async fn seed() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("users", |table| {
            table.id();
            table.string("name");
            table.soft_deletes();
        })
        .await?;
    connection
        .schema()
        .create("posts", |table| {
            table.id();
            table.big_integer("user_id");
            table.string("title");
            table.big_integer("votes");
            table.timestamps();
            table.soft_deletes();
        })
        .await?;
    connection
        .schema()
        .create("comments", |table| {
            table.id();
            table.big_integer("post_id");
            table.string("body");
        })
        .await?;
    connection
        .schema()
        .create("tags", |table| {
            table.id();
            table.string("name");
            table.soft_deletes();
        })
        .await?;
    connection
        .schema()
        .create("post_tag", |table| {
            table.big_integer("post_id");
            table.big_integer("tag_id");
        })
        .await?;
    connection
        .schema()
        .create("reactions", |table| {
            table.id();
            table.string("kind");
            table.morphs("reactable");
            table.soft_deletes();
        })
        .await?;
    connection
        .schema()
        .create("categories", |table| {
            table.id();
            table.big_integer("parent_id").nullable();
            table.string("name");
            table.soft_deletes();
        })
        .await?;

    let gone = Some(laravel::now().timestamp());
    let kept = None::<Timestamp>;
    db::table("users")
        .insert([
            db::values! { name: "Taylor", deleted_at: kept },
            db::values! { name: "Abigail", deleted_at: gone },
            db::values! { name: "Jess", deleted_at: kept },
        ])
        .await?;
    db::table("posts")
        .insert([
            db::values! { user_id: 1, title: "One", votes: 10, deleted_at: kept },
            db::values! { user_id: 1, title: "Two", votes: 20, deleted_at: gone },
            db::values! { user_id: 2, title: "Three", votes: 30, deleted_at: kept },
            db::values! { user_id: 3, title: "Four", votes: 40, deleted_at: kept },
            db::values! { user_id: 3, title: "Locked", votes: 50, deleted_at: kept },
        ])
        .await?;
    db::table("comments")
        .insert([
            db::values! { post_id: 1, body: "a" },
            db::values! { post_id: 2, body: "b" },
            db::values! { post_id: 3, body: "c" },
            db::values! { post_id: 1, body: "d" },
        ])
        .await?;
    db::table("tags")
        .insert([
            db::values! { name: "rust", deleted_at: kept },
            db::values! { name: "php", deleted_at: gone },
            db::values! { name: "go", deleted_at: kept },
        ])
        .await?;
    db::table("post_tag")
        .insert([
            db::values! { post_id: 1, tag_id: 1 },
            db::values! { post_id: 1, tag_id: 2 },
            db::values! { post_id: 2, tag_id: 1 },
            db::values! { post_id: 4, tag_id: 3 },
        ])
        .await?;
    db::table("reactions")
        .insert([
            db::values! { kind: "like", reactable_type: "post", reactable_id: 1, deleted_at: kept },
            db::values! { kind: "love", reactable_type: "post", reactable_id: 1, deleted_at: gone },
            db::values! { kind: "wow", reactable_type: "post", reactable_id: 2, deleted_at: kept },
            db::values! { kind: "loose", reactable_type: "post", reactable_id: 99, deleted_at: kept },
        ])
        .await?;
    db::table("categories")
        .insert([
            db::values! { parent_id: None::<i64>, name: "root", deleted_at: kept },
            db::values! { parent_id: 1, name: "a", deleted_at: kept },
            db::values! { parent_id: 1, name: "b", deleted_at: gone },
            db::values! { parent_id: 2, name: "x", deleted_at: gone },
        ])
        .await?;

    Ok(())
}

fn titles(posts: &[Post]) -> Vec<&str> {
    posts.iter().map(|post| post.title.as_str()).collect()
}

fn names(users: &[User]) -> Vec<&str> {
    users.iter().map(|user| user.name.as_str()).collect()
}

fn bodies(comments: &[Comment]) -> Vec<&str> {
    let mut bodies: Vec<&str> = comments.iter().map(|comment| comment.body.as_str()).collect();
    bodies.sort_unstable();
    bodies
}

fn tag_names(tags: &[Tag]) -> Vec<&str> {
    let mut names: Vec<&str> = tags.iter().map(|tag| tag.name.as_str()).collect();
    names.sort_unstable();
    names
}

fn kinds(reactions: &[Reaction]) -> Vec<&str> {
    reactions.iter().map(|reaction| reaction.kind.as_str()).collect()
}

/// The SQL of `query` without the quotes around its names, which differ between databases.
fn sql<M>(query: &db::Builder<M>) -> laravel::Result<String> {
    Ok(query.to_sql()?.text().replace(['"', '`'], ""))
}

async fn stored_posts() -> laravel::Result<u64> {
    db::table("posts").count().await
}

async fn queries_leave_out_soft_deleted_rows(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        seed().await?;

        assert_eq!(titles(&Post::all().await?).len(), 4);
        let posts = Post::query().order_by(Post::id).get().await?;
        assert_eq!(titles(&posts), ["One", "Three", "Four", "Locked"]);

        assert!(Post::find(1).await?.is_some());
        assert!(Post::find(2).await?.is_none(), "post 2 is soft deleted");
        let missing = Post::find_or_fail(2).await.unwrap_err();
        assert!(missing.downcast_ref::<ModelNotFound>().is_some(), "{missing}");
        let found = Post::find_many([1, 2, 3]).await?;
        assert_eq!(found.iter().map(|post| post.id).collect::<Vec<_>>(), [1, 3]);
        assert!(Post::first_where(Post::title.eq("Two")).await?.is_none());
        assert!(Post::query().filter(Post::title.eq("Two")).first().await?.is_none());
        assert!(
            Post::query().filter(Post::id.le(2)).sole().await.is_ok(),
            "only post 1 is left"
        );

        assert_eq!(Post::query().count().await?, 4);
        assert!(!Post::query().filter(Post::title.eq("Two")).exists().await?);
        assert_eq!(Post::query().sum::<i64>(Post::votes).await?, Some(130));
        assert_eq!(Post::query().min::<i64>(Post::votes).await?, Some(10));
        assert_eq!(
            Post::query().filter(Post::votes.le(20)).max::<i64>(Post::votes).await?,
            Some(10)
        );
        assert_eq!(Post::query().avg(Post::votes).await?, Some(32.5));

        let plucked = Post::query().order_by(Post::id).pluck(Post::title).await?;
        assert_eq!(plucked, ["One", "Three", "Four", "Locked"]);
        assert_eq!(Post::query().filter(Post::id.eq(2)).value(Post::title).await?, None);

        let page = Post::query().order_by(Post::id).paginate(3).await?;
        assert_eq!((page.total(), titles(page.items())), (4, vec!["One", "Three", "Four"]));
        let simple = Post::query().order_by(Post::id).simple_paginate(10).await?;
        assert_eq!(titles(simple.items()), ["One", "Three", "Four", "Locked"]);
        let cursor = Post::query().cursor_paginate(10).await?;
        assert_eq!(titles(cursor.items()), ["One", "Three", "Four", "Locked"]);

        let chunks: Vec<Vec<Post>> = Post::query().chunk_by_id(3).try_collect().await?;
        let chunked: Vec<Vec<i64>> = chunks
            .iter()
            .map(|chunk| chunk.iter().map(|post| post.id).collect())
            .collect();
        assert_eq!(chunked, [vec![1, 3, 4], vec![5]]);
        let pages: Vec<Vec<Post>> = Post::query().order_by(Post::id).chunk(10).try_collect().await?;
        assert_eq!(titles(&pages[0]), ["One", "Three", "Four", "Locked"]);
        let streamed: Vec<Post> = Post::query().order_by(Post::id).cursor().try_collect().await?;
        assert_eq!(titles(&streamed), ["One", "Three", "Four", "Locked"]);
        let lazy: Vec<Post> = Post::query().lazy_by_id_desc(2).try_collect().await?;
        assert_eq!(titles(&lazy), ["Locked", "Four", "Three", "One"]);

        // The scope follows the query into a subquery and into each query of a union...
        let commented = Comment::query()
            .filter(Comment::post_id.is_in(Post::query().select_column(Post::id)))
            .get()
            .await?;
        assert_eq!(bodies(&commented), ["a", "c", "d"]);
        let ends = db::union([
            Post::query().filter(Post::votes.le(20)),
            Post::query().filter(Post::votes.ge(40)),
        ])
        .order_by(Post::id)
        .get()
        .await?;
        assert_eq!(titles(&ends), ["One", "Four", "Locked"]);

        Ok(())
    })
    .await
}

async fn the_scope_names_only_the_models_own_table(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        seed().await?;

        // `users` has a `deleted_at` too, so an unqualified condition would be ambiguous. The
        // join isn't a model's query, so Abigail's post stays...
        let joined = Post::query()
            .join("users", col("users.id").eq(col("posts.user_id")))
            .order_by(Post::id);
        let text = sql(&joined)?;
        assert!(text.contains("posts.deleted_at is null"), "{text}");
        assert_eq!(text.matches("deleted_at").count(), 1, "{text}");
        assert_eq!(titles(&joined.get().await?), ["One", "Three", "Four", "Locked"]);
        assert_eq!(joined.count().await?, 4);
        assert_eq!(joined.clone().unordered().sum::<i64>(Post::votes).await?, Some(130));
        let page = joined.paginate(2).await?;
        assert_eq!((page.total(), titles(page.items())), (4, vec!["One", "Three"]));

        let named = Post::query()
            .join("users", col("users.id").eq(col("posts.user_id")))
            .filter(col("users.name").eq("Taylor") | col("users.name").eq("Jess"))
            .only_trashed();
        let text = sql(&named)?;
        assert!(text.contains(" or ") && text.contains("posts.deleted_at"), "{text}");
        assert_eq!(
            titles(&named.get().await?),
            ["Two"],
            "the scope is `and`ed to the grouped filter"
        );

        // A `db::table` query has no scope...
        let table = db::table("posts");
        assert!(!sql(&table)?.contains("deleted_at"));
        assert_eq!(table.count().await?, 5);
        assert_eq!(db::table("posts").filter(col("title").eq("Two")).count().await?, 1);
        assert_eq!(db::table("posts").filter(col("id").eq(2)).delete().await?, 1);
        assert_eq!(stored_posts().await?, 4, "a `db::table` delete removes the row");

        Ok(())
    })
    .await
}

async fn with_trashed_and_only_trashed_choose_the_rows(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        seed().await?;

        assert_eq!(Post::query().with_trashed().count().await?, 5);
        let trashed = Post::query().only_trashed().get().await?;
        assert_eq!(titles(&trashed), ["Two"]);
        assert!(trashed[0].trashed());
        assert!(!Post::find_or_fail(1).await?.trashed());

        let before = Post::query()
            .with_trashed()
            .filter(Post::votes.le(20))
            .order_by(Post::id);
        let after = Post::query()
            .filter(Post::votes.le(20))
            .order_by(Post::id)
            .with_trashed();
        assert_eq!(titles(&before.get().await?), ["One", "Two"]);
        assert_eq!(titles(&after.get().await?), ["One", "Two"]);

        let reset = Post::query().only_trashed().without_trashed();
        assert_eq!(reset.count().await?, 4);
        let last_wins = Post::query().with_trashed().only_trashed();
        assert_eq!(last_wins.count().await?, 1);

        assert!(Post::query().with_trashed().find(2).await?.is_some());
        assert!(Post::query().only_trashed().find(1).await?.is_none());
        assert!(sql(&Post::query())?.ends_with("where posts.deleted_at is null"));
        assert!(sql(&Post::query().only_trashed())?.contains("posts.deleted_at"));
        assert!(!sql(&Post::query().with_trashed())?.contains("deleted_at"));

        Ok(())
    })
    .await
}

async fn delete_marks_the_row_instead_of_removing_it(app: Application) -> laravel::Result<()> {
    let recorded = app.resolve::<Recorded>().await;
    app.scope(async || {
        seed().await?;

        let post = Post::find_or_fail(1).await?;
        assert!(post.updated_at.is_none());
        post.delete().await?;
        assert_eq!(recorded.take(), ["deleted One trashed=true"]);
        assert_eq!(stored_posts().await?, 5, "the row stays");
        assert!(Post::find(1).await?.is_none());

        let post = Post::query().with_trashed().find_or_fail(1).await?;
        assert!(post.trashed());
        assert_eq!(post.updated_at, post.deleted_at, "`updated_at` gets the same time");

        // Deleting it again isn't an error...
        post.delete().await?;
        assert_eq!(recorded.take(), ["deleted One trashed=true"]);
        assert!(Post::query().with_trashed().find_or_fail(1).await?.trashed());

        // The `deleting` hook still stops the delete...
        let locked = Post::find_or_fail(5).await?;
        assert!(locked.delete().await.is_err());
        assert!(Post::find(5).await?.is_some());
        assert!(recorded.take().is_empty());

        Post::find_or_fail(4).await?.delete_quietly().await?;
        assert!(recorded.take().is_empty());
        assert!(Post::find(4).await?.is_none());
        assert_eq!(stored_posts().await?, 5);

        // `destroy` soft deletes the models it finds...
        assert!(Post::destroy([1, 3, 5]).await.is_err(), "post 5 is locked");
        assert_eq!(
            recorded.take(),
            ["deleted Three trashed=true"],
            "post 1 is already deleted"
        );
        assert_eq!(stored_posts().await?, 5);
        assert_eq!(Post::query().pluck(Post::id).await?, [5]);

        // A model without soft deletes still loses its row...
        Comment::find_or_fail(1).await?.delete().await?;
        assert_eq!(db::table("comments").count().await?, 3);
        assert_eq!(Comment::query().filter(Comment::body.eq("b")).delete().await?, 1);
        assert_eq!(db::table("comments").count().await?, 2);
        assert_eq!(Comment::destroy([3]).await?, 1);
        assert_eq!(db::table("comments").pluck::<String>("body").await?, ["d"]);

        Ok(())
    })
    .await
}

async fn force_delete_removes_the_row_and_restore_brings_it_back(app: Application) -> laravel::Result<()> {
    let recorded = app.resolve::<Recorded>().await;
    app.scope(async || {
        seed().await?;

        let mut post = Post::query().with_trashed().find_or_fail(2).await?;
        assert!(post.trashed());

        // A soft-deleted model still reloads and updates...
        assert!(post.fresh().await?.is_some());
        post.refresh().await?;
        post.update().votes(21).await?;
        assert_eq!(recorded.take(), ["updated Two [\"votes\", \"updated_at\"]"]);
        assert_eq!(
            db::table("posts").filter(col("id").eq(2)).value::<i64>("votes").await?,
            Some(21)
        );
        assert!(Post::find(2).await?.is_none(), "an update doesn't restore it");

        post.restore().await?;
        assert!(!post.trashed());
        assert!(post.deleted_at.is_none() && post.updated_at.is_some());
        assert_eq!(recorded.take(), ["updated Two [\"updated_at\", \"deleted_at\"]"]);
        let stored = Post::find_or_fail(2).await?;
        assert!(!stored.trashed());
        assert_eq!(stored.updated_at, post.updated_at);

        // Restoring a model that isn't deleted writes nothing...
        post.restore().await?;
        assert!(recorded.take().is_empty());

        post.force_delete().await?;
        assert_eq!(recorded.take(), ["deleted Two trashed=false"]);
        assert_eq!(stored_posts().await?, 4);
        assert!(Post::query().with_trashed().find(2).await?.is_none());

        // A soft-deleted model is removed too, and the hook still runs...
        let one = Post::find_or_fail(1).await?;
        one.delete().await?;
        Post::query()
            .with_trashed()
            .find_or_fail(1)
            .await?
            .force_delete()
            .await?;
        assert_eq!(stored_posts().await?, 3);
        assert!(Post::find_or_fail(5).await?.force_delete().await.is_err());
        assert_eq!(stored_posts().await?, 3);

        Ok(())
    })
    .await
}

async fn bulk_writes_follow_the_scope(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        seed().await?;

        // `delete` on a query sets `deleted_at` and `updated_at` on the rows that aren't deleted...
        assert_eq!(Post::query().filter(Post::votes.ge(20)).delete().await?, 3);
        assert_eq!(stored_posts().await?, 5);
        let trashed = Post::query().only_trashed().order_by(Post::id).get().await?;
        assert_eq!(titles(&trashed), ["Two", "Three", "Four", "Locked"]);
        assert!(
            trashed[0].updated_at.is_none(),
            "post 2 was already deleted, so the delete left it"
        );
        assert!(
            trashed[1..]
                .iter()
                .all(|post| post.updated_at.is_some() && post.updated_at == post.deleted_at)
        );

        // An update changes only the rows that aren't deleted...
        assert_eq!(Post::query().update().votes(0).await?, 1);
        assert_eq!(db::table("posts").sum::<i64>("votes").await?, Some(140));
        assert_eq!(
            Post::query()
                .with_trashed()
                .filter(Post::id.eq(2))
                .update()
                .votes(25)
                .await?,
            1
        );
        assert_eq!(Post::query().increment(Post::votes, 1).await?, 1);
        assert_eq!(Post::query().update_values(db::values! { title: "First" }).await?, 1);
        assert_eq!(
            db::table("posts").order_by("id").pluck::<i64>("votes").await?,
            [1, 25, 30, 40, 50]
        );

        // `restore` clears `deleted_at` on the deleted rows that the query matches...
        assert_eq!(Post::query().filter(Post::votes.ge(40)).restore().await?, 2);
        assert_eq!(Post::query().order_by(Post::id).pluck(Post::id).await?, [1, 4, 5]);
        assert_eq!(Post::query().only_trashed().filter(Post::id.eq(3)).restore().await?, 1);
        assert_eq!(Post::query().with_trashed().filter(Post::id.le(2)).restore().await?, 1);
        assert_eq!(Post::query().count().await?, 5);
        assert_eq!(Post::query().restore().await?, 0, "nothing is left to restore");
        assert!(Post::find_or_fail(3).await?.updated_at.is_some());

        // An ordered, limited delete goes through a subquery of keys, which keeps the scope...
        assert_eq!(Post::query().oldest(Post::id).limit(2).delete().await?, 2);
        assert_eq!(Post::query().oldest(Post::id).limit(2).delete().await?, 2);
        assert_eq!(Post::query().order_by(Post::id).pluck(Post::id).await?, [5]);
        assert_eq!(stored_posts().await?, 5);

        // `force_delete` removes the rows that the query matches...
        assert_eq!(Post::query().filter(Post::id.is_in([1, 5])).force_delete().await?, 1);
        assert_eq!(stored_posts().await?, 4);
        assert_eq!(
            Post::query()
                .only_trashed()
                .filter(Post::id.le(2))
                .force_delete()
                .await?,
            2
        );
        assert_eq!(Post::query().with_trashed().force_delete().await?, 2);
        assert_eq!(stored_posts().await?, 0);

        // A relation's query deletes the same way...
        let jess = User::find_or_fail(3).await?;
        db::table("posts")
            .insert(db::values! { user_id: 3, title: "Six", votes: 60 })
            .await?;
        assert_eq!(jess.posts().delete().await?, 1);
        assert_eq!(stored_posts().await?, 1);
        assert_eq!(jess.posts().with_trashed().count().await?, 1);

        Ok(())
    })
    .await
}

async fn has_many_and_belongs_to_leave_out_soft_deleted_models(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        seed().await?;

        let mut taylor = User::find_or_fail(1).await?;
        assert_eq!(titles(&taylor.posts().get().await?), ["One"]);
        assert_eq!(taylor.posts().count().await?, 1);
        assert_eq!(taylor.posts().with_trashed().count().await?, 2);
        assert_eq!(titles(&taylor.posts().only_trashed().get().await?), ["Two"]);

        taylor.load((User::posts, User::latest_post)).await?;
        assert_eq!(titles(&taylor.posts), ["One"]);
        assert_eq!(
            taylor.latest_post.as_ref().map(|post| post.id),
            Some(1),
            "post 2 is deleted"
        );

        let users = User::query()
            .with(User::posts)
            .with_count(User::posts)
            .order_by(User::id)
            .get()
            .await?;
        assert_eq!(names(&users), ["Taylor", "Jess"]);
        assert_eq!(titles(&users[0].posts), ["One"]);
        assert_eq!(users[0].posts.count(), 1);
        assert_eq!(users[1].posts.count(), 2);

        // A relation's query may include the deleted models...
        let users = User::query()
            .with_trashed()
            .with(User::posts.query(|posts| posts.with_trashed().order_by(Post::id)))
            .order_by(User::id)
            .get()
            .await?;
        assert_eq!(names(&users), ["Taylor", "Abigail", "Jess"]);
        assert_eq!(titles(&users[0].posts), ["One", "Two"]);
        assert_eq!(titles(&users[1].posts), ["Three"]);
        let mut users = User::query().with_trashed().order_by(User::id).get().await?;
        users
            .load_count(User::posts.query(|posts| posts.with_trashed()))
            .await?;
        let counts: Vec<u64> = users.iter().map(|user| user.posts.count()).collect();
        assert_eq!(counts, [2, 1, 2], "a deleted parent still counts its rows");
        users.load_count(User::posts).await?;
        let counts: Vec<u64> = users.iter().map(|user| user.posts.count()).collect();
        assert_eq!(counts, [1, 1, 2]);

        // `has` and a count compare only the models that aren't deleted...
        let busy = User::query()
            .filter(User::posts.count().ge(2))
            .pluck(User::name)
            .await?;
        assert_eq!(busy, ["Jess"]);
        let authors = User::query()
            .with_trashed()
            .has(User::posts)
            .order_by(User::id)
            .pluck(User::name)
            .await?;
        assert_eq!(authors, ["Taylor", "Abigail", "Jess"]);
        let two = User::query()
            .has_where(User::posts, Post::title.eq("Two"))
            .pluck(User::name)
            .await?;
        assert!(two.is_empty());
        let without = User::query()
            .doesnt_have_where(User::posts, Post::votes.ge(20))
            .pluck(User::name)
            .await?;
        assert_eq!(without, ["Taylor"]);

        // `belongs_to` finds no deleted parent...
        let comments = Comment::query().with(Comment::post).order_by(Comment::id).get().await?;
        let posts: Vec<Option<i64>> = comments
            .iter()
            .map(|comment| comment.post.as_ref().map(|post| post.id))
            .collect();
        assert_eq!(posts, [Some(1), None, Some(3), Some(1)]);
        let comment = Comment::find_or_fail(2).await?;
        assert!(comment.post().first().await?.is_none());
        assert!(comment.post().with_trashed().first().await?.is_some());
        let on_posts = Comment::query().has(Comment::post).get().await?;
        assert_eq!(bodies(&on_posts), ["a", "c", "d"]);
        let orphans = Comment::query().doesnt_have(Comment::post).get().await?;
        assert_eq!(bodies(&orphans), ["b"]);

        let mut three = Post::find_or_fail(3).await?;
        three.load(Post::user).await?;
        assert!(three.user.is_none(), "Abigail is deleted");
        three.load(Post::user.query(|users| users.with_trashed())).await?;
        assert_eq!(three.user.as_ref().map(|user| user.name.as_str()), Some("Abigail"));

        // A relation of a model's own table keeps the scope under its alias...
        let parents = Category::query().has(Category::children).pluck(Category::name).await?;
        assert_eq!(parents, ["root"], "`a` has only a deleted child");
        let categories = Category::query()
            .with_count(Category::children)
            .filter(Category::children.count().ge(1))
            .get()
            .await?;
        assert_eq!(categories.len(), 1);
        assert_eq!(categories[0].children.count(), 1);
        let every = Category::query()
            .with_trashed()
            .with(Category::children.query(|children| children.with_trashed()))
            .order_by(Category::id)
            .get()
            .await?;
        let children: Vec<usize> = every.iter().map(|category| category.children.len()).collect();
        assert_eq!(children, [2, 1, 0, 0]);

        Ok(())
    })
    .await
}

async fn many_to_many_morph_and_through_relations_leave_out_soft_deleted_models(
    app: Application,
) -> laravel::Result<()> {
    app.scope(async || {
        seed().await?;

        // `belongs_to_many` leaves out the deleted related models, and keeps their join rows...
        let mut one = Post::find_or_fail(1).await?;
        assert_eq!(tag_names(&one.tags().query().get().await?), ["rust"]);
        assert_eq!(
            tag_names(&one.tags().query().with_trashed().get().await?),
            ["php", "rust"]
        );
        one.load(Post::tags).await?;
        assert_eq!(tag_names(&one.tags), ["rust"]);
        one.load(Post::tags.query(|tags| tags.with_trashed())).await?;
        assert_eq!(tag_names(&one.tags), ["php", "rust"]);
        let rust = Tag::find_or_fail(1).await?;
        assert_eq!(titles(&rust.posts().query().get().await?), ["One"], "post 2 is deleted");
        let tagged = Post::query()
            .filter(Post::tags.count().ge(1))
            .order_by(Post::id)
            .pluck(Post::title)
            .await?;
        assert_eq!(tagged, ["One", "Four"]);
        let php = Post::query().has_where(Post::tags, Tag::name.eq("php")).count().await?;
        assert_eq!(php, 0);

        rust.delete().await?;
        assert_eq!(db::table("post_tag").count().await?, 4, "the join rows stay");
        assert!(one.tags().query().get().await?.is_empty());
        let posts = Post::query().with_count(Post::tags).order_by(Post::id).get().await?;
        let counts: Vec<u64> = posts.iter().map(|post| post.tags.count()).collect();
        assert_eq!(counts, [0, 0, 1, 0]);

        // `morph_many` leaves out the deleted reactions...
        assert_eq!(kinds(&one.reactions().get().await?), ["like"]);
        assert_eq!(one.reactions().with_trashed().count().await?, 2);
        let posts = Post::query()
            .with(Post::reactions)
            .with_count(Post::reactions)
            .order_by(Post::id)
            .get()
            .await?;
        assert_eq!(kinds(&posts[0].reactions), ["like"]);
        assert_eq!(posts[0].reactions.count(), 1);
        let reacted = Post::query().has(Post::reactions).pluck(Post::title).await?;
        assert_eq!(reacted, ["One"]);

        // `morph_to` finds no deleted model...
        let reactions = Reaction::query()
            .with(Reaction::reactable)
            .order_by(Reaction::id)
            .get()
            .await?;
        let targets: Vec<(&str, Option<i64>)> = reactions
            .iter()
            .map(|reaction| {
                let post = reaction.reactable.as_ref().map(|Reactable::Post(post)| post.id);
                (reaction.kind.as_str(), post)
            })
            .collect();
        assert_eq!(targets, [("like", Some(1)), ("wow", None), ("loose", None)]);
        let reactions = Reaction::query()
            .with(Reaction::reactable.query::<Post>(|posts| posts.with_trashed()))
            .order_by(Reaction::id)
            .get()
            .await?;
        let wow = reactions[1].reactable.as_ref().map(|Reactable::Post(post)| post.id);
        assert_eq!(wow, Some(2), "the variant's query may include the deleted posts");
        let on_posts = Reaction::query().has(Reaction::reactable).get().await?;
        assert_eq!(kinds(&on_posts), ["like"]);
        let lost = Reaction::query()
            .doesnt_have(Reaction::reactable.of::<Post>())
            .order_by(Reaction::id)
            .get()
            .await?;
        assert_eq!(kinds(&lost), ["wow", "loose"]);

        // A through relation skips the deleted intermediate models...
        let mut taylor = User::find_or_fail(1).await?;
        assert_eq!(
            bodies(&taylor.comments().get().await?),
            ["a", "d"],
            "`b` is on the deleted post 2"
        );
        taylor.load(User::comments).await?;
        assert_eq!(bodies(&taylor.comments), ["a", "d"]);
        let users = User::query()
            .with_trashed()
            .with_count(User::comments)
            .order_by(User::id)
            .get()
            .await?;
        let counts: Vec<u64> = users.iter().map(|user| user.comments.count()).collect();
        assert_eq!(counts, [2, 1, 0]);
        let commented = User::query().has(User::comments).pluck(User::name).await?;
        assert_eq!(commented, ["Taylor"]);

        Ok(())
    })
    .await
}

async fn route_model_binding_finds_no_soft_deleted_model(app: Application) -> laravel::Result<()> {
    app.scope(async || seed().await).await?;

    app.get("/posts/1").await.assert_ok().assert_see("One");
    app.get("/posts/2").await.assert_not_found();
    app.get("/users/1/posts/1").await.assert_ok().assert_see("Taylor: One");
    app.get("/users/1/posts/2").await.assert_not_found();
    app.get("/users/2/posts/3").await.assert_not_found();
    app.get("/users/3/posts/4").await.assert_ok().assert_see("Jess: Four");

    Ok(())
}

/// Code that only knows `M: SoftDeletes` reaches the scope's methods.
fn only_trashed<M: SoftDeletes>(query: db::Builder<M>) -> db::Builder<M> {
    query.only_trashed()
}

async fn the_soft_deletes_trait_names_the_column(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        seed().await?;

        assert_eq!(<Post as SoftDeletes>::DELETED_AT.name, "deleted_at");
        assert!(<Post as laravel::model::Model>::SOFT_DELETES.is_some());
        assert!(<Comment as laravel::model::Model>::SOFT_DELETES.is_none());
        let tags = only_trashed(Tag::query()).get().await?;
        assert_eq!(tag_names(&tags), ["php"]);

        // A copy of a deleted model isn't deleted...
        let two = Post::query().with_trashed().find_or_fail(2).await?;
        let copy = laravel::model::create!(Post {
            title: "Copy",
            ..two.replicate()
        })
        .await?;
        assert!(!copy.trashed());
        assert_eq!((copy.user_id, copy.votes), (1, 20));

        Ok(())
    })
    .await
}

/// The field is always `deleted_at`, as the timestamps' fields are `created_at` and `updated_at`,
/// and `#[column]` names another column for it.
async fn the_deleted_at_field_may_name_another_column(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        let connection = db::default_connection()?;
        connection.schema().drop_if_exists("notes").await?;
        connection
            .schema()
            .create("notes", |table| {
                table.id();
                table.string("body");
                table.timestamp("removed_at").nullable();
            })
            .await?;
        assert_eq!(<Note as SoftDeletes>::DELETED_AT.name, "removed_at");
        assert_eq!(
            sql(&Note::query())?,
            "select * from notes where notes.removed_at is null"
        );

        let kept = laravel::model::create!(Note { body: "kept" }).await?;
        let note = laravel::model::create!(Note { body: "removed" }).await?;
        note.delete().await?;

        let bodies = |notes: Vec<Note>| notes.into_iter().map(|note| note.body).collect::<Vec<_>>();
        assert_eq!(bodies(Note::all().await?), ["kept"]);
        assert_eq!(bodies(Note::query().only_trashed().get().await?), ["removed"]);
        assert_eq!(
            db::table("notes")
                .filter(col("removed_at").is_not_null())
                .count()
                .await?,
            1
        );

        let mut removed = Note::query().only_trashed().first_or_fail().await?;
        assert!(removed.trashed());
        removed.restore().await?;
        assert_eq!(Note::query().count().await?, 2);
        assert_eq!(Note::query().filter(Note::id.eq(kept.id)).delete().await?, 1);
        assert_eq!(Note::query().only_trashed().force_delete().await?, 1);
        assert_eq!(db::table("notes").count().await?, 1);

        Ok(())
    })
    .await
}

on_each_database! {
    queries_leave_out_soft_deleted_rows => "laravel_soft_queries",
    the_scope_names_only_the_models_own_table => "laravel_soft_scope",
    with_trashed_and_only_trashed_choose_the_rows => "laravel_soft_trashed",
    delete_marks_the_row_instead_of_removing_it => "laravel_soft_delete",
    force_delete_removes_the_row_and_restore_brings_it_back => "laravel_soft_restore",
    bulk_writes_follow_the_scope => "laravel_soft_bulk",
    has_many_and_belongs_to_leave_out_soft_deleted_models => "laravel_soft_has",
    many_to_many_morph_and_through_relations_leave_out_soft_deleted_models => "laravel_soft_many",
    route_model_binding_finds_no_soft_deleted_model => "laravel_soft_routes",
    the_soft_deletes_trait_names_the_column => "laravel_soft_trait",
    the_deleted_at_field_may_name_another_column => "laravel_soft_column",
}
