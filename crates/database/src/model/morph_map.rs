//! The morph map, which names the models that an [`AnyMorph`] relation may hold, and `AnyMorph`.
//!
//! A `#[morph]` enum closes the models that a `#[morph_to]` relation may hold when the application
//! compiles. A relation whose models come from packages that the application loads, such as
//! attachments that belong to the models of any installed package, uses [`AnyMorph`] instead, and
//! each package registers its models with [`register_morph`] as it boots, as PHP Laravel packages
//! do with `Relation::morphMap`.

use std::any::{Any, TypeId, type_name};
use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError, RwLock};

use serde::{Serialize, Serializer};

use super::morph::{__MorphVariant, __Variant, __find};
use super::{IntoMorph, IntoMorphParent, Model, ModelKey, Morph, MorphParent, MorphType, Variant};
use crate::Result;

/// How many names that the morph map doesn't hold the process keeps, for the life of the process,
/// so that the type columns that read them share one copy. A type column that reads another such
/// name owns its copy instead, which goes away with the value.
const MAX_UNKNOWN_NAMES: usize = 1024;

/// One model that [`register_morph`] registered.
struct Entry {
    /// The model's morph name.
    name: &'static str,
    /// The model's type.
    model: TypeId,
    /// The model's type name, which [`register_morph`] reports when another model replaces it.
    model_name: &'static str,
    /// The type of the model's key, which picks the `AnyMorph<Key>` that may hold the model.
    key: TypeId,
    /// The model's `&'static dyn __MorphVariant<AnyMorph<Key>>`.
    variant: Box<dyn Any + Send + Sync>,
    /// Whether the morph map holds the model now. [`forget_morph`] clears it and keeps the entry,
    /// so registering the model again reuses its variant.
    active: bool,
}

static MORPH_MAP: LazyLock<RwLock<Vec<Entry>>> = LazyLock::new(RwLock::default);

static UNKNOWN_NAMES: LazyLock<Mutex<HashSet<&'static str>>> = LazyLock::new(Mutex::default);

static ENFORCED: AtomicBool = AtomicBool::new(false);

/// Adds the model `N` to the morph map, so that `AnyMorph` relations load the rows whose type
/// column holds `N`'s morph name, as PHP Laravel's `Relation::morphMap` does.
///
/// The morph name is the model's own, its struct's name in snake case or the name that
/// `#[model(morph = "..")]` sets. Register each model once as the application or a package boots;
/// registering a model again changes nothing.
///
/// ```no_run
/// use laravel::model::{self, model};
///
/// #[model(morph = "board_post")]
/// pub struct Post {
///     pub id: i64,
/// }
///
/// if let Some(previous) = model::register_morph::<Post>() {
///     eprintln!("`{previous}` also had the morph name `board_post`");
/// }
/// ```
///
/// When the map already holds another model with the same morph name, `N` replaces it, as a later
/// `Relation::morphMap` call replaces an alias in PHP Laravel, and the function returns the other
/// model's type name so that the caller can report the clash. Otherwise it returns `None`.
///
/// The morph map belongs to the process, as PHP Laravel's does, so every application in the
/// process shares it.
pub fn register_morph<N>() -> Option<&'static str>
where
    N: Model + Serialize + fmt::Debug,
{
    let mut entries = MORPH_MAP.write().unwrap_or_else(PoisonError::into_inner);
    let mut replaced = None;
    for entry in entries
        .iter_mut()
        .filter(|entry| entry.active && entry.name == N::META.morph && entry.model != TypeId::of::<N>())
    {
        entry.active = false;
        replaced = Some(entry.model_name);
    }
    if let Some(entry) = entries.iter_mut().find(|entry| entry.model == TypeId::of::<N>()) {
        entry.active = true;
        return replaced;
    }

    let variant: &'static dyn __MorphVariant<AnyMorph<N::Key>> = Box::leak(Box::new(
        __Variant::<AnyMorph<N::Key>, N>::new(<AnyMorph<N::Key> as From<N>>::from, AnyMorph::<N::Key>::model_mut::<N>),
    ));
    entries.push(Entry {
        name: N::META.morph,
        model: TypeId::of::<N>(),
        model_name: type_name::<N>(),
        key: TypeId::of::<N::Key>(),
        variant: Box::new(variant),
        active: true,
    });
    replaced
}

