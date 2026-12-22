//! HTTP, routing, Inertia, views, auth, sessions, storage, and broadcasting integration tests.

mod support;

mod auth_middleware;
mod authentication;
mod authorization;
mod broadcast;
mod broadcast_channels;
mod compress_responses;
mod cookies;
mod cors_php_laravel;
mod deferred;
mod files;
mod global_middleware_errors;
mod head;
mod head_inertia;
mod headers;
mod http;
mod http_client;
mod http_client_proxy;
mod http_client_retries;
mod http_client_uploads;
mod inertia;
mod internal_requests;
mod localization;
mod middleware_aliases;
mod middleware_functions;
mod path_encoding;
mod precognition;
mod rate_limiting;
mod rate_limiting_fixed_window;
mod request_bearer;
mod requests;
mod resources;
mod root_views;
mod route_current_middleware;
mod route_middleware_arguments;
mod route_middleware_priority;
mod route_names;
mod route_table_lookup;
mod routing;
mod server;
mod session_cookie_settings;
#[cfg(feature = "database-sqlite")]
mod session_database;
#[cfg(feature = "redis")]
mod session_redis;
mod session_stores;
mod signed;
mod social;
mod sse;
mod storage;
mod storage_http;
mod storage_laravel_cloud;
#[cfg(feature = "s3")]
mod storage_s3;
mod storage_settings;
mod streamed;
mod streaming;
mod trusted_requests;
mod uploads;
mod view_engines;
mod views;
mod web;
