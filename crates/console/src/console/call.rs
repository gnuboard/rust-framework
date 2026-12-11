use std::ffi::OsString;

use super::{Commands, CommandsInternals as _, Console, ConsoleInternals as _, Invoker};
use crate::context::{Context, Internals};
use crate::error::Result;

/// What [`call`] returns: the command's exit status and what it wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CalledCommand {
    /// The command's exit status.
    pub exit_code: u8,
    /// What the command wrote to stdout.
    pub output: String,
    /// What the command wrote to stderr.
    pub error_output: String,
}

/// Runs one of the application's commands from anywhere in the application, such as a handler, a
/// job, or another command, as PHP Laravel's `Artisan::call` does, and returns its exit status
/// and output.
///
/// `arguments` start with the command's name, such as `["cache:forget", "settings"]`. The
/// command runs in this process, in a context of its own outside any request, without prompts:
/// a prompt takes its default answer, and one without a default fails the command. A command
/// that takes `&Application` can run only inside another command.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let called = laravel::console::call(["cache:clear"]).await?;
/// if called.exit_code != 0 {
///     tracing::warn!(output = %called.error_output, "Clearing the cache failed");
/// }
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Returns the command's error, when it fails with one rather than with an exit status.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](crate::Application::scope).
pub async fn call<I, S>(arguments: I) -> Result<CalledCommand>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let current = Context::expect("laravel::console::call()");
    let context = current.of_application();
    if let Some(invoke) = current.local::<Invoker>().0.get() {
        let _ = context.local::<Invoker>().0.set(invoke.clone());
    }
    let arguments: Vec<OsString> = arguments.into_iter().map(Into::into).collect();
    let mut console = Console::captured();
    console.disable_interaction();

    let code = context
        .clone()
        .scope(async {
            context
                .part::<Commands>()
                .run(OsString::from("app"), arguments, &mut console)
                .await
        })
        .await?;
    let (output, error_output) = console.into_output();

    Ok(CalledCommand {
        exit_code: code,
        output,
        error_output,
    })
}
