//! The middleware pipeline: the `Middleware` trait, middleware groups, and the application's middleware
//! config.

use std::any::{Any, TypeId, type_name};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::response::IntoResponse;
use axum::routing::{MethodRouter, Route};
use futures_util::future::BoxFuture;
use tower::layer::util::Stack;
use tower::util::Oneshot;
use tower::{Layer as TowerLayer, Service, ServiceExt};

use super::cors::CorsSync;
use super::limits::Limits;
use super::{
    AskProxies, ConvertEmptyStringsToNull, HandleCors, InvalidProxy, SecurityHeaders, SpoofMethods, TrimStrings,
    TrustHosts, TrustProxies,
};
use crate::error::Result;
use crate::http::{Request, Response};

/// Code that runs around a request's handler, written as a type.
///
/// `handle` receives the request and the rest of the stack as [`Next`]. It may pass the request
/// on, change the request before passing it on, change the response afterward, or return its own
/// response without calling `next`. When `handle` returns an error, the error handler renders
/// the error as the response.
///
/// ```
/// use laravel::http::{Middleware, Next, Request, Response};
///
/// struct EnsureJson;
///
/// impl Middleware for EnsureJson {
///     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
///         laravel::abort_unless(request.wants_json(), 406)?;
///
///         Ok(next.run(request).await)
///     }
/// }
/// ```
///
/// You attach middleware by value, so its parameters are fields that the compiler checks, as in
/// `.middleware(`[`Throttle::per_minute(60)`](super::Throttle::per_minute)`)`. If your
/// middleware is a single function, [`#[middleware]`](macro@crate::http::middleware) writes this
/// impl for you. To use a tower layer as middleware, wrap it with [`layer`].
pub trait Middleware: Send + Sync + 'static {
    /// Handle the request, usually by passing it to `next` and returning its response.
    ///
    /// # Errors
    ///
    /// Returning an error skips the rest of the stack, and the error handler renders the
    /// error as the response.
    fn handle(&self, request: Request, next: Next) -> impl Future<Output = Result<Response>> + Send;
}

/// Extract one of a middleware function's leading arguments from the request, as a handler's
/// arguments are extracted. A rejection becomes the response, and the rest of the function doesn't
/// run.
///
/// The future is boxed so the middleware's own future doesn't name `T`. Otherwise proving that
/// future `Send` loses `T`'s lifetime bounds, and `Inject<dyn Trait>` fails with E0477.
#[doc(hidden)]
pub fn __extract<T>(request: &mut Request) -> BoxFuture<'_, std::result::Result<T, Box<Response>>>
where
    T: axum::extract::FromRequestParts<()>,
{
    Box::pin(async move {
        T::from_request_parts(request.parts_mut(), &())
            .await
            .map_err(|rejection| Box::new(Response::from_http(rejection.into_response())))
    })
}

/// What a middleware function may return: a `Response`, or a `laravel::Result<Response>`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a middleware function's result",
    label = "return `Response` or `laravel::Result<Response>`",
    note = "pass the request on with `next.run(request).await`, which returns the `Response`"
)]
pub trait __MiddlewareResult {
    fn into_result(self) -> Result<Response>;
}

impl __MiddlewareResult for Response {
    fn into_result(self) -> Result<Response> {
        Ok(self)
    }
}

impl __MiddlewareResult for Result<Response> {
    fn into_result(self) -> Result<Response> {
        self
    }
}

/// The rest of the middleware stack and the route's handler, passed to [`Middleware::handle`].
pub struct Next {
    /// The middleware in a run that shares one layer.
    chain: Arc<[Arc<dyn Chained>]>,
    /// The first middleware of `chain` that hasn't run.
    index: usize,
    /// The next layer of the route or router, after `chain`.
    layer: Rest,
}

/// What [`Next`] runs after its chain.
#[derive(Clone)]
enum Rest {
    Route(Route),
    /// The middleware that [`Next::through`] added, around the stack it added them to.
    Through(axum::Router),
}

impl Next {
    /// Pass the request to the rest of the stack and return the stack's response.
    ///
    /// The error handler has already rendered any error from later in the stack, so the
    /// response may be an error page.
    pub async fn run(self, request: Request) -> Response {
        Response::from_http(self.call(request).await)
    }

    /// Put `middleware` in front of the rest of the stack, so [`run`](Self::run) passes the
    /// request through them first, in order, as PHP Laravel's
    /// `Pipeline::send(..)->through(..)->then(..)` does.
    ///
    /// Use it when the middleware aren't known until a request arrives, such as when a file or a
    /// setting names them. [`MiddlewareAliases`] turns names into the group to pass. Each
    /// middleware runs as a route's own middleware does: the error handler renders its error
    /// before the middleware outside it sees the response.
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use laravel::http::{Middleware, MiddlewareGroup, Next, Request, Response};
    ///
    /// struct Screens {
    ///     members_only: MiddlewareGroup,
    /// }
    ///
    /// impl Middleware for Screens {
    ///     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
    ///         let next = if request.path().starts_with("/members/") {
    ///             next.through(self.members_only.clone())
    ///         } else {
    ///             next
    ///         };
    ///
    ///         Ok(next.run(request).await)
    ///     }
    /// }
    /// ```
    ///
    /// The middleware are sorted among themselves by the application's
    /// [priority list](MiddlewareConfig::append_to_priority), but not against the route's own,
    /// since those are already running. Limits among them, such as
    /// [`LimitBody`](super::LimitBody) and [`Timeout`](super::Timeout), apply to the rest of the
    /// stack unless the route or its group sets the same limit. A body whose `Content-Length` is
    /// over the limit known when the request was routed has already been refused, so a `LimitBody`
    /// here can lower that limit but not raise it.
    #[must_use]
    pub fn through(self, middleware: impl IntoMiddleware) -> Self {
        use crate::context::Internals as _;

        let mut group = middleware.into_group();
        if group.is_empty() {
            return self;
        }
        let boundary = crate::context::Context::with_current(|context| {
            let through = context.try_part::<ThroughParts>()?;
            group.sort_by_priority(&through.priority);
            Some(Arc::clone(&through.boundary))
        })
        .flatten();

        Self {
            chain: Arc::new([]),
            index: 0,
            layer: Rest::Through(group.around(self, boundary.as_deref())),
        }
    }

    /// The same place in the stack again, for a service that's cloned for each call.
    fn again(&self) -> Self {
        Self {
            chain: Arc::clone(&self.chain),
            index: self.index,
            layer: self.layer.clone(),
        }
    }

    fn call(self, request: Request) -> BoxFuture<'static, axum::response::Response> {
        use crate::context::Internals as _;
        crate::context::Context::with_current(|context| {
            if let Some(state) = context.request() {
                state.set_referer(request.header(http::header::REFERER));
            }
        });

