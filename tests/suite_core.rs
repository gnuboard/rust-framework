//! Core, container, configuration, console, cache, Redis, and framework layout integration tests.

mod support;

mod base_path;
mod boot;
mod cache;
#[cfg(feature = "database-sqlite")]
mod cache_database;
mod cache_extensions;
mod cache_failover;
mod cache_file;
mod cache_headers;
mod cache_logging;
#[cfg(feature = "redis")]
mod cache_redis;
mod concurrency;
mod config;
mod config_sections;
mod console;
mod console_choices;
mod console_functions;
mod console_interaction;
mod console_presentation;
mod console_signals;
mod console_verbosity;
mod container;
mod container_discovery;
mod context;
mod context_values;
mod defaults;
mod errors;
mod errors_fallbacks;
mod feature;
#[cfg(feature = "database-sqlite")]
mod feature_database;
mod feature_templates;
mod hashing;
mod log_channels;
mod logging;
mod lottery;
mod module_layers;
mod once_attribute;
#[cfg(feature = "redis")]
mod redis;
mod testing;
mod testing_logs;
mod time;
mod vendor;
mod workspace_layout;
