//! Work that runs once the response has been sent, or once a console command or queued job ends.
//!
//! [`defer`](crate::defer()) registers an async callback in the current request, command, or job.
//! For a request, the callbacks run in a background task after the server has sent the response,
//! so they don't delay it. For a console command or a queued job, they run when it ends. This is
//! Laravel's `defer()` helper, and the framework always runs the deferred callbacks, as Laravel's
//! `InvokeDeferredCallbacks` middleware does.
//!
//! - A callback runs only when the work succeeded (a status below 400, exit code `0`, a job that
//!   didn't fail), unless [`Deferred::always`] marks it.
//! - [`Deferred::name`] names a callback: the last one registered under a name replaces the
//!   others, and [`forget`] cancels it.
//! - Errors and panics are reported and don't stop later callbacks.
//!
//! ```no_run
//! use laravel::defer;
//!
//! # async fn send_receipt(order: i64) -> laravel::Result<()> { let _ = order; Ok(()) }
//! async fn checkout(order: i64) -> &'static str {
//!     laravel::defer(move || send_receipt(order)).name("receipt");
//!     "ordered"
//! }
//!
//! fn cancel_receipt() {
//!     defer::forget("receipt");
//! }
//! ```
//!
//! See the [lifecycle guide](https://github.com/laravel/rust-framework/blob/0.x/docs/lifecycle.md#deferred-callbacks).

pub(crate) use laravel_core::defer::*;
#[doc(inline)]
pub use laravel_core::defer::{Deferred, defer, forget, pending};