        let Self { chain, index, layer } = self;
        match chain.get(index).map(Arc::clone) {
            Some(middleware) => middleware.call(
                request,
                Self {
                    chain,
                    index: index + 1,
                    layer,
                },
            ),
            None => match layer {
                Rest::Route(route) => Box::pin(call_next(route, request.into_http())),
                Rest::Through(router) => Box::pin(call_next(router, request.into_http())),
            },
        }
    }
}

impl fmt::Debug for Next {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Next")
    }
}

/// A [`Middleware`] with its type erased, which renders its error as the response.
trait Chained: Send + Sync {
    fn call(&self, request: Request, next: Next) -> BoxFuture<'static, axum::response::Response>;

    /// Fast synchronous step used by [`ChainService`] for built-in global middleware to avoid
    /// per-middleware `BoxFuture` allocations and `Request::from_http` round-trips.
    fn try_sync(&self, request: axum::extract::Request, _can_skip_empty: bool) -> SyncStep {
        SyncStep::Async(request)
    }

    /// Whether this middleware is a built-in sync-capable step (used to determine if any custom
    /// middleware follows `TrimStrings` / `ConvertEmptyStringsToNull`).
    fn is_builtin_sync(&self) -> bool {
        false
    }
}

enum SyncStep {
    Continue {
        request: axum::extract::Request,
        after: Option<AfterHook>,
    },
    Respond(axum::response::Response),
    Async(axum::extract::Request),
}

enum AfterHook {
    SecurityHeaders,
    Cors {
        cors: Arc<HandleCors>,
        actual: super::cors::CorsActual,
    },
}

impl AfterHook {
    fn apply(self, headers: &mut http::HeaderMap) {
        match self {
            Self::SecurityHeaders => SecurityHeaders::apply(headers),
            Self::Cors { cors, actual } => cors.apply_after(actual, headers),
        }
    }
}

/// Inline stack storage for response hooks (the default global stack needs at most 2:
/// `SecurityHeaders` and `HandleCors`).
#[derive(Default)]
struct AfterHooks {
    inline: [Option<AfterHook>; 2],
    inline_len: usize,
    extra: Vec<AfterHook>,
}

impl AfterHooks {
    fn push(&mut self, hook: AfterHook) {
        if self.inline_len < self.inline.len() {
            self.inline[self.inline_len] = Some(hook);
            self.inline_len += 1;
        } else {
            self.extra.push(hook);
        }
    }

    fn apply_reverse(&mut self, headers: &mut http::HeaderMap) {
        for hook in self.extra.drain(..).rev() {
            hook.apply(headers);
        }
        while self.inline_len > 0 {
            self.inline_len -= 1;
            if let Some(hook) = self.inline[self.inline_len].take() {
                hook.apply(headers);
            }
        }
    }
}

struct Erased<M>(Arc<M>);

impl<M: Middleware> Chained for Erased<M> {
    fn call(&self, request: Request, next: Next) -> BoxFuture<'static, axum::response::Response> {
        let middleware = Arc::clone(&self.0);
        Box::pin(async move {
            match middleware.handle(request, next).await {
                Ok(response) => response.into_http(),
                Err(error) => error.into_response(),
            }
        })
    }
}

enum BuiltinSync {
    SecurityHeaders(Arc<SecurityHeaders>),
    TrustHosts(Arc<TrustHosts>),
    HandleCors(Arc<HandleCors>),
    SpoofMethods(Arc<SpoofMethods>),
    TrimStrings(Arc<TrimStrings>),
    ConvertEmptyStringsToNull(Arc<ConvertEmptyStringsToNull>),
}

impl BuiltinSync {
    /// The middleware itself.
    fn instance(&self) -> Arc<dyn Any + Send + Sync> {
        match self {
            Self::SecurityHeaders(m) => Arc::clone(m) as _,
            Self::TrustHosts(m) => Arc::clone(m) as _,
            Self::HandleCors(m) => Arc::clone(m) as _,
            Self::SpoofMethods(m) => Arc::clone(m) as _,
            Self::TrimStrings(m) => Arc::clone(m) as _,
            Self::ConvertEmptyStringsToNull(m) => Arc::clone(m) as _,
        }
    }
}

impl Chained for BuiltinSync {
    fn call(&self, request: Request, next: Next) -> BoxFuture<'static, axum::response::Response> {
        match self {
            Self::SecurityHeaders(m) => Erased(Arc::clone(m)).call(request, next),
            Self::TrustHosts(m) => Erased(Arc::clone(m)).call(request, next),
            Self::HandleCors(m) => Erased(Arc::clone(m)).call(request, next),
            Self::SpoofMethods(m) => Erased(Arc::clone(m)).call(request, next),
            Self::TrimStrings(m) => Erased(Arc::clone(m)).call(request, next),
            Self::ConvertEmptyStringsToNull(m) => Erased(Arc::clone(m)).call(request, next),
        }
    }

    fn try_sync(&self, mut request: axum::extract::Request, can_skip_empty: bool) -> SyncStep {
        match self {
            Self::SecurityHeaders(_) => SyncStep::Continue {
                request,
                after: Some(AfterHook::SecurityHeaders),
            },
            Self::TrustHosts(hosts) => {
                let (parts, body) = request.into_parts();
                if let Err(error) = hosts.check_http(&parts) {
                    return SyncStep::Respond(error.into_response());
                }
                SyncStep::Continue {
                    request: axum::extract::Request::from_parts(parts, body),
                    after: None,
                }
            }
            Self::HandleCors(cors) => {
                let (parts, body) = request.into_parts();
                let sync = cors.check_http(&parts);
                let request = axum::extract::Request::from_parts(parts, body);
                match sync {
                    CorsSync::Skip => SyncStep::Continue { request, after: None },
                    CorsSync::Apply(actual) => SyncStep::Continue {
                        request,
                        after: Some(AfterHook::Cors {
                            cors: Arc::clone(cors),
                            actual,
                        }),
                    },
                    CorsSync::Preflight => SyncStep::Async(request),
                }
            }
            Self::SpoofMethods(_) => {
                if request.method() != http::Method::POST {
                    SyncStep::Continue { request, after: None }
                } else {
                    SyncStep::Async(request)
                }
            }
            Self::TrimStrings(trim) => {
                trim.apply_to_http(&mut request, can_skip_empty);
                SyncStep::Continue { request, after: None }
            }
            Self::ConvertEmptyStringsToNull(convert) => {
                convert.apply_to_http(&mut request, can_skip_empty);
                SyncStep::Continue { request, after: None }
            }
        }
    }

    fn is_builtin_sync(&self) -> bool {
        true
    }
}