/// Removes the model `N` from the morph map, such as when the package that registered it is
/// disabled, and returns whether the map held it.
///
/// `AnyMorph` relations then read the rows that refer to an `N` as unresolved values, the same way
/// they read any name that the morph map doesn't hold.
pub fn forget_morph<N: Model>() -> bool {
    let mut entries = MORPH_MAP.write().unwrap_or_else(PoisonError::into_inner);
    match entries
        .iter_mut()
        .find(|entry| entry.active && entry.model == TypeId::of::<N>())
    {
        Some(entry) => {
            entry.active = false;
            true
        }
        None => false,
    }
}

/// Returns the morph names that the morph map holds, in the order they were registered.
#[must_use]
pub fn morph_names() -> Vec<&'static str> {
    let entries = MORPH_MAP.read().unwrap_or_else(PoisonError::into_inner);
    entries
        .iter()
        .filter(|entry| entry.active)
        .map(|entry| entry.name)
        .collect()
}

/// Makes queries fail when they read a type column of an `AnyMorph` relation whose name the morph
/// map doesn't hold, as they do for a `#[morph]` enum, or, with `false`, read such a row as an
/// unresolved value again, which is the default.
///
/// PHP Laravel's `Relation::enforceMorphMap` makes saving a model that the map doesn't hold
/// fail. Here a relation's setter takes only models, whose morph names are their own, so the
/// switch guards the rows that something else wrote instead.
pub fn enforce_morph_map(enforce: bool) {
    ENFORCED.store(enforce, Ordering::Relaxed);
}

/// Returns whether [`enforce_morph_map`] is on.
#[must_use]
pub fn morph_map_enforced() -> bool {
    ENFORCED.load(Ordering::Relaxed)
}

/// The variants of `AnyMorph<K>`: the models with key type `K` that the morph map holds now.
fn variants<K: ModelKey>() -> Vec<&'static dyn __MorphVariant<AnyMorph<K>>> {
    let entries = MORPH_MAP.read().unwrap_or_else(PoisonError::into_inner);
    entries
        .iter()
        .filter(|entry| entry.active && entry.key == TypeId::of::<K>())
        .filter_map(|entry| {
            entry
                .variant
                .downcast_ref::<&'static dyn __MorphVariant<AnyMorph<K>>>()
                .copied()
        })
        .collect()
}

/// Returns `name` as a `&'static str`, keeping it for the life of the process, or `None` when the
/// process already keeps [`MAX_UNKNOWN_NAMES`] other names.
fn unknown_name(name: &str) -> Option<&'static str> {
    let mut names = UNKNOWN_NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(name) = names.get(name) {
        return Some(name);
    }
    if names.len() >= MAX_UNKNOWN_NAMES {
        return None;
    }
    let name: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.insert(name);
    Some(name)
}

