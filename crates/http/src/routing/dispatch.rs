use std::cmp::Ordering;
use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use axum::routing::MethodRouter;
use http::{HeaderValue, Method, StatusCode, header};
use tower::ServiceExt;

use super::constraint::Accepted;
use super::domain::Domain;
use super::table::{RouteIdentity, attach_current_route};
use crate::error::routing::{method_not_allowed, sort_methods};
use crate::http::middleware::limits::Limits;

pub(super) struct HostRoutes {
    pub(super) domain: Option<Domain>,
    pub(super) methods: Vec<MethodRoutes>,
    pub(super) fallbacks: matchit::Router<usize>,
    pub(super) root_fallback: Option<usize>,
    pub(super) fallback: MethodRouter,
}

impl HostRoutes {
    fn match_method<'r>(&'r self, method: &Method, path: &str, domain: &[(String, String)]) -> Option<&'r RouteMatch> {
        let lookup = |target: &Method| {
            let entry = self.methods.iter().find(|entry| entry.method == *target)?;
            entry.find(path, domain).map(|(route, _)| route)
        };

        let found = lookup(method);
        if *method != Method::HEAD {
            return found;
        }

        // A `GET` route also answers `HEAD`, so compare both trees and keep `HEAD` on a tie...
        match (found, lookup(&Method::GET)) {
            (Some(head), Some(get)) if compare_specificity(&get.pattern, &head.pattern).is_gt() => Some(get),
            (Some(head), _) => Some(head),
            (None, get) => get,
        }
    }
}

/// How `left` ranks against `right` in `matchit` for a path both patterns match: static segments
/// beat wildcards, longer static prefixes beat shorter ones, and `{param}` beats `{*catchall}`.
fn compare_specificity(left: &str, right: &str) -> Ordering {
    let rank = |segment: &str| match segment.find('{') {
        None => (usize::MAX, true),
        Some(prefix) => (prefix, !segment[prefix + 1..].starts_with('*')),
    };

    left.split('/').map(rank).cmp(right.split('/').map(rank))
}

/// One method's routes, matched apart from other methods' so that a static path on one method
/// can't hide a parameter on another.
pub(super) struct MethodRoutes {
    pub(super) method: Method,
    /// The index in `shapes` of the most specific path that matches.
    pub(super) paths: matchit::Router<usize>,
    pub(super) shapes: Vec<Shape>,
    /// The indexes of the shapes that `paths` can't hold beside another one, such as
    /// `/users/{*path}` beside `/users/{id}`.
    pub(super) overlapping: Vec<usize>,
}

/// The routes whose paths match the same requests, because only their parameters differ.
pub(super) struct Shape {
    /// Matches the routes' path alone.
    pub(super) path: matchit::Router<()>,
    /// The routes, in registration order. Each but the last is constrained.
    pub(super) routes: Vec<RouteMatch>,
}

impl MethodRoutes {
    /// The route for a path, with the values of the path's parameters. That's the first route of the
    /// most specific path, or else of the next path, that accepts the values.
    fn find<'r, 'p>(
        &'r self,
        path: &'p str,
        domain: &[(String, String)],
    ) -> Option<(&'r RouteMatch, matchit::Params<'r, 'p>)> {
        let overlaps = || {
            self.overlapping
                .iter()
                .any(|&shape| self.shapes[shape].path.at(path).is_ok())
        };
        match self.paths.at(path) {
            Ok(best) => {
                if let Some(route) = self.shapes[*best.value].accepting(&best.params, domain)
                    && !overlaps()
                {
                    return Some((route, best.params));
                }
            }
            Err(_) if !overlaps() => return None,
            Err(_) => {}
        }

        // Rare: the path has an encoded `/`, or a value that every route of the path turns down, or
        // it matches a path that the tree can't hold beside another...
        self.shapes
            .iter()
            .filter_map(|shape| {
                let matched = shape.path.at(path).ok()?;
                Some((shape.accepting(&matched.params, domain)?, matched.params))
            })
            .min_by(|(left, _), (right, _)| compare_specificity(&right.pattern, &left.pattern))
    }
}

impl Shape {
    fn accepting(&self, params: &matchit::Params<'_, '_>, domain: &[(String, String)]) -> Option<&RouteMatch> {
        self.routes
            .iter()
            .find(|route| route.accepted.accepts(params.iter().map(|(_, value)| value), domain))
    }
}

pub(super) struct RouteMatch {
    pub(super) order: usize,
    /// The path the route was registered with, such as `/posts/{post}`.
    pub(super) pattern: Box<str>,
    pub(super) accepted: Accepted,
    /// The route, when it's an API route, so a `405` for its path renders as JSON.
    pub(super) api: Option<Arc<RouteIdentity>>,
    /// The route alone, at this path.
    pub(super) router: axum::Router,
}

#[derive(Clone)]
pub(super) struct DomainParams(pub(super) Vec<(String, String)>);