fn try_downcast_builtin<M: Middleware>(middleware: M) -> std::result::Result<BuiltinSync, M> {
    let mut slot = Some(middleware);
    let any: &mut dyn Any = &mut slot;

    macro_rules! downcast {
        ($($builtin:ident),+) => {$(
            if let Some(builtin) = any.downcast_mut::<Option<$builtin>>().and_then(Option::take) {
                return Ok(BuiltinSync::$builtin(Arc::new(builtin)));
            }
        )+};
    }
    downcast!(
        SecurityHeaders,
        TrustHosts,
        HandleCors,
        SpoofMethods,
        TrimStrings,
        ConvertEmptyStringsToNull
    );

    Err(slot.expect("only a matching downcast takes the middleware"))
}

/// How an entry wraps a whole router.
#[derive(Clone)]
enum ApplyToRouter {
    Layer(Arc<dyn Fn(axum::Router) -> axum::Router + Send + Sync>),
    /// A middleware, which runs in one layer with the middleware next to it.
    Middleware(Arc<dyn Chained>),
}

/// The layer that runs a run of middleware in order, then the layer it wraps.
#[derive(Clone)]
pub struct ChainLayer {
    chain: Arc<[Arc<dyn Chained>]>,
    /// True only when this chain is the sole global middleware layer directly inside the outer
    /// `ResponseBoundary` (no custom Tower layers or global limits outside it).
    sole_global: bool,
}

impl fmt::Debug for ChainLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChainLayer").finish_non_exhaustive()
    }
}

impl TowerLayer<Route> for ChainLayer {
    type Service = ChainService;

    fn layer(&self, layer: Route) -> ChainService {
        let all_builtin = self.chain.iter().all(|step| step.is_builtin_sync());
        ChainService {
            chain: Arc::clone(&self.chain),
            all_builtin,
            sole_global: self.sole_global,
            layer: Arc::new(layer),
        }
    }
}

/// Runs its middleware, handing the last one the layer it wraps as [`Next`]. The layer sits behind an `Arc`
/// for the reason [`shared`] gives.
#[derive(Clone)]
pub struct ChainService {
    chain: Arc<[Arc<dyn Chained>]>,
    all_builtin: bool,
    sole_global: bool,
    layer: Arc<Route>,
}

impl fmt::Debug for ChainService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChainService").finish_non_exhaustive()
    }
}

pub struct ChainFuture(ChainFutureInner);

#[expect(
    clippy::large_enum_variant,
    reason = "Direct is the hot path and avoids boxing RouteFuture"
)]
enum ChainFutureInner {
    Immediate(Option<axum::response::Response>),
    Direct {
        fut: axum::routing::future::RouteFuture<Infallible>,
        after: AfterHooks,
    },
    Async {
        fut: BoxFuture<'static, axum::response::Response>,
        after: AfterHooks,
    },
}

impl fmt::Debug for ChainFuture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChainFuture").finish_non_exhaustive()
    }
}

impl Future for ChainFuture {
    type Output = std::result::Result<axum::response::Response, Infallible>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: we never move `fut` out of `self`; each inner future is structurally pinned.
        match unsafe { &mut self.get_unchecked_mut().0 } {
            ChainFutureInner::Immediate(response) => Poll::Ready(Ok(response.take().expect("polled after completion"))),
            ChainFutureInner::Direct { fut, after } => match unsafe { Pin::new_unchecked(fut) }.poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(Ok(mut response)) => {
                    after.apply_reverse(response.headers_mut());
                    Poll::Ready(Ok(response))
                }
                Poll::Ready(Err(never)) => match never {},
            },
            ChainFutureInner::Async { fut, after } => match fut.as_mut().poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(mut response) => {
                    after.apply_reverse(response.headers_mut());
                    Poll::Ready(Ok(response))
                }
            },
        }
    }
}

impl Service<axum::extract::Request> for ChainService {
    type Response = axum::response::Response;
    type Error = Infallible;
    type Future = ChainFuture;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, mut request: axum::extract::Request) -> Self::Future {
        let mut after = AfterHooks::default();

        for (index, step) in self.chain.iter().enumerate() {
            match step.try_sync(request, self.all_builtin) {
                SyncStep::Continue {
                    request: next_req,
                    after: hook,
                } => {
                    request = next_req;
                    if let Some(hook) = hook {
                        after.push(hook);
                    }
                }
                SyncStep::Respond(mut response) => {
                    after.apply_reverse(response.headers_mut());
                    return ChainFuture(ChainFutureInner::Immediate(Some(response)));
                }
                SyncStep::Async(req) => {
                    let next = Next {
                        chain: Arc::clone(&self.chain),
                        index,
                        layer: Rest::Route(Route::clone(&self.layer)),
                    };
                    return ChainFuture(ChainFutureInner::Async {
                        fut: next.call(Request::from_http(req)),
                        after,
                    });
                }
            }
        }

        if self.sole_global
            && self.all_builtin
            && http_body::Body::is_end_stream(request.body())
            && request.uri().query().is_none()
        {
            use crate::context::Internals as _;
            crate::context::Context::with_current(|ctx| {
                if let Some(req) = ctx.request() {
                    req.mark_boundary_snapshot_clean();
                }
            });
        }

        let mut layer = Route::clone(&self.layer);
        ChainFuture(ChainFutureInner::Direct {
            fut: layer.call(request),
            after,
        })
    }
}

/// Wrap `router` in one layer that runs `chain` in order.
fn chained(router: axum::Router, chain: Vec<Arc<dyn Chained>>) -> axum::Router {
    router.layer(ChainLayer {
        chain: chain.into(),
        sole_global: false,
    })
}

/// Framework code that runs around the service it wraps, as `axum::middleware::from_fn` does, but
/// handed that service itself instead of a boxed [`axum::middleware::Next`].
pub trait Around: Clone + Send + Sync + 'static {
    /// Handle the request, usually by passing it to `next` with [`call_next`].
    fn around<S>(
        self,
        request: axum::extract::Request,
        next: S,
    ) -> impl Future<Output = axum::response::Response> + Send + 'static
    where
        S: Service<axum::extract::Request, Response = axum::response::Response, Error = Infallible> + Send + 'static,
        S::Future: Send;
}

/// Call `service` with `request`.
pub async fn call_next<S>(service: S, request: axum::extract::Request) -> axum::response::Response
where
    S: Service<axum::extract::Request, Response = axum::response::Response, Error = Infallible>,
{
    service.oneshot(request).await.unwrap_or_else(|never| match never {})
}

/// The layer that runs an [`Around`].
#[derive(Debug, Clone)]
pub struct AroundLayer<A>(pub A);

impl<A: Clone, S> TowerLayer<S> for AroundLayer<A> {
    type Service = AroundService<A, S>;

    fn layer(&self, inner: S) -> Self::Service {
        AroundService {
            around: self.0.clone(),
            inner: Arc::new(inner),
        }
    }
}

