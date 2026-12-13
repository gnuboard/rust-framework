//! Named log channels: loggers with their own processors and handlers, as PHP Laravel's
//! `Log::channel(..)` returns them.
//!
//! The application's log lines come from `tracing`'s macros and go to the channels that
//! `LOG_CHANNEL` lists. A named channel is for records that go somewhere of their own, such as an
//! audit trail in a database table. [`channel`] returns the channel's [`Logger`], whose
//! [`Handler`]s write each record and whose [`Processor`]s change it first. Handlers are
//! asynchronous, and writing a record awaits them.
//!
//! ```no_run
//! # async fn example() -> laravel::Result<()> {
//! laravel::logging::channel("audit")
//!     .await?
//!     .info("order.refunded", serde_json::json!({ "order_id": 42 }))
//!     .await?;
//! # Ok(()) }
//! ```
//!
//! Define a channel in the [`logging`](crate::config::logging::Logging::add_channel)
//! configuration, and register the driver that creates its logger with
//! [`Registrar::log_channels`](crate::container::Registrar::log_channels). To learn more, check
//! out the [logging guide](https://github.com/laravel/rust-framework/blob/0.x/docs/logging.md#named-channels).

#[doc(inline)]
pub use laravel_core::logging::{
    ChannelDefinition, Channels, Handler, IntoContext, Level, LogManager, Logger, Processor, Record, channel, manager,
};
