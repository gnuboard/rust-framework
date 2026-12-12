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

use std::sync::{Arc, Mutex, PoisonError};

use super::Console;
use crate::context::{Context, Internals};

/// The event dispatched once a command's arguments parse, before the command runs.
///
/// A listener may write to the command's console through [`output`](Self::output), and may
/// [stop the command](Self::exit) before it runs, such as on a server that mustn't run workers:
///
/// ```
/// use laravel::Application;
/// use laravel::console::events::CommandStarting;
/// use laravel::event::Event;
///
/// Application::configure().with_events(|events, _| {
///     events.listen(|event: Event<CommandStarting>| async move {
///         if event.command == "queue:work" && std::env::var_os("STANDBY").is_some() {
///             event.output.warn("This server is on standby, so it runs no workers.");
///             event.exit(1);
///         }
///     });
/// });
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CommandStarting {
    /// The command's name, such as `cache:clear`.
    pub command: String,
    /// The arguments after the command's name, as given.
    pub arguments: Vec<String>,
    /// Writes to the command's console, as PHP Laravel's `$event->output` does.
    pub output: CommandOutput,
}

impl CommandStarting {
    /// Stops the command before it runs. The console writes what the listeners wrote to
    /// [`output`](Self::output), then exits with `exit_code` instead of running the command. It
    /// dispatches no [`CommandFinished`] event. When several listeners stop the command, the
    /// first one's exit status wins.
    pub fn exit(&self, exit_code: u8) {
        self.output.pending().exit.get_or_insert(exit_code);
    }
}

/// What a [`CommandStarting`] listener writes to the command's console. The console shows the
/// messages, in the order written, once every listener has returned and before the command runs.
#[derive(Clone, Debug, Default)]
pub struct CommandOutput(Arc<Mutex<Pending>>);

#[derive(Debug, Default)]
struct Pending {
    messages: Vec<(Kind, String)>,
    exit: Option<u8>,
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    Line,
    Info,
    Success,
    Warning,
    Error,
}

impl CommandOutput {
    /// Writes a line to stdout, as [`Console::line`] does.
    pub fn line(&self, message: impl Into<String>) {
        self.push(Kind::Line, message);
    }

    /// Writes an informational message to stderr, as [`Console::info`] does.
    pub fn info(&self, message: impl Into<String>) {
        self.push(Kind::Info, message);
    }

    /// Writes a success message to stderr, as [`Console::success`] does.
    pub fn success(&self, message: impl Into<String>) {
        self.push(Kind::Success, message);
    }

    /// Writes a warning to stderr, as [`Console::warn`] does.
    pub fn warn(&self, message: impl Into<String>) {
        self.push(Kind::Warning, message);
    }

    /// Writes an error to stderr, as [`Console::error`] does. Writing an error doesn't stop the
    /// command. To stop it, call [`CommandStarting::exit`].
    pub fn error(&self, message: impl Into<String>) {
        self.push(Kind::Error, message);
    }

    fn push(&self, kind: Kind, message: impl Into<String>) {
        self.pending().messages.push((kind, message.into()));
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes the listeners' messages to the console, and returns the exit status of a listener
    /// that stopped the command.
    pub(super) fn flush(&self, console: &mut Console) -> Option<u8> {
        let (messages, exit) = {
            let mut pending = self.pending();
            (std::mem::take(&mut pending.messages), pending.exit)
        };
        for (kind, message) in messages {
            match kind {
                Kind::Line => console.line(message),
                Kind::Info => console.info(message),
                Kind::Success => console.success(message),
                Kind::Warning => console.warn(message),
                Kind::Error => console.error(message),
            }
        }

        exit
    }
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