/// The service an [`AroundLayer`] makes. The service it wraps sits behind an `Arc` for the reason
/// [`shared`] gives.
#[derive(Debug)]
pub struct AroundService<A, S> {
    around: A,
    inner: Arc<S>,
}

impl<A: Clone, S> Clone for AroundService<A, S> {
    fn clone(&self) -> Self {
        Self {
            around: self.around.clone(),
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<A, S> Service<axum::extract::Request> for AroundService<A, S>
where
    A: Around,
    S: Service<axum::extract::Request, Response = axum::response::Response, Error = Infallible>
        + Clone
        + Send
        + Sync
        + 'static,
    S::Future: Send,
{
    type Response = axum::response::Response;
    type Error = Infallible;
    type Future = futures_util::future::Map<
        BoxFuture<'static, axum::response::Response>,
        fn(axum::response::Response) -> Result<axum::response::Response, Infallible>,
    >;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        // The clone that handles the call waits until it's ready...
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: axum::extract::Request) -> Self::Future {
        let next = S::clone(&self.inner);
        futures_util::FutureExt::map(Box::pin(self.around.clone().around(request, next)), Ok as fn(_) -> _)
    }
}

type ApplyToRoute = dyn Fn(MethodRouter) -> MethodRouter + Send + Sync;

#[derive(Clone)]
struct Entry {
    ids: [TypeId; 2],
    name: &'static str,
    /// The middleware or layer itself, for reading the arguments it was given.
    instance: Option<Arc<dyn Any + Send + Sync>>,
    limits: Limits,
    route: Arc<ApplyToRoute>,
    router: ApplyToRouter,
}

/// An ordered list of middleware. The first middleware runs first and wraps the rest.
///
/// You may attach a group anywhere that middleware may go, such as a route, a route group, or
/// [`MiddlewareConfig::web`]:
///
/// ```
/// # use laravel::http::{Middleware, MiddlewareGroup, Next, Request, Response};
/// # struct Authenticate;
/// # impl Middleware for Authenticate {
/// #     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> { Ok(next.run(request).await) }
/// # }
/// # struct EnsureAdmin;
/// # impl Middleware for EnsureAdmin {
/// #     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> { Ok(next.run(request).await) }
/// # }
/// fn admin() -> MiddlewareGroup {
///     MiddlewareGroup::new().with(Authenticate).with(EnsureAdmin)
/// }
/// ```
#[derive(Clone, Default)]
pub struct MiddlewareGroup {
    entries: Vec<Entry>,
}

impl MiddlewareGroup {
    /// An empty group.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add middleware to the end of the group, and return the group.
    #[must_use]
    pub fn with(mut self, middleware: impl IntoMiddleware) -> Self {
        self.append(middleware);
        self
    }

    /// Add middleware to the end of the group, so it runs last.
    pub fn append(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.entries.extend(middleware.into_group().entries);
        self
    }

    /// Add middleware to the start of the group, so it runs first.
    pub fn prepend(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.entries.splice(0..0, middleware.into_group().entries);
        self
    }

    /// Remove every middleware of the given type. The type is a [`Middleware`], or a tower layer
    /// named by its own type, such as `CorsLayer`, or as `Layer<CorsLayer>`.
    pub fn remove<M: 'static>(&mut self) -> &mut Self {
        self.entries.retain(|entry| !entry.ids.contains(&TypeId::of::<M>()));
        self
    }

    /// Sort the middleware whose types `priority` lists into that order, as Laravel's
    /// `SortedMiddleware` does: each listed middleware that comes after a listed middleware of a
    /// lower priority moves to just before it, and the other middleware keep their places.
    pub(crate) fn sort_by_priority(&mut self, priority: &[(TypeId, &'static str)]) {
        if priority.is_empty() {
            return;
        }
        let rank = |entry: &Entry| priority.iter().position(|(id, _)| entry.ids.contains(id));

        'restart: loop {
            let mut last: Option<(usize, usize)> = None;
            for index in 0..self.entries.len() {
                let Some(rank) = rank(&self.entries[index]) else {
                    continue;
                };
                if let Some((last_index, last_rank)) = last
                    && rank < last_rank
                {
                    let entry = self.entries.remove(index);
                    self.entries.insert(last_index, entry);
                    continue 'restart;
                }
                last = Some((index, rank));
            }

            return;
        }
    }

    pub(crate) fn without(&self, excluded: &[TypeId]) -> Self {
        let mut group = self.clone();
        group
            .entries
            .retain(|entry| !entry.ids.iter().any(|id| excluded.contains(id)));
        group
    }

    /// Replace the middleware of the same type, keeping its position. If the group has no
    /// middleware of that type, it stays as it is.
    pub fn replace(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        let replacement = middleware.into_group().entries;
        let is_replaced = |entry: &Entry| replacement.iter().any(|new| new.ids[0] == entry.ids[0]);

        if let Some(index) = self.entries.iter().position(is_replaced) {
            self.entries.retain(|entry| !is_replaced(entry));
            self.entries.splice(index..index, replacement);
        }
        self
    }

    /// Whether the group has middleware of the given type. The type is a [`Middleware`], or a
    /// tower layer named by its own type or as `Layer<L>`.
    #[must_use]
    pub fn contains<M: 'static>(&self) -> bool {
        self.entries.iter().any(|entry| entry.ids.contains(&TypeId::of::<M>()))
    }

    /// The full type names of the middleware, such as `laravel::http::middleware::TrimStrings`,
    /// in the order they run.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &'static str> {
        self.entries.iter().map(|entry| entry.name)
    }

