//! Soft deletes, which mark a model's row as deleted in its `deleted_at` column instead of
//! removing it.
//!
//! A query of a soft-deleting model carries a scope that leaves the marked rows out. The scope is
//! part of the query's select, so the queries that relations, aggregates, and subqueries build from
//! it keep it.

use std::fmt;
use std::panic::Location;

use super::lifecycle::{Deleted, fire};
use super::query::{key_is, query_of};
use super::update::{dispatch_updated, single_table, write_changes};
use super::write::key_of;
use super::{Model, Stamp};
use crate::Result;
use crate::db::{Builder, Trashed, Values};
use crate::time::Timestamp;

/// A model declared with `#[model(soft_deletes)]`.
///
/// Deleting the model sets its `deleted_at` column instead of removing its row, and the model's
/// queries leave out the rows that have the column set. `#[model]` implements this trait.
///
/// ```no_run
/// use laravel::model::model;
/// use laravel::time::Timestamp;
///
/// #[model(soft_deletes)]
/// pub struct Post {
///     pub id: i64,
///     pub title: String,
///     pub deleted_at: Option<Timestamp>,
/// }
///
/// # async fn example(post: Post) -> laravel::Result<()> {
/// post.delete().await?;
///
/// let posts = Post::all().await?;
/// let every_post = Post::query().with_trashed().get().await?;
/// let restored = Post::query().only_trashed().restore().await?;
/// # Ok(()) }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't soft delete",
    label = "expected a model declared with `#[model(soft_deletes)]`",
    note = "add `soft_deletes` to `#[model(..)]` and a `deleted_at: Option<Timestamp>` field"
)]
pub trait SoftDeletes: Model {
    /// The model's `deleted_at` column.
    const DELETED_AT: DeletedAt<Self>;
}

/// The `deleted_at` column of a [`SoftDeletes`] model, with functions that read and set the
/// column's value on a model.
pub struct DeletedAt<M> {
    /// The column's name.
    pub name: &'static str,
    /// Reads when the model was soft deleted, or `None` when it wasn't.
    pub get: fn(&M) -> Option<Timestamp>,
    /// Sets when the model was soft deleted.
    pub set: fn(&mut M, Option<Timestamp>),
}

impl<M> Clone for DeletedAt<M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M> Copy for DeletedAt<M> {}

impl<M> fmt::Debug for DeletedAt<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("DeletedAt").field(&self.name).finish()
    }
}

/// Returns the current time as `query`'s connection stores it.
fn now_on<M>(query: &Builder<M>) -> Result<Timestamp> {
    let precision = query.on.connection()?.configuration().time_precision;
    Ok(crate::db::truncate_timestamp(crate::now().timestamp(), precision))
}

/// Returns the values that set `deleted_at` to `at`, and `updated_at` to `now` when the model has
/// the column.
fn stamps<M: Model>(deleted_at: DeletedAt<M>, at: Option<Timestamp>, now: Timestamp) -> Values {
    let values = Values::new().set(deleted_at.name, at);
    match M::META.updated_at {
        Some(Stamp { name, .. }) => values.set(name, now),
        None => values,
    }
}

/// Sets `deleted_at`, and `updated_at` when the model has it, to the current time on the rows
/// that `query` matches, and returns how many rows it changed.
pub(super) fn trash_rows<M: Model>(
    query: &Builder<M>,
    deleted_at: DeletedAt<M>,
) -> impl Future<Output = Result<u64>> + Send + use<M> {
    let update = now_on(query).map(|now| query.update_rows(stamps(deleted_at, Some(now), now)));
    async move { update?.await }
}

/// Soft deletes `model`'s row and returns how many rows it changed. The model then holds the time
/// it was deleted at.
pub(super) async fn trash<M: Model>(
    model: &mut M,
    deleted_at: DeletedAt<M>,
    location: &'static Location<'static>,
) -> Result<u64> {
    let query = query_of(model).called_at(location).filter(key_is::<M>(key_of(model)));
    let now = now_on(&query)?;
    let trashed = query.update_rows(stamps(deleted_at, Some(now), now)).await?;
    (deleted_at.set)(model, Some(now));
    if let Some(stamp) = M::META.updated_at {
        (stamp.set)(model, now);
    }

    Ok(trashed)
}

