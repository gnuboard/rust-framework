//! Events that the console dispatches around each command it runs, as PHP Laravel's
//! `CommandStarting` and `CommandFinished` events.
//!
//! ```
//! use laravel::Application;
//! use laravel::console::events::CommandStarting;
//! use laravel::event::Event;
//!
//! Application::configure().with_events(|events, _| {
//!     events.listen(|event: Event<CommandStarting>| async move {
//!         tracing::info!(command = %event.command, "Running a command");
//!     });
//! });
//! ```

use crate::context::{Context, Internals};

/// The event dispatched once a command's arguments parse, before the command runs.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CommandStarting {
    /// The command's name, such as `cache:clear`.
    pub command: String,
    /// The arguments after the command's name, as given.
    pub arguments: Vec<String>,
}

/// The event dispatched after a command returns its exit status. A command that fails with an
/// error doesn't dispatch it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CommandFinished {
    /// The command's name, such as `cache:clear`.
    pub command: String,
    /// The command's exit status.
    pub exit_code: u8,
}

/// Dispatches `event` to the application's listeners, when the application has an event
/// dispatcher, and reports a listener's error instead of failing the command.
pub(super) async fn dispatch<E: Send + Sync + 'static>(context: &Context, event: E) {
    if context.try_part::<laravel_core::event::Dispatch>().is_none() {
        return;
    }
    if let Err(error) = laravel_core::event::dispatch(event).await {
        context.report(error);
    }
}