    /// The group's middleware of type `M`, in the order they run, so code such as a test can read
    /// the arguments they were given. The type is a [`Middleware`], or a tower layer named by its
    /// own type.
    ///
    /// ```
    /// use laravel::http::{Middleware, MiddlewareGroup, Next, Request, Response};
    ///
    /// struct RequirePermission(&'static str);
    ///
    /// impl Middleware for RequirePermission {
    ///     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
    ///         Ok(next.run(request).await)
    ///     }
    /// }
    ///
    /// let group = MiddlewareGroup::new().with(RequirePermission("users.read"));
    /// let permissions: Vec<_> = group.instances::<RequirePermission>().map(|required| required.0).collect();
    ///
    /// assert_eq!(permissions, ["users.read"]);
    /// ```
    pub fn instances<M: Send + Sync + 'static>(&self) -> impl Iterator<Item = &M> {
        self.entries
            .iter()
            .filter_map(|entry| entry.instance.as_deref()?.downcast_ref::<M>())
    }

    /// Whether the group is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn limits(&self) -> Limits {
        self.entries
            .iter()
            .rev()
            .fold(Limits::default(), |closest, entry| closest.or(entry.limits))
    }

    pub(crate) fn apply_to_route(
        &self,
        mut route: MethodRouter,
        boundary: &dyn Fn(MethodRouter) -> MethodRouter,
    ) -> MethodRouter {
        // Layers wrap what came before, so the first middleware goes on last...
        // Each middleware's error is rendered with the request as that middleware received it...
        for entry in self.entries.iter().rev() {
            route = boundary((entry.route)(route));
        }
        route
    }

    /// Wrap a whole router in the group's middleware. The middleware runs before routing, so it
    /// may change what gets routed, such as the request method.
    ///
    /// Axum runs a router's own layers after routing, so the router becomes the fallback of an
    /// outer router, whose layers wrap the whole inner router.
    #[doc(hidden)]
    pub fn apply_to_router(&self, router: axum::Router) -> axum::Router {
        let mut router = axum::Router::new().fallback_service(router);

        // No boundary sits between these middleware, so a run of them shares one layer instead of...
        // paying for a layer each...
        let mut run = Vec::new();
        for entry in self.entries.iter().rev() {
            match &entry.router {
                ApplyToRouter::Middleware(middleware) => run.push(Arc::clone(middleware)),
                ApplyToRouter::Layer(layer) => {
                    if !run.is_empty() {
                        run.reverse();
                        router = chained(router, std::mem::take(&mut run));
                    }
                    router = layer(router);
                }
            }
        }
        if !run.is_empty() {
            run.reverse();
            router = chained(router, run);
        }

        // Publish the limits before any of the group's middleware can read the body, wherever it is...
        let limits = self.limits();
        if limits.is_empty() {
            return router;
        }

        router.layer(AroundLayer(Publish(limits)))
    }

    /// The group's middleware around `next`, each inside a `boundary` that renders its error.
    fn around(&self, next: Next, boundary: Option<&RenderErrors>) -> axum::Router {
        let next = Arc::new(next);
        let mut router =
            axum::Router::new().fallback_service(tower::service_fn(move |request: axum::extract::Request| {
                let next = next.again();
                async move { Ok::<_, Infallible>(next.call(Request::from_http(request)).await) }
            }));

        for entry in self.entries.iter().rev() {
            // A limit isn't code to run, and has no instance...
            if entry.instance.is_none() {
                continue;
            }
            router = match &entry.router {
                ApplyToRouter::Middleware(middleware) => chained(router, vec![Arc::clone(middleware)]),
                ApplyToRouter::Layer(layer) => layer(router),
            };
            if let Some(boundary) = boundary {
                router = boundary(router);
            }
        }

        let limits = self.limits();
        if limits.is_empty() {
            return router;
        }

        router.layer(AroundLayer(Publish(limits)))
    }
}

type MakeMiddleware = dyn Fn(&[&str]) -> Result<MiddlewareGroup> + Send + Sync;

/// Names for middleware, so text such as a file or a setting can list them, as PHP Laravel's
/// `$middleware->alias([..])` names them for its route files.
///
/// Each name has a function that makes its middleware from the arguments after the name's colon,
/// separated by commas, as in `throttle:60,1`. [`resolve`](Self::resolve) makes a group from a list
/// of names. Attach the group to a route while you register it, or to a request with
/// [`Next::through`].
///
/// ```
/// use laravel::http::middleware::Throttle;
/// use laravel::http::{Middleware, MiddlewareAliases, Next, Request, Response};
///
/// #[derive(Clone)]
/// struct RequireMember;
///
/// impl Middleware for RequireMember {
///     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
///         Ok(next.run(request).await)
///     }
/// }
///
/// # fn main() -> laravel::Result<()> {
/// let mut aliases = MiddlewareAliases::new();
/// aliases
///     .alias("member", |_| Ok(RequireMember))
///     .alias("throttle", |arguments| {
///         Ok(Throttle::per_minute(arguments.first().unwrap_or(&"60").parse()?))
///     });
///
/// let group = aliases.resolve(["member", "throttle:30"])?;
/// assert_eq!(group.names().len(), 2);
///
/// let error = aliases.resolve(["membr"]).unwrap_err();
/// assert_eq!(error.to_string(), "no middleware has the name `membr`");
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Default)]
pub struct MiddlewareAliases(BTreeMap<String, Arc<MakeMiddleware>>);

impl MiddlewareAliases {
    /// No names yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Name the middleware that `make` makes from the arguments given with the name. `make` may
    /// return a [`MiddlewareGroup`], so one name can stand for several middleware. A name that's
    /// already taken is replaced.
    pub fn alias<M: IntoMiddleware>(
        &mut self,
        name: impl Into<String>,
        make: impl Fn(&[&str]) -> Result<M> + Send + Sync + 'static,
    ) -> &mut Self {
        let make = move |arguments: &[&str]| make(arguments).map(IntoMiddleware::into_group);
        self.0.insert(name.into(), Arc::new(make));
        self
    }

    /// The names, in alphabetical order.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    /// The middleware that `names` lists, in its order. As in PHP Laravel, what follows a name's
    /// first colon is its arguments, separated by commas and not trimmed, and an entry that's in the
    /// list twice runs once.
    ///
    /// # Errors
    ///
    /// Fails with an [`UnknownMiddleware`] for the first name without a middleware, or with the
    /// error of the function that makes a middleware, such as for an argument that isn't a number.
    pub fn resolve<I, S>(&self, names: I) -> Result<MiddlewareGroup>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut seen = std::collections::HashSet::new();
        let mut group = MiddlewareGroup::new();
        for entry in names {
            let entry = entry.as_ref();
            if !seen.insert(entry.to_owned()) {
                continue;
            }
            let (name, arguments) = match entry.split_once(':') {
                Some((name, arguments)) => (name, arguments.split(',').collect()),
                None => (entry, Vec::new()),
            };
            let make = self
                .0
                .get(name)
                .ok_or_else(|| UnknownMiddleware { name: name.to_owned() })?;
            let made =
                make(&arguments).map_err(|error| error.context(format!("the middleware `{entry}` can't be made")))?;
            group.append(made);
        }

        Ok(group)
    }
}

impl fmt::Debug for MiddlewareAliases {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.names()).finish()
    }
}

/// The error for a name that [`MiddlewareAliases::resolve`] has no middleware for.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no middleware has the name `{name}`")]
pub struct UnknownMiddleware {
    name: String,
}

impl UnknownMiddleware {
    /// The name, without its arguments.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Wraps a router in the layer that renders its errors.
type RenderErrors = dyn Fn(axum::Router) -> axum::Router + Send + Sync;

/// What [`Next::through`] needs from the application: its priority list, and its error handler's
/// layer, which is above this module.
pub struct ThroughParts {
    priority: Vec<(TypeId, &'static str)>,
    boundary: Arc<RenderErrors>,
}

impl fmt::Debug for ThroughParts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThroughParts").finish_non_exhaustive()
    }
}