/// A model that a `#[morph_to]` relation refers to, out of the models that the morph map holds,
/// with `K` the type of their keys.
///
/// Declare the relation as `MorphTo<AnyMorph<i64>>`, or `MorphTo<Option<AnyMorph<i64>>>` when its
/// columns are nullable, with the type column as `MorphType<AnyMorph<i64>>`:
///
/// ```no_run
/// use laravel::model::{self, AnyMorph, MorphTo, MorphType, model};
///
/// #[model]
/// pub struct Attachment {
///     pub id: i64,
///     pub attachable_type: Option<MorphType<AnyMorph<i64>>>,
///     pub attachable_id: Option<i64>,
///     #[morph_to]
///     pub attachable: MorphTo<Option<AnyMorph<i64>>>,
/// }
///
/// #[model]
/// pub struct Post {
///     pub id: i64,
///     pub title: String,
/// }
///
/// # async fn example() -> laravel::Result<()> {
/// model::register_morph::<Post>();
///
/// for attachment in Attachment::query().with(Attachment::attachable).get().await? {
///     if let Some(post) = attachment.attachable.as_ref().and_then(|target| target.model::<Post>()) {
///         println!("{}", post.title);
///     }
/// }
/// # Ok(()) }
/// ```
///
/// Loading the relation runs one query for each model that the parents refer to, as for a
/// `#[morph]` enum. A row whose type column holds a name that the morph map doesn't hold, such as
/// the model of a package that is no longer installed, doesn't fail the query: the relation holds
/// an unresolved value, with the name and the key and without a model. A row of a model that the
/// map holds but that no longer exists leaves the relation empty, as for an enum.
/// [`enforce_morph_map`] makes unknown names fail instead.
///
/// The process keeps the first 1,024 names outside the map that the type columns read, for its
/// life, so that the values that read them share one copy. A value that reads another such name
/// owns its copy, so reading the names of many removed packages never fails and never keeps them.
///
/// The value serializes as its model, or as `null` when it's unresolved.
pub struct AnyMorph<K> {
    morph: MorphType<AnyMorph<K>>,
    key: K,
    model: Option<Box<dyn Morphed>>,
}

/// A model in an [`AnyMorph`], with the operations the value needs without its type.
trait Morphed: Any + Send + Sync {
    fn clone_box(&self) -> Box<dyn Morphed>;
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn debug(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result;
    fn to_json(&self) -> serde_json::Result<serde_json::Value>;
}

impl<N: Model + Serialize + fmt::Debug> Morphed for N {
    fn clone_box(&self) -> Box<dyn Morphed> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn debug(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, formatter)
    }

    fn to_json(&self) -> serde_json::Result<serde_json::Value> {
        serde_json::to_value(self)
    }
}

impl<K> AnyMorph<K> {
    /// Returns the morph name that the type column holds, such as `post`.
    #[must_use]
    pub fn name(&self) -> &str {
        self.morph.name()
    }

    /// Returns the key that the key column holds.
    #[must_use]
    pub const fn key(&self) -> &K {
        &self.key
    }

    /// Returns whether the value holds a model, which is `false` when the morph map doesn't hold
    /// the model that the type column names.
    #[must_use]
    pub const fn is_resolved(&self) -> bool {
        self.model.is_some()
    }

    /// Returns whether the value holds an `N`.
    #[must_use]
    pub fn is<N: Model>(&self) -> bool {
        self.model::<N>().is_some()
    }

    /// Returns the model when it's an `N`.
    #[must_use]
    pub fn model<N: Model>(&self) -> Option<&N> {
        self.model.as_deref()?.as_any().downcast_ref()
    }

    /// Returns the model mutably when it's an `N`, such as to load its own relations.
    pub fn model_mut<N: Model>(&mut self) -> Option<&mut N> {
        self.model.as_deref_mut()?.as_any_mut().downcast_mut()
    }

    /// Returns the model when it's an `N`, or gives the value back.
    ///
    /// # Errors
    ///
    /// Returns `self` when the value holds another model or none.
    ///
    /// # Panics
    ///
    /// Never in practice: the model is taken out only after [`AnyMorph::is`] found an `N`.
    pub fn into_model<N: Model>(self) -> std::result::Result<N, Self> {
        if !self.is::<N>() {
            return Err(self);
        }
        let model = self.model.expect("`is` found the model");
        let model: Box<dyn Any> = model;
        Ok(*model.downcast::<N>().expect("`is` found an `N`"))
    }
}

impl<K: ModelKey> AnyMorph<K> {
    /// Finds the model that the morph name `name` and `key` name, such as a form's type and key
    /// fields, or `None` when the morph map holds no model named `name` or no row has the key.
    ///
    /// # Errors
    ///
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn find(name: &str, key: K) -> impl Future<Output = Result<Option<Self>>> + Send + use<K> {
        let found = MorphType::<Self>::parse(name).map(|morph| __find(morph, key));
        async move {
            match found {
                Some(found) => found.await,
                None => Ok(None),
            }
        }
    }
}