/// The methods that the routes of a refused request's path take, for [`refuse`].
#[derive(Clone)]
struct Refused(Vec<Method>);

/// Answers a request whose method the routes of its path don't take with the `405` error. It runs
/// inside a response boundary, so the global middleware sees the rendered response.
pub(super) async fn refuse(request: Request) -> Response {
    let allowed = request
        .extensions()
        .get::<Refused>()
        .map(|refused| refused.0.clone())
        .unwrap_or_default();

    method_not_allowed(request.method().clone(), request.uri().path(), allowed).into_response()
}

pub(super) fn router(routes: Vec<HostRoutes>, refusal: MethodRouter) -> axum::Router {
    let routes = Arc::new(routes);
    axum::Router::new().fallback_service(tower::service_fn(move |request| {
        dispatch(request, Arc::clone(&routes), refusal.clone())
    }))
}

async fn dispatch(
    mut request: Request,
    routes: Arc<Vec<HostRoutes>>,
    refusal: MethodRouter,
) -> Result<Response, Infallible> {
    // Only the generic host has no domain, so an application without domain routes never needs the host.
    let origin = (routes.len() > 1).then(|| {
        crate::http::request::lazy_origin_in(request.headers(), request.uri(), request.extensions()).into_string()
    });
    let host = origin.as_deref().map_or("", crate::http::middleware::hosts::host_of);
    let hosts = || {
        routes.iter().filter_map(|routes| match &routes.domain {
            Some(domain) => domain.captures(host).map(|params| (routes, params)),
            None => Some((routes, Vec::new())),
        })
    };
    let path = request.uri().path();
    let method = request.method();

    let mut selected = None;
    for (routes, params) in hosts() {
        if let Some(route) = routes.match_method(method, path, &params) {
            let priority = (routes.domain.is_none(), route.order);
            if selected.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                selected = Some((priority, &route.router, params));
            }
        }
    }
    if let Some((_, router, params)) = selected {
        if !params.is_empty() {
            request.extensions_mut().insert(DomainParams(params));
        }
        return router.clone().oneshot(request).await;
    }

    let mut allowed = Vec::new();
    let mut refused = None;
    for (routes, params) in hosts() {
        for entry in &routes.methods {
            let Some((route, values)) = entry.find(path, &params) else {
                continue;
            };
            allowed.push(entry.method.clone());
            if entry.method == Method::GET {
                allowed.push(Method::HEAD);
            }
            let priority = (routes.domain.is_none(), route.api.is_none(), route.order);
            if refused.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                let values = route.accepted.named(values.iter().map(|(_, value)| value));
                refused = Some((priority, route.api.clone(), [params.clone(), values].concat()));
            }
        }
    }
    // The host whose route refused the method answers, so an API route's `405` is JSON, and the...
    // response allows the methods of every host...
    if let Some((_, api, params)) = refused {
        let options = method == Method::OPTIONS;
        let (mut parts, _) = request.into_parts();
        if let Some(route) = api
            && let Some(response) = attach_current_route(&mut parts, route, params, None, Limits::default())
        {
            return Ok(response);
        }
        if !options {
            parts.extensions.insert(Refused(allowed));
            let request = Request::from_parts(parts, axum::body::Body::empty());

            return refusal.oneshot(request).await;
        }
        let mut response = StatusCode::OK.into_response();
        response.headers_mut().insert(header::ALLOW, allow(allowed));
        return Ok(response);
    }

    let mut generic = None;
    let mut fallback = None;
    for (routes, params) in hosts() {
        if routes.domain.is_none() {
            generic = Some(routes);
        }
        let fallback_order = routes
            .fallbacks
            .at(path)
            .ok()
            .map(|matched| *matched.value)
            .or(routes.root_fallback);
        if let Some(order) = fallback_order {
            let priority = (routes.domain.is_none(), order);
            if fallback.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                fallback = Some((priority, routes, params));
            }
        }
    }
    let (selected, params) = fallback.map_or_else(
        || (generic.expect("a generic router is always compiled"), Vec::new()),
        |(_, selected, params)| (selected, params),
    );
    request.extensions_mut().insert(DomainParams(params));
    // A fallback handles `GET` and `HEAD` alone, so Axum's method router names them in `Allow` on the `404` it
    // gives any other method. No route allows anything at this path, and PHP Laravel's `404` has no `Allow`.
    let unhandled = !matches!(*request.method(), Method::GET | Method::HEAD);
    let mut response = selected.fallback.clone().oneshot(request).await?;
    if unhandled && response.status() == StatusCode::NOT_FOUND {
        response.headers_mut().remove(header::ALLOW);
    }
    Ok(response)
}

/// The `Allow` header of an `OPTIONS` response, with the methods in Laravel's order.
fn allow(mut allowed: Vec<Method>) -> HeaderValue {
    sort_methods(&mut allowed);
    let allowed = allowed.iter().map(Method::as_str).collect::<Vec<_>>().join(", ");

    allowed.parse().expect("HTTP methods form a valid header")
}