/// The [`ThroughParts`] of an application with the middleware `config`, whose errors `boundary`
/// renders.
pub fn through_parts(
    config: &MiddlewareConfig,
    boundary: impl Fn(axum::Router) -> axum::Router + Send + Sync + 'static,
) -> ThroughParts {
    ThroughParts {
        priority: config.priority.clone(),
        boundary: Arc::new(boundary),
    }
}

/// Framework-only helpers on [`MiddlewareGroup`], kept off its public API.
pub trait MiddlewareGroupInternals {
    /// Returns a single `ChainLayer` when the group has no Tower layers or body/timeout limits,
    /// so the kernel can fuse global middleware into its own `ServiceBuilder` without an extra
    /// `axum::Router::layer` boxing hop.
    fn fast_chain(&self) -> Option<ChainLayer>;
}

impl MiddlewareGroupInternals for MiddlewareGroup {
    fn fast_chain(&self) -> Option<ChainLayer> {
        if !self.limits().is_empty() {
            return None;
        }
        let mut chain = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            match &entry.router {
                ApplyToRouter::Middleware(middleware) => chain.push(Arc::clone(middleware)),
                ApplyToRouter::Layer(_) => return None,
            }
        }
        Some(ChainLayer {
            chain: chain.into(),
            sole_global: true,
        })
    }
}

/// Publishes a group's limits for the code after it.
#[derive(Clone)]
struct Publish(Limits);

impl Around for Publish {
    fn around<S>(
        self,
        mut request: axum::extract::Request,
        next: S,
    ) -> impl Future<Output = axum::response::Response> + Send + 'static
    where
        S: Service<axum::extract::Request, Response = axum::response::Response, Error = Infallible> + Send + 'static,
        S::Future: Send,
    {
        self.0.publish(request.extensions_mut());
        call_next(next, request)
    }
}

impl fmt::Debug for MiddlewareGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.names()).finish()
    }
}

/// A value you can attach as middleware: a [`Middleware`], a [`MiddlewareGroup`], a tower layer
/// wrapped with [`layer`], a limit such as [`LimitBody`](super::LimitBody), or a tuple of up to
/// six of these. A tuple's middleware run in order.
pub trait IntoMiddleware {
    /// Convert into a group.
    fn into_group(self) -> MiddlewareGroup;
}

impl IntoMiddleware for MiddlewareGroup {
    fn into_group(self) -> MiddlewareGroup {
        self
    }
}

impl<M: Middleware> IntoMiddleware for M {
    fn into_group(self) -> MiddlewareGroup {
        MiddlewareGroup::of(self, [TypeId::of::<M>(); 2], type_name::<M>())
    }
}

impl MiddlewareGroup {
    /// A limit, which routing reads instead of running as middleware.
    pub(super) fn of_limits<M: 'static>(limits: Limits) -> Self {
        Self {
            entries: vec![Entry {
                ids: [TypeId::of::<M>(); 2],
                name: type_name::<M>(),
                instance: None,
                limits,
                route: Arc::new(|route| route),
                router: ApplyToRouter::Layer(Arc::new(|router| router)),
            }],
        }
    }

    pub(crate) fn of<M: Middleware>(middleware: M, ids: [TypeId; 2], name: &'static str) -> Self {
        let (middleware, instance): (Arc<dyn Chained>, Arc<dyn Any + Send + Sync>) =
            match try_downcast_builtin(middleware) {
                Ok(builtin) => {
                    let instance = builtin.instance();
                    (Arc::new(builtin), instance)
                }
                Err(middleware) => {
                    let middleware = Arc::new(middleware);
                    (Arc::new(Erased(Arc::clone(&middleware))), middleware)
                }
            };

        let for_route: Arc<[Arc<dyn Chained>]> = Arc::new([Arc::clone(&middleware)]);

        Self {
            entries: vec![Entry {
                ids,
                name,
                instance: Some(instance),
                limits: Limits::default(),
                route: Arc::new(move |route| {
                    route.route_layer(ChainLayer {
                        chain: Arc::clone(&for_route),
                        sole_global: false,
                    })
                }),
                router: ApplyToRouter::Middleware(middleware),
            }],
        }
    }
}

/// Wrap `layer` so the service it wraps sits behind an `Arc`.
///
/// Axum clones a route's service on every call, and `from_fn` clones its inner service again, so
/// each call deep-clones every boxed layer below it: a request through `n` nested layers allocates
/// about `n²` boxes. Behind an `Arc`, a clone stops at the next layer down.
pub fn shared<L>(layer: L) -> Stack<SharedLayer, L> {
    Stack::new(SharedLayer, layer)
}

/// The layer [`shared`] puts under another layer.
#[derive(Debug, Clone, Copy)]
pub struct SharedLayer;

impl<S> TowerLayer<S> for SharedLayer {
    type Service = Shared<S>;

    fn layer(&self, inner: S) -> Shared<S> {
        Shared(Arc::new(inner))
    }
}

/// A service behind an `Arc`, which clones the service only when it's called.
#[derive(Debug)]
pub struct Shared<S>(Arc<S>);

impl<S> Clone for Shared<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<S, R> Service<R> for Shared<S>
where
    S: Service<R> + Clone,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Oneshot<S, R>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        // The clone that handles the call waits until it's ready...
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: R) -> Self::Future {
        S::clone(&self.0).oneshot(request)
    }
}

/// A tower layer used as middleware. You create one with [`layer`].
#[derive(Debug, Clone)]
pub struct Layer<L>(L);

/// Use a tower layer, such as `tower_http::compression::CompressionLayer`, as middleware.
///
/// The layer's service must not fail, so its error type must be `Infallible`, as it is for the
/// layers in `tower_http`.
///
/// ```
/// use laravel::http::layer;
/// use laravel::routing::Router;
/// use tower_http::cors::CorsLayer;
///
/// fn routes(route: &mut Router) {
///     route.get("/status", || async { "Up" }).middleware(layer(CorsLayer::permissive()));
/// }
/// ```
pub const fn layer<L>(layer: L) -> Layer<L> {
    Layer(layer)
}

impl<L> IntoMiddleware for Layer<L>
where
    L: TowerLayer<Route> + Clone + Send + Sync + 'static,
    L::Service: Service<axum::extract::Request, Error = Infallible> + Clone + Send + Sync + 'static,
    <L::Service as Service<axum::extract::Request>>::Response: IntoResponse + 'static,
    <L::Service as Service<axum::extract::Request>>::Future: Send + 'static,
{
    fn into_group(self) -> MiddlewareGroup {
        let for_route = self.0.clone();
        let instance = Arc::new(self.0.clone());
        let for_router = self.0;

        MiddlewareGroup {
            entries: vec![Entry {
                ids: [TypeId::of::<L>(), TypeId::of::<Self>()],
                name: type_name::<L>(),
                instance: Some(instance),
                limits: Limits::default(),
                route: Arc::new(move |route| route.route_layer(for_route.clone())),
                router: ApplyToRouter::Layer(Arc::new(move |router| router.layer(for_router.clone()))),
            }],
        }
    }
}