#[doc(hidden)]
#[must_use]
pub fn __trashed<M: SoftDeletes>(model: &M) -> bool {
    (M::DELETED_AT.get)(model).is_some()
}

#[doc(hidden)]
#[track_caller]
pub fn __force_delete<M: SoftDeletes>(model: M) -> impl Future<Output = Result<()>> + Send {
    let location = Location::caller();
    async move {
        model.deleting().await?;
        query_of(&model)
            .called_at(location)
            .filter(key_is::<M>(key_of(&model)))
            .delete_rows()
            .await?;
        super::Hooks::deleted(&model).await?;
        fire(Deleted { model }).await
    }
}

#[doc(hidden)]
#[track_caller]
pub fn __restore<M: SoftDeletes>(model: &mut M) -> impl Future<Output = Result<()>> + Send + '_ {
    let location = Location::caller();
    async move {
        let key = key_of(model);
        let mut restored = model.clone();
        (M::DELETED_AT.set)(&mut restored, None);
        let before = model.__without_relations();
        let event = write_changes(&mut restored, key, before, Vec::new(), false, location).await?;
        *model = restored;
        dispatch_updated(event).await?;
        super::Hooks::saved(&*model).await
    }
}

/// Methods of the queries of a model declared with `#[model(soft_deletes)]`.
impl<M: SoftDeletes> Builder<M> {
    /// Also matches the soft-deleted rows.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::time::Timestamp;
    /// # #[model(soft_deletes)] pub struct Post { pub id: i64, pub deleted_at: Option<Timestamp> }
    /// # async fn example() -> laravel::Result<()> {
    /// let post = Post::query().with_trashed().find(1).await?;
    /// # Ok(()) }
    /// ```
    pub fn with_trashed(self) -> Self {
        self.trashed(Trashed::With)
    }

    /// Matches only the soft-deleted rows.
    pub fn only_trashed(self) -> Self {
        self.trashed(Trashed::Only)
    }

    /// Leaves out the soft-deleted rows, as a model query does by default.
    pub fn without_trashed(self) -> Self {
        self.trashed(Trashed::Without)
    }

    /// Clears `deleted_at` on every soft-deleted row that the query matches, without loading the
    /// rows, and returns the number of rows it restored.
    ///
    /// The query also matches soft-deleted rows for the restore, so it doesn't need
    /// [`with_trashed`](Self::with_trashed). The restore sets `updated_at`, runs no hooks, and
    /// dispatches no events. It handles joins, orderings, and limits like
    /// [`update`](Self::update).
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::time::Timestamp;
    /// # #[model(soft_deletes)] pub struct Post { pub id: i64, pub user_id: i64, pub deleted_at: Option<Timestamp> }
    /// # async fn example() -> laravel::Result<()> {
    /// let restored: u64 = Post::query().filter(Post::user_id.eq(1)).restore().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`update`](Self::update).
    #[track_caller]
    pub fn restore(&self) -> impl Future<Output = Result<u64>> + Send + use<M> {
        let query = single_table(self.clone().called_at(self.call_site()).trashed(Trashed::Only));
        let update = now_on(&query).map(|now| query.update_rows(stamps(M::DELETED_AT, None, now)));
        async move { update?.await }
    }

    /// Deletes every row that the query matches from the table, without loading the rows, and
    /// returns the number of deleted rows.
    ///
    /// The query matches the same rows as its reads: without
    /// [`with_trashed`](Self::with_trashed) or [`only_trashed`](Self::only_trashed), it deletes
    /// only rows that aren't soft deleted. The delete runs no hooks and dispatches no events. It
    /// handles joins, orderings, and limits like [`delete`](Self::delete).
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::time::Timestamp;
    /// # #[model(soft_deletes)] pub struct Post { pub id: i64, pub deleted_at: Option<Timestamp> }
    /// # async fn example() -> laravel::Result<()> {
    /// let purged: u64 = Post::query().only_trashed().force_delete().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`delete`](Self::delete).
    #[track_caller]
    pub fn force_delete(&self) -> impl Future<Output = Result<u64>> + Send + use<M> {
        single_table(self.clone().called_at(self.call_site())).delete_rows()
    }
}