impl<K: ModelKey> MorphType<AnyMorph<K>> {
    /// Returns the morph type for `name` as a type column reads it: a name that the morph map
    /// holds, or, unless [`enforce_morph_map`] is on, any other name, such as to store the type of
    /// a model that a package outside the map names. [`parse`](Self::parse) returns only the names
    /// that the map holds.
    ///
    /// Returns `None` only when the map doesn't hold `name` and [`enforce_morph_map`] is on. The
    /// process keeps the first 1,024 names outside the map, and the value owns any other.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        AnyMorph::<K>::__read_name(name)
    }
}

impl<K: ModelKey> Morph for AnyMorph<K> {
    type Key = K;

    const __VARIANTS: &'static [&'static dyn __MorphVariant<Self>] = &[];

    fn __variants() -> Cow<'static, [&'static dyn __MorphVariant<Self>]> {
        Cow::Owned(variants::<K>())
    }

    fn __read_name(name: &str) -> Option<MorphType<Self>> {
        if let Some(variant) = variants::<K>().into_iter().find(|variant| variant.morph_name() == name) {
            return Some(MorphType::named(variant.morph_name()));
        }
        if morph_map_enforced() {
            return None;
        }
        Some(unknown_name(name).map_or_else(|| MorphType::owned(name), MorphType::<Self>::named))
    }

    fn __unresolved(morph: MorphType<Self>, key: K) -> Option<Self> {
        Some(Self {
            morph,
            key,
            model: None,
        })
    }

    fn morph(&self) -> MorphType<Self> {
        self.morph.clone()
    }

    fn key(&self) -> &K {
        &self.key
    }
}

impl<K: ModelKey, N: Model<Key = K> + Serialize + fmt::Debug> Variant<N> for AnyMorph<K> {}

impl<K: ModelKey, N: Model<Key = K> + Serialize + fmt::Debug> From<N> for AnyMorph<K> {
    fn from(model: N) -> Self {
        Self {
            morph: MorphType::named(N::META.morph),
            key: N::META.key.get(&model).clone(),
            model: Some(Box::new(model)),
        }
    }
}

impl<K: ModelKey> IntoMorph<AnyMorph<K>> for &AnyMorph<K> {
    fn __morph(self) -> AnyMorph<K> {
        self.clone()
    }
}

impl<K: ModelKey> IntoMorphParent<AnyMorph<K>> for &AnyMorph<K> {
    fn __morph_parent(self) -> MorphParent<AnyMorph<K>> {
        MorphParent::Model(self.clone())
    }
}

impl<K: Clone> Clone for AnyMorph<K> {
    fn clone(&self) -> Self {
        Self {
            morph: self.morph.clone(),
            key: self.key.clone(),
            model: self.model.as_ref().map(|model| model.clone_box()),
        }
    }
}

impl<K: fmt::Debug> fmt::Debug for AnyMorph<K> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.model {
            Some(model) => model.debug(formatter),
            None => formatter
                .debug_struct("Unresolved")
                .field("type", &self.morph)
                .field("id", &self.key)
                .finish(),
        }
    }
}

impl<K> Serialize for AnyMorph<K> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match &self.model {
            Some(model) => model
                .to_json()
                .map_err(serde::ser::Error::custom)?
                .serialize(serializer),
            None => serializer.serialize_none(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_past_the_kept_ones_are_owned_by_their_values() {
        let names: Vec<String> = (0..MAX_UNKNOWN_NAMES + 76)
            .map(|i| format!("Tests\\Unknown{i}\\Thing"))
            .collect();

        for name in &names {
            let morph = MorphType::<AnyMorph<i64>>::from_name(name).expect("an unknown name reads");
            assert_eq!(morph.name(), name.as_str());
            assert_eq!(MorphType::<AnyMorph<i64>>::from_name(name), Some(morph));
        }

        let kept = UNKNOWN_NAMES.lock().unwrap_or_else(PoisonError::into_inner).len();
        assert!(kept <= MAX_UNKNOWN_NAMES, "the process keeps {kept} names");
    }
}