macro_rules! tuple_middleware {
    ($($name:ident),+) => {
        impl<$($name: IntoMiddleware),+> IntoMiddleware for ($($name,)+) {
            #[expect(non_snake_case, reason = "the bindings reuse the type parameters' names")]
            fn into_group(self) -> MiddlewareGroup {
                let ($($name,)+) = self;
                let mut group = MiddlewareGroup::new();
                $( group.append($name); )+
                group
            }
        }
    };
}

tuple_middleware!(A);
tuple_middleware!(A, B);
tuple_middleware!(A, B, C);
tuple_middleware!(A, B, C, D);
tuple_middleware!(A, B, C, D, E);
tuple_middleware!(A, B, C, D, E, F);

/// The application's middleware. The global middleware runs on every request before routing, and
/// the `web` and `api` groups run on the routes in `src/routes/web.rs` and `src/routes/api.rs`.
///
/// Before any middleware runs, the kernel applies the [trusted proxies](Self::trust_proxies). The
/// default middleware are:
///
/// - The global middleware, in order: [`SecurityHeaders`], [`TrustHosts`], [`HandleCors`],
///   [`SpoofMethods`], [`TrimStrings`], and [`ConvertEmptyStringsToNull`].
/// - The `web` group, in order: [`EncryptCookies`], [`StartSession`], and
///   [`PreventRequestForgery`].
/// - The `api` group, which is empty.
///
/// Unless middleware sets other limits, every route also has a [`LimitBody`](super::LimitBody) of
/// 2 MB for a body read into memory, a [`LimitUploads`](super::LimitUploads) of 16 MB for a
/// multipart form, and a [`Timeout`](super::Timeout) of 30 seconds.
///
/// To customize a default, call [`replace`](Self::replace). To drop one, call
/// [`remove`](Self::remove):
///
/// ```
/// use laravel::http::MiddlewareConfig;
/// use laravel::http::middleware::{PreventRequestForgery, TrimStrings};
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.trust_proxies(["10.0.0.0/8"]);
///     middleware.replace(PreventRequestForgery::new().except(["webhooks/*"]));
///     middleware.remove::<TrimStrings>();
/// }
/// ```
#[derive(Debug, Clone)]
pub struct MiddlewareConfig {
    #[doc(hidden)]
    pub global: MiddlewareGroup,
    pub(crate) web: MiddlewareGroup,
    pub(crate) api: MiddlewareGroup,
    /// The types whose order every route's middleware keep, highest priority first.
    pub(crate) priority: Vec<(TypeId, &'static str)>,
    #[doc(hidden)]
    pub proxies: TrustProxies,
    /// Whether a trusted proxy's `X-Forwarded-Port` sets the port of a request's URL.
    pub(crate) forwarded_port: bool,
    /// The function that names the trusted proxies on every request, when the application has one.
    pub(crate) asked_proxies: Option<AskProxies>,
}

impl MiddlewareConfig {
    /// Trust the `X-Forwarded-*` and `Forwarded` headers from the given proxies. Each proxy is an
    /// IP address, a network such as `10.0.0.0/8`, or `*` for the proxy that calls the
    /// application, whatever its address.
    ///
    /// The kernel removes those headers from requests that come from any other address. It reads
    /// the client's address from the nearest `X-Forwarded-For` entry that isn't a trusted proxy.
    /// An application that never calls `trust_proxies` trusts no proxies, except on Laravel
    /// Cloud, where it trusts the proxy that calls it, as `*` does.
    ///
    /// # Panics
    ///
    /// Panics when a proxy isn't an IP address or network. For a list you don't control, such
    /// as one read from the environment, use [`try_trust_proxies`](Self::try_trust_proxies).
    #[track_caller]
    pub fn trust_proxies<I, S>(&mut self, proxies: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.proxies = TrustProxies::at(proxies);
        self
    }

    /// Trust proxies as [`trust_proxies`](Self::trust_proxies) does, but return an error instead
    /// of panicking when a proxy isn't an IP address or network. After an error, the trusted
    /// proxies stay as they were.
    ///
    /// ```
    /// use laravel::http::MiddlewareConfig;
    ///
    /// fn configure(middleware: &mut MiddlewareConfig, proxies: &str) {
    ///     if let Err(error) = middleware.try_trust_proxies(proxies.split(',')) {
    ///         tracing::warn!("trusting no proxies: {error}");
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with the first proxy that isn't an IP address or network.
    pub fn try_trust_proxies<I, S>(&mut self, proxies: I) -> Result<&mut Self, InvalidProxy>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.proxies = TrustProxies::try_at(proxies)?;
        Ok(self)
    }

    /// Trust the proxies that `proxies` returns, asking it on every request, as PHP Laravel reads
    /// its trusted proxies when each request arrives. Each proxy is an IP address, a network, or
    /// `*`, as [`trust_proxies`](Self::trust_proxies) takes them, and an entry that's none of
    /// those is skipped. Use it when the proxies come from a setting that may change while the
    /// application runs, so the first request after a change already sees the new proxies.
    ///
    /// `proxies` receives the application's configuration. The kernel calls it before any
    /// middleware runs, outside the request's context, so it can't use the container or
    /// `laravel::config()`: give it what it reads, such as a shared copy of the setting.
    ///
    /// ```
    /// use std::sync::{Arc, RwLock};
    ///
    /// use laravel::http::MiddlewareConfig;
    ///
    /// fn configure(middleware: &mut MiddlewareConfig, saved: Arc<RwLock<Vec<String>>>) {
    ///     middleware.trust_proxies_asking(move |_config| saved.read().unwrap().clone());
    /// }
    /// ```
    ///
    /// While the application has such a function, its answer replaces the proxies given to
    /// [`trust_proxies`](Self::trust_proxies) and to
    /// [`trusted_proxies().trust(..)`](super::TrustedProxies::trust).
    pub fn trust_proxies_asking(
        &mut self,
        proxies: impl Fn(&crate::config::Config) -> Vec<String> + Send + Sync + 'static,
    ) -> &mut Self {
        self.asked_proxies = Some(AskProxies::new(proxies));
        self
    }

    /// Read the port of a request's URL from a trusted proxy's `X-Forwarded-Port` header, as PHP
    /// Laravel does. Without this call, the port comes from `X-Forwarded-Host` or `Host` alone.
    ///
    /// Behind a proxy that listens on port 8443 and sends `X-Forwarded-Proto: https`,
    /// `X-Forwarded-Host: example.com`, and `X-Forwarded-Port: 8443`, a request's
    /// [`origin`](super::Request::origin) is then `https://example.com:8443`. The scheme's own
    /// port, 443 for `https` and 80 for `http`, is left out. Turn it on only when every trusted
    /// proxy sends the port its clients connect to.
    pub fn trust_forwarded_port(&mut self) -> &mut Self {
        self.forwarded_port = true;
        self
    }

    /// Trust requests for only these hosts, instead of the host in `APP_URL` and its subdomains.
    /// Each host is a name such as `example.com`, or `*.example.com` for every subdomain. To learn
    /// how Laravel checks hosts, check out [`TrustHosts`].
    pub fn trust_hosts<I, S>(&mut self, hosts: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.replace(TrustHosts::only(hosts))
    }

    /// Replace the middleware of the same type, keeping its position. `replace` looks through the
    /// global middleware and the `web` and `api` groups.
    pub fn replace(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        let replacement = middleware.into_group();

        for group in [&mut self.global, &mut self.web, &mut self.api] {
            group.replace(replacement.clone());
        }
        self
    }

    /// Remove middleware of the given type from the global middleware and the `web` and `api`
    /// groups.
    pub fn remove<M: 'static>(&mut self) -> &mut Self {
        for group in [&mut self.global, &mut self.web, &mut self.api] {
            group.remove::<M>();
        }
        self
    }

    /// Add middleware to the end of the global middleware, so it runs after the others.
    pub fn append(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.global.append(middleware);
        self
    }

    /// Add middleware to the start of the global middleware, so it runs before the others.
    pub fn prepend(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.global.prepend(middleware);
        self
    }

    /// Configure the `web` group, which runs on routes that use sessions, cookies, and pages.
    pub fn web(&mut self, configure: impl FnOnce(&mut MiddlewareGroup)) -> &mut Self {
        configure(&mut self.web);
        self
    }

    /// Configure the `api` group, which runs on stateless API routes.
    pub fn api(&mut self, configure: impl FnOnce(&mut MiddlewareGroup)) -> &mut Self {
        configure(&mut self.api);
        self
    }

    /// Add middleware of type `M` to the end of the priority list, unless the list has it.
    ///
    /// The priority list sorts the middleware of each route, from its group and its own, as
    /// Laravel's `$middlewarePriority` does. Middleware of a listed type that would run after
    /// middleware of a type later in the list moves to run just before it, and the other
    /// middleware keep their places. The list starts empty, so routes run their middleware in the
    /// order they were added. The global middleware isn't sorted.
    ///
    /// ```
    /// use laravel::http::MiddlewareConfig;
    /// use laravel::session::StartSession;
    /// # use laravel::http::{Middleware, Next, Request, Response};
    /// # struct Authenticate;
    /// # impl Middleware for Authenticate {
    /// #     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> { Ok(next.run(request).await) }
    /// # }
    ///
    /// fn configure(middleware: &mut MiddlewareConfig) {
    ///     // A route that adds `Authenticate` before the `web` group's `StartSession` still
    ///     // starts the session first...
    ///     middleware.append_to_priority::<StartSession>().append_to_priority::<Authenticate>();
    /// }
    /// ```
    pub fn append_to_priority<M: 'static>(&mut self) -> &mut Self {
        if !self.priority.iter().any(|(id, _)| *id == TypeId::of::<M>()) {
            self.priority.push((TypeId::of::<M>(), type_name::<M>()));
        }
        self
    }

    /// Add middleware of type `M` to the start of the priority list, unless the list has it, as
    /// [`append_to_priority`](Self::append_to_priority) describes.
    pub fn prepend_to_priority<M: 'static>(&mut self) -> &mut Self {
        if !self.priority.iter().any(|(id, _)| *id == TypeId::of::<M>()) {
            self.priority.insert(0, (TypeId::of::<M>(), type_name::<M>()));
        }
        self
    }

    /// The full type names in the priority list, highest priority first.
    pub fn priority(&self) -> impl ExactSizeIterator<Item = &'static str> {
        self.priority.iter().map(|(_, name)| *name)
    }
}

#[cfg(test)]
mod tests {
    use tower::layer::util::Identity;

    use super::*;
    use crate::http::middleware::{ConvertEmptyStringsToNull, TrimStrings};

    fn group() -> MiddlewareGroup {
        MiddlewareGroup::new()
            .with(TrimStrings::default())
            .with(layer(Identity::new()))
            .with(ConvertEmptyStringsToNull::default())
    }

    #[test]
    fn removes_middleware_by_type() {
        let mut group = group();
        group.remove::<TrimStrings>();

        assert_eq!(group.names().len(), 2);
        assert!(!group.contains::<TrimStrings>());
    }

    #[test]
    fn removes_layers_by_their_own_type_or_as_layer() {
        let mut by_type = group();
        by_type.remove::<Identity>();
        assert!(!by_type.contains::<Identity>());

        let mut as_layer = group();
        as_layer.remove::<Layer<Identity>>();
        assert!(!as_layer.names().any(|name| name == type_name::<Identity>()));
    }

    #[test]
    fn replaces_middleware_and_layers_in_place() {
        let mut group = group();
        group
            .replace(layer(Identity::new()))
            .replace(TrimStrings::except(["secret"]));

        assert_eq!(
            group.names().collect::<Vec<_>>(),
            [
                type_name::<TrimStrings>(),
                type_name::<Identity>(),
                type_name::<ConvertEmptyStringsToNull>()
            ]
        );
    }

    #[test]
    fn sorts_listed_middleware_as_laravel_does() {
        struct A;
        struct B;
        struct C;
        let mut group = MiddlewareGroup::new()
            .with(layer(Identity::new()))
            .with(ConvertEmptyStringsToNull::default())
            .with(TrimStrings::default());
        let priority = [
            (TypeId::of::<TrimStrings>(), type_name::<TrimStrings>()),
            (TypeId::of::<A>(), type_name::<A>()),
            (
                TypeId::of::<ConvertEmptyStringsToNull>(),
                type_name::<ConvertEmptyStringsToNull>(),
            ),
            (TypeId::of::<B>(), type_name::<B>()),
            (TypeId::of::<C>(), type_name::<C>()),
        ];
        group.sort_by_priority(&priority);

        assert_eq!(
            group.names().collect::<Vec<_>>(),
            [
                type_name::<Identity>(),
                type_name::<TrimStrings>(),
                type_name::<ConvertEmptyStringsToNull>()
            ]
        );
    }

    #[test]
    fn replacing_missing_middleware_changes_nothing() {
        let mut group = MiddlewareGroup::new().with(TrimStrings::default());

        group.replace(ConvertEmptyStringsToNull::default());

        assert!(!group.contains::<ConvertEmptyStringsToNull>());
    }
}
