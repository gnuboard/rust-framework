use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The environment variables that configuration is read from.
///
/// [`Env::from_process`] reads the process's environment along with `.env`. In tests, build an
/// `Env` from a fixed set of variables with [`Env::from_iter`]:
///
/// ```
/// use laravel::config::Env;
///
/// let env = Env::from_iter([("SESSION_LIFETIME", "60"), ("APP_DEBUG", "maybe")]);
///
/// assert_eq!(env.get::<u64>("SESSION_LIFETIME"), Some(60));
/// assert_eq!(env.get::<bool>("APP_DEBUG"), None);
/// assert!(env.validate().is_err());
/// ```
///
/// Reading a variable that's set to an invalid value doesn't fail at that point. The read
/// returns `None`, so a default can follow, and the `Env` records the problem. Later,
/// [`Env::validate`] reports every recorded problem at once. The application validates its
/// `Env` after its config files have run, so a typo stops the application at startup instead of
/// leaving the default in place without a warning.
#[derive(Default)]
pub struct Env {
    vars: HashMap<String, String>,
    problems: Mutex<Vec<Problem>>,
    /// The `.env` file's variables, for the process's environment.
    dotenv: Vec<(String, String)>,
}

#[derive(Clone)]
struct Problem {
    key: String,
    message: String,
}

#[derive(Clone, Default)]
pub(crate) struct Problems(Vec<Problem>);

/// Messages may include values, so `Debug` shows only the names.
impl fmt::Debug for Problems {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|problem| &problem.key))
            .finish()
    }
}

impl Env {
    /// Returns the process's environment, plus the variables that the `.env` file in the working
    /// directory sets. A variable already set in the process takes precedence over `.env`.
    ///
    /// When the process's `APP_ENV` names an environment, such as `production`, and the working
    /// directory has a file for it, such as `.env.production`, that file takes the place of `.env`,
    /// as in PHP Laravel. A command line option `--env=<name>` (or `--env <name>`) comes first, as
    /// PHP Laravel's console option does: the file for that name takes the place of `.env` when it
    /// exists, and the environment, `APP_ENV`, is that name whether or not the file exists.
    /// [`Env::environment_file_path`] returns the file that `from_process` reads.
    ///
    /// If the file can't be read or contains a syntax error, `from_process` loads none of its
    /// variables, and [`Env::validate`] reports the problem.
    ///
    /// `from_process` leaves the process's environment unchanged, so applications created in
    /// tests don't change the environment that they share.
    /// [`Application::run`](crate::Application::run) does load `.env` into the process's
    /// environment, so libraries that read the process's environment directly see the
    /// variables.
    #[must_use]
    pub fn from_process() -> Self {
        Self::from_process_in(Path::new(""), &Selection::of_process())
    }

    fn from_process_in(dir: &Path, selection: &Selection) -> Self {
        let path = environment_file(dir, selection);
        let label = path
            .file_name()
            .map_or_else(|| ".env".into(), |name| name.to_string_lossy().into_owned());
        let mut env = Self::from_process_and_files(&[(label.as_str(), path)], true);
        // The console option names the environment over the process and the file, as PHP Laravel's `detectEnvironment` does...
        if let Some(name) = &selection.argument {
            env.vars.insert("APP_ENV".to_owned(), name.clone());
        }
        env
    }

    /// Returns the path of the environment file that the application reads in `dir`: the file for
    /// the environment that the command line option `--env` names, when `dir` has one, or else the
    /// file for the environment that the process's `APP_ENV` names, such as `.env.production`,
    /// when `dir` has one, or `.env` otherwise. PHP Laravel's `LoadEnvironmentVariables` picks the
    /// file the same way, and `APP_ENV` inside `.env` doesn't count, because the choice is made
    /// before the file is read.
    ///
    /// The returned file needn't exist.
    #[must_use]
    pub fn environment_file_path(dir: impl AsRef<Path>) -> PathBuf {
        environment_file(dir.as_ref(), &Selection::of_process())
    }

    /// Returns the variables that the environment file in `dir` sets, in the order they first
    /// appear, read as the application reads its own: from the file that
    /// [`Env::environment_file_path`] picks, by PHP Laravel's rules for values that span lines,
    /// quotes, escapes, comments, `export`, and `${NAME}` references, which read the process's
    /// environment and then earlier lines. The values are the file's own, so the process's
    /// environment doesn't replace them.
    ///
    /// Use it to hand the application's settings to a program it starts, as PHP Laravel's child
    /// processes receive them:
    ///
    /// ```no_run
    /// use laravel::config::Env;
    ///
    /// # fn example() -> Result<(), laravel::config::InvalidEnv> {
    /// let vars = Env::dotenv_entries(&laravel::config().app.base_path)?;
    /// std::process::Command::new("worker").envs(vars);
    /// # Ok(()) }
    /// ```
    ///
    /// A missing file sets no variables.
    ///
    /// # Errors
    ///
    /// Returns an [`InvalidEnv`] when the file can't be read or contains a syntax error. The
    /// error names the file and the line, but never includes a value.
    pub fn dotenv_entries(dir: impl AsRef<Path>) -> Result<Vec<(String, String)>, InvalidEnv> {
        dotenv_entries_in(dir.as_ref(), &Selection::of_process())
    }

    /// Returns the variables that the environment file at `path` sets, read by the same rules as
    /// [`Env::dotenv_entries`], from that file only: unlike [`Env::dotenv_entries`], it doesn't
    /// pick a file by the environment. Use it for a file the application reads besides the one
    /// for its environment, such as `.env.testing`, which a testing application reads whatever
    /// the environment:
    ///
    /// ```no_run
    /// use laravel::config::Env;
    ///
    /// # fn example() -> Result<(), laravel::config::InvalidEnv> {
    /// let testing = Env::dotenv_file_entries(laravel::config().app.base_path.join(".env.testing"))?;
    /// # Ok(()) }
    /// ```
    ///
    /// A missing file sets no variables.
    ///
    /// # Errors
    ///
    /// Returns an [`InvalidEnv`] when the file can't be read or contains a syntax error. The
    /// error names the file and the line, but never includes a value.
    pub fn dotenv_file_entries(path: impl AsRef<Path>) -> Result<Vec<(String, String)>, InvalidEnv> {
        file_entries(path.as_ref())
    }

    fn from_process_and_files(files: &[(&str, PathBuf)], keep_dotenv: bool) -> Self {
        let mut env: Self = std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect();

        for (label, path) in files {
            match super::dotenv::read(path) {
                Ok(Some(dotenv)) => {
                    for (key, value) in &dotenv {
                        env.vars.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                    if keep_dotenv {
                        env.dotenv = dotenv;
                    }
                    break;
                }
                Ok(None) => {}
                Err(message) => {
                    env.record(label, message);
                    break;
                }
            }
        }

        env
    }

    /// Returns a variable parsed into `T`, or `None` when the variable is missing, empty, or
    /// invalid, so a default can follow:
    ///
    /// ```
    /// # let env = laravel::config::Env::default();
    /// let lifetime: u64 = env.get("SESSION_LIFETIME").unwrap_or(120);
    /// ```
    ///
    /// The values `null`, `empty`, `(null)`, and `(empty)`, in any letter case, count as no
    /// value. For example, `SESSION_DOMAIN=null` sets no domain.
    ///
    /// `get` removes a matching pair of quotes around a value, as `.env` parsing does. So
    /// `APP_NAME="My App"` reads as `My App`, even when a tool such as `docker run --env-file`
    /// passes the quotes along.
    ///
    /// A boolean reads `true`, `(true)`, `1`, `on`, and `yes` as `true`, and `false`, `(false)`,
    /// `0`, `off`, and `no` as `false`, in any letter case. When a value isn't valid for `T`,
    /// `get` returns `None` and the `Env` records the problem for [`Env::validate`].
    pub fn get<T>(&self, key: &str) -> Option<T>
    where
        T: FromStr,
        T::Err: fmt::Display,
    {
        let value = self.value(key)?;

        match parse(value) {
            Ok(parsed) => Some(parsed),
            Err(error) => {
                self.record(key, format!("`{key}` is set to `{value}`, which is invalid: {error}"));
                None
            }
        }
    }

    /// Returns a variable as PHP's `env()` reads it, so that a variable set to an empty value
    /// replaces a default rather than leaving it in place, as [`get`](Env::get) does.
    ///
    /// It returns `None` when the variable isn't set, [`EnvValue::Null`] for `null` or `(null)`,
    /// in any letter case, and [`EnvValue::Text`] otherwise, which is empty for an empty value,
    /// `empty`, or `(empty)`. A matching pair of quotes around the value is removed.
    ///
    /// ```
    /// use laravel::config::{Env, EnvValue};
    ///
    /// let env = Env::from_iter([("MAIL_FROM_NAME", ""), ("MAIL_EHLO_DOMAIN", "null")]);
    ///
    /// assert_eq!(env.get::<String>("MAIL_FROM_NAME"), None);
    /// assert_eq!(env.defined("MAIL_FROM_NAME"), Some(EnvValue::Text(String::new())));
    /// assert_eq!(env.defined("MAIL_EHLO_DOMAIN"), Some(EnvValue::Null));
    /// assert_eq!(env.defined("MAIL_HOST"), None);
    /// ```
    #[must_use]
    pub fn defined(&self, key: &str) -> Option<EnvValue> {
        let value = unquote(self.vars.get(key)?);
        Some(match value.to_ascii_lowercase().as_str() {
            "null" | "(null)" => EnvValue::Null,
            "empty" | "(empty)" => EnvValue::Text(String::new()),
            _ => EnvValue::Text(value.to_owned()),
        })
    }

    /// Returns a variable the application can't run without, parsed into `T`.
    ///
    /// ```
    /// use laravel::config::Env;
    ///
    /// let env = Env::default();
    /// let stripe_key: String = env.require("STRIPE_KEY");
    ///
    /// let error = env.validate().unwrap_err();
    /// assert!(error.to_string().contains("`STRIPE_KEY` is required, but isn't set"));
    /// ```
    ///
    /// When the variable is missing, `require` records the problem for [`Env::validate`], in the
    /// same list where [`get`](Env::get) records invalid values. The application then refuses to
    /// start and lists the variable with every other problem. Until validation runs, `require`
    /// returns `T`'s default for a missing or invalid variable.
    pub fn require<T>(&self, key: &str) -> T
    where
        T: FromStr + Default,
        T::Err: fmt::Display,
    {
        if self.value(key).is_none() {
            self.record(key, format!("`{key}` is required, but isn't set"));
        }

        self.get(key).unwrap_or_default()
    }

    /// Checks that every variable read so far was valid.
    ///
    /// # Errors
    ///
    /// Returns an [`InvalidEnv`] that lists every problem recorded so far. A problem is a
    /// variable set to a value that isn't valid for the type it was read as, a
    /// [required](Env::require) variable that isn't set, or a `.env` file that can't be read.
    pub fn validate(&self) -> Result<(), InvalidEnv> {
        let problems = self.problems();

        if problems.is_empty() {
            Ok(())
        } else {
            Err(InvalidEnv {
                problems: problems.iter().map(|problem| problem.message.clone()).collect(),
            })
        }
    }

    pub(crate) fn read_apart<T>(&self, read: impl FnOnce(&Self) -> T) -> (T, Problems) {
        let others = std::mem::take(&mut *self.problems());
        let value = read(self);
        let recorded = std::mem::replace(&mut *self.problems(), others);

        (value, Problems(recorded))
    }

    pub(crate) fn record_all(&self, problems: &Problems) {
        for problem in &problems.0 {
            self.record(&problem.key, problem.message.clone());
        }
    }

    /// The names of the variables that are set.
    pub(super) fn keys(&self) -> impl Iterator<Item = &str> {
        self.vars.keys().map(String::as_str)
    }

    fn value(&self, key: &str) -> Option<&str> {
        Some(unquote(self.vars.get(key)?)).filter(|value| !is_blank(value))
    }

    fn record(&self, key: &str, message: String) {
        let mut problems = self.problems();

        if !problems.iter().any(|problem| problem.key == key) {
            problems.push(Problem {
                key: key.to_owned(),
                message,
            });
        }
    }

    fn problems(&self) -> MutexGuard<'_, Vec<Problem>> {
        self.problems.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Framework-only helpers on [`Env`], used to assemble test environments and to record problems.
pub trait EnvInternals {
    /// Returns the process's environment plus `.env.testing` in `dir` when it exists, or `.env`
    /// in `dir` otherwise. Process variables take precedence over the file.
    fn from_testing_dir(dir: &Path) -> Self;

    /// Returns whether `key` is set to a non-blank value.
    fn is_set(&self, key: &str) -> bool;

    /// Inserts each `(key, value)` whose `key` is currently unset or blank.
    fn set_fallbacks<'a>(&mut self, vars: impl IntoIterator<Item = (&'a str, &'a str)>);

    /// Inserts or replaces variables from `vars`.
    fn set(&mut self, vars: Vec<(String, String)>);

    /// Records a problem with `key`, such as a combination of variables a section can't use, for
    /// [`Env::validate`].
    fn record_problem(&self, key: &str, message: String);

    /// Takes the `.env` file's variables, which `Application::run` exports to the process.
    fn take_dotenv(&mut self) -> Vec<(String, String)>;
}

impl EnvInternals for Env {
    fn from_testing_dir(dir: &Path) -> Self {
        Self::from_process_and_files(
            &[(".env.testing", dir.join(".env.testing")), (".env", dir.join(".env"))],
            false,
        )
    }

    fn is_set(&self, key: &str) -> bool {
        self.value(key).is_some()
    }

    fn set_fallbacks<'a>(&mut self, vars: impl IntoIterator<Item = (&'a str, &'a str)>) {
        for (key, value) in vars {
            if self.value(key).is_none() {
                self.vars.insert(key.to_owned(), value.to_owned());
            }
        }
    }

    fn set(&mut self, vars: Vec<(String, String)>) {
        self.vars.extend(vars);
    }

    fn record_problem(&self, key: &str, message: String) {
        self.record(key, message);
    }

    fn take_dotenv(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.dotenv)
    }
}

impl<K: Into<String>, V: Into<String>> FromIterator<(K, V)> for Env {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(vars: I) -> Self {
        Self {
            vars: vars
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
            problems: Mutex::default(),
            dotenv: Vec::new(),
        }
    }
}

/// Values are often secrets, so `Debug` shows only the names.
impl fmt::Debug for Env {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut keys: Vec<_> = self.vars.keys().collect();
        keys.sort_unstable();

        f.debug_struct("Env").field("vars", &keys).finish_non_exhaustive()
    }
}

/// A variable that's set, as [`Env::defined`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvValue {
    /// The variable is `null` or `(null)`, which PHP's `env()` reads as `null`.
    Null,
    /// The variable's text, which is empty for an empty value, `empty`, or `(empty)`.
    Text(String),
}

/// The error that [`Env::validate`] returns.
///
/// `InvalidEnv` lists every variable that was invalid or required but missing, and any problem
/// reading `.env`. Its `Display` output shows one problem per line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidEnv {
    problems: Vec<String>,
}

impl fmt::Display for InvalidEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the environment is invalid:")?;

        for problem in &self.problems {
            write!(f, "\n  - {problem}")?;
        }

        Ok(())
    }
}

impl std::error::Error for InvalidEnv {}

/// What picks the environment file: the command line option `--env` and the process's `APP_ENV`.
#[derive(Default)]
struct Selection {
    argument: Option<String>,
    app_env: Option<String>,
}

impl Selection {
    fn of_process() -> Self {
        Self {
            argument: env_argument(std::env::args_os().skip(1)),
            app_env: std::env::var("APP_ENV").ok(),
        }
    }
}

/// The value of the option `--env=<name>` or `--env <name>` among command line arguments, as PHP
/// Laravel's `EnvironmentDetector::getEnvironmentArgument` reads it: the first `--env` counts, and
/// one at the end, without a value, names no environment.
fn env_argument(arguments: impl IntoIterator<Item = std::ffi::OsString>) -> Option<String> {
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        let Some(argument) = argument.to_str() else {
            continue;
        };
        if argument == "--env" {
            return arguments.next()?.into_string().ok();
        }
        if let Some(name) = argument.strip_prefix("--env=") {
            return Some(name.to_owned());
        }
    }
    None
}

/// The environment file in `dir`, as PHP Laravel's
/// `LoadEnvironmentVariables::checkForSpecificEnvironmentFile` picks it: the file for the `--env`
/// option's environment, then the file for `APP_ENV`'s, each when it exists, then `.env`.
fn environment_file(dir: &Path, selection: &Selection) -> PathBuf {
    if let Some(name) = &selection.argument {
        let path = dir.join(format!(".env.{name}"));
        if path.is_file() {
            return path;
        }
    }
    if let Some(name) = selection.app_env.as_deref().and_then(environment_name) {
        let path = dir.join(format!(".env.{name}"));
        if path.is_file() {
            return path;
        }
    }
    dir.join(".env")
}

/// The name that `APP_ENV` gives the environment file's suffix, as PHP Laravel's `Env::get` reads
/// the variable, or `None` when PHP reads it as no environment: empty, `null`, `false`, or `0`.
fn environment_name(value: &str) -> Option<String> {
    match value.to_ascii_lowercase().as_str() {
        // PHP reads `true` as a boolean, which becomes `1` in the file name...
        "true" | "(true)" => return Some("1".to_owned()),
        "false" | "(false)" | "empty" | "(empty)" | "null" | "(null)" => return None,
        _ => {}
    }
    let value = unquote(value);
    (!value.is_empty() && value != "0").then(|| value.to_owned())
}

fn dotenv_entries_in(dir: &Path, selection: &Selection) -> Result<Vec<(String, String)>, InvalidEnv> {
    file_entries(&environment_file(dir, selection))
}

fn file_entries(path: &Path) -> Result<Vec<(String, String)>, InvalidEnv> {
    super::dotenv::read(path)
        .map(Option::unwrap_or_default)
        .map_err(|problem| InvalidEnv {
            problems: vec![problem],
        })
}

fn parse<T: FromStr>(value: &str) -> Result<T, T::Err> {
    value.parse().or_else(|error| match boolean(value) {
        Some(boolean) => boolean.parse().map_err(|_| error),
        None => Err(error),
    })
}

fn boolean(value: &str) -> Option<&'static str> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" | "(true)" => Some("true"),
        "false" | "0" | "off" | "no" | "(false)" => Some("false"),
        _ => None,
    }
}

fn is_blank(value: &str) -> bool {
    value.is_empty()
        || ["null", "(null)", "empty", "(empty)"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
}

fn unquote(value: &str) -> &str {
    ['"', '\'']
        .into_iter()
        .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[test]
    fn defined_variables_read_as_php_reads_them() {
        let env = Env::from_iter([
            ("EMPTY", ""),
            ("WORD", "(Empty)"),
            ("NULL", "NULL"),
            ("QUOTED", "\"My App\""),
            ("BLANK_QUOTES", "''"),
        ]);

        assert_eq!(env.defined("EMPTY"), Some(EnvValue::Text(String::new())));
        assert_eq!(env.defined("WORD"), Some(EnvValue::Text(String::new())));
        assert_eq!(env.defined("NULL"), Some(EnvValue::Null));
        assert_eq!(env.defined("QUOTED"), Some(EnvValue::Text("My App".to_owned())));
        assert_eq!(env.defined("BLANK_QUOTES"), Some(EnvValue::Text(String::new())));
        assert_eq!(env.defined("MISSING"), None);
        assert!(env.validate().is_ok(), "reading doesn't record problems");
    }

    #[rstest]
    #[case::one("1", true)]
    #[case::on("on", true)]
    #[case::yes("YES", true)]
    #[case::upper("TRUE", true)]
    #[case::parenthesized("(true)", true)]
    #[case::zero("0", false)]
    #[case::off("off", false)]
    #[case::no("no", false)]
    #[case::title("False", false)]
    fn booleans_accept_common_words_in_any_case(#[case] value: &str, #[case] expected: bool) {
        let env = Env::from_iter([("FLAG", value)]);

        assert_eq!(env.get("FLAG"), Some(expected));
        assert!(env.validate().is_ok());
    }

    #[rstest]
    #[case::blank("")]
    #[case("null")]
    #[case("(null)")]
    #[case("NULL")]
    #[case("empty")]
    #[case("(empty)")]
    #[case::quoted("\"null\"")]
    #[case::single_quoted("'(empty)'")]
    fn null_and_empty_are_no_value(#[case] value: &str) {
        assert_eq!(
            Env::from_iter([("SESSION_DOMAIN", value)]).get::<String>("SESSION_DOMAIN"),
            None
        );
    }

    #[rstest]
    #[case::double("\"My App\"", "My App")]
    #[case::single("'My App'", "My App")]
    #[case::inner("My \"App\"", "My \"App\"")]
    #[case::mismatched("\"My App'", "\"My App'")]
    #[case::lone("\"", "\"")]
    fn matching_quotes_around_values_are_removed(#[case] value: &str, #[case] expected: &str) {
        assert_eq!(
            Env::from_iter([("APP_NAME", value)])
                .get::<String>("APP_NAME")
                .as_deref(),
            Some(expected)
        );
    }

    #[test]
    fn quoted_values_parse_as_their_type() {
        let env = Env::from_iter([
            ("APP_DEBUG", "\"true\""),
            ("SESSION_LIFETIME", "'60'"),
            ("EMPTY", "\"\""),
        ]);

        assert_eq!(env.get("APP_DEBUG"), Some(true));
        assert_eq!(env.get::<u64>("SESSION_LIFETIME"), Some(60));
        assert_eq!(env.get::<String>("EMPTY"), None);
        assert!(env.validate().is_ok());
    }

    #[test]
    fn numbers_are_not_mistaken_for_booleans() {
        assert_eq!(Env::from_iter([("COUNT", "1")]).get::<u64>("COUNT"), Some(1));
    }

    #[test]
    fn validating_lists_every_invalid_variable_once() {
        let env = Env::from_iter([("APP_DEBUG", "maybe"), ("SESSION_LIFETIME", "forever")]);
        env.get::<bool>("APP_DEBUG");
        env.get::<bool>("APP_DEBUG");
        env.get::<u64>("SESSION_LIFETIME");

        assert_eq!(
            env.validate().unwrap_err().to_string(),
            "the environment is invalid:\n  \
             - `APP_DEBUG` is set to `maybe`, which is invalid: provided string was not `true` or `false`\n  \
             - `SESSION_LIFETIME` is set to `forever`, which is invalid: invalid digit found in string"
        );
    }

    #[test]
    fn invalid_required_variables_are_listed_once() {
        let env = Env::from_iter([("SESSION_LIFETIME", "forever")]);

        assert_eq!(env.require::<u64>("SESSION_LIFETIME"), 0);
        assert_eq!(
            env.validate().unwrap_err().to_string(),
            "the environment is invalid:\n  \
             - `SESSION_LIFETIME` is set to `forever`, which is invalid: invalid digit found in string"
        );
    }

    #[test]
    fn debug_output_hides_values() {
        let output = format!("{:?}", Env::from_iter([("APP_KEY", "base64:secret")]));

        assert!(output.contains("APP_KEY"));
        assert!(!output.contains("secret"));
    }

    #[test]
    fn dotenv_is_read_without_changing_the_process() {
        let path = std::env::temp_dir().join(format!("laravel-env-{}", std::process::id()));
        std::fs::write(&path, "LARAVEL_ENV_TEST_NAME=Laravel\nPATH=/from/dotenv\n").unwrap();

        let mut env = Env::from_process_and_files(&[(".env", path.clone())], true);
        let _ = std::fs::remove_file(&path);

        assert_eq!(env.get::<String>("LARAVEL_ENV_TEST_NAME").as_deref(), Some("Laravel"));
        assert_ne!(
            env.get::<String>("PATH").as_deref(),
            Some("/from/dotenv"),
            "the process wins"
        );
        assert!(std::env::var_os("LARAVEL_ENV_TEST_NAME").is_none());
        assert!(
            env.take_dotenv()
                .contains(&("LARAVEL_ENV_TEST_NAME".to_owned(), "Laravel".to_owned()))
        );
    }

    #[test]
    fn testing_dir_prefers_env_testing_over_dotenv_and_keeps_set_values_over_fallbacks() {
        let dir = std::env::temp_dir().join(format!("laravel-env-testing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".env"),
            "LARAVEL_FROM_DOTENV=yes\nLARAVEL_SHARED=dotenv\nLARAVEL_BLANK=\n",
        )
        .unwrap();

        let mut from_dotenv = Env::from_testing_dir(&dir);
        from_dotenv.set_fallbacks([("LARAVEL_SHARED", "fallback"), ("LARAVEL_BLANK", "filled")]);
        assert_eq!(from_dotenv.get::<String>("LARAVEL_FROM_DOTENV").as_deref(), Some("yes"));
        assert_eq!(from_dotenv.get::<String>("LARAVEL_SHARED").as_deref(), Some("dotenv"));
        assert_eq!(from_dotenv.get::<String>("LARAVEL_BLANK").as_deref(), Some("filled"));
        assert!(from_dotenv.take_dotenv().is_empty());

        std::fs::write(dir.join(".env.testing"), "LARAVEL_SHARED=testing\n").unwrap();
        let from_testing = Env::from_testing_dir(&dir);
        assert_eq!(from_testing.get::<String>("LARAVEL_SHARED").as_deref(), Some("testing"));
        assert_eq!(
            from_testing.get::<String>("LARAVEL_FROM_DOTENV"),
            None,
            ".env.testing replaces .env instead of merging with it"
        );

        std::fs::write(dir.join(".env.testing"), "BROKEN LINE WITHOUT EQUALS\n").unwrap();
        let broken = Env::from_testing_dir(&dir);
        let error = broken.validate().expect_err("malformed .env.testing fails validation");
        assert!(error.to_string().contains(".env.testing"), "{error}");
        assert_eq!(
            broken.get::<String>("LARAVEL_FROM_DOTENV"),
            None,
            "malformed .env.testing doesn't fall back to .env"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A directory of its own for each test, under the system's temporary directory.
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("laravel-env-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_environment_file_follows_app_env_as_in_php_laravel() {
        let dir = temp_dir("app-env");
        std::fs::write(dir.join(".env"), "LARAVEL_FROM=dotenv\n").unwrap();
        std::fs::write(dir.join(".env.production"), "LARAVEL_FROM=production\n").unwrap();
        std::fs::write(dir.join(".env.1"), "LARAVEL_FROM=one\n").unwrap();

        let file = |app_env: Option<&str>| {
            environment_file(&dir, &by_app_env(app_env))
                .file_name()
                .unwrap()
                .to_owned()
        };
        assert_eq!(file(Some("production")), ".env.production");
        assert_eq!(
            file(Some("'production'")),
            ".env.production",
            "PHP removes matching quotes"
        );
        assert_eq!(file(Some("staging")), ".env", "a missing file falls back to .env");
        assert_eq!(file(Some("TRUE")), ".env.1", "PHP reads true as 1");
        for none in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("(null)"),
            Some("empty"),
            Some("\"\""),
        ] {
            assert_eq!(file(none), ".env", "{none:?} names no environment");
        }
        std::fs::create_dir(dir.join(".env.folder")).unwrap();
        assert_eq!(file(Some("folder")), ".env", "only a file counts");

        let production = Env::from_process_in(&dir, &by_app_env(Some("production")));
        assert_eq!(production.get::<String>("LARAVEL_FROM").as_deref(), Some("production"));
        let local = Env::from_process_in(&dir, &by_app_env(Some("local")));
        assert_eq!(local.get::<String>("LARAVEL_FROM").as_deref(), Some("dotenv"));

        std::fs::write(dir.join(".env.production"), "BROKEN LINE\n").unwrap();
        let broken = Env::from_process_in(&dir, &by_app_env(Some("production")));
        let error = broken
            .validate()
            .expect_err("a malformed .env.production fails validation");
        assert!(error.to_string().contains(".env.production"), "{error}");
        assert_eq!(
            broken.get::<String>("LARAVEL_FROM"),
            None,
            "it doesn't fall back to .env"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dotenv_file_entries_read_only_the_named_file() {
        let dir = temp_dir("file-entries");
        let testing = dir.join(".env.testing");
        assert_eq!(
            Env::dotenv_file_entries(&testing),
            Ok(Vec::new()),
            "a missing file sets nothing"
        );

        std::fs::write(dir.join(".env"), "LARAVEL_FROM=dotenv\n").unwrap();
        std::fs::write(&testing, "LARAVEL_BASE=t\nLARAVEL_FROM=\"${LARAVEL_BASE}-testing\"\n").unwrap();
        assert_eq!(
            Env::dotenv_file_entries(&testing).unwrap(),
            [
                ("LARAVEL_BASE".to_owned(), "t".to_owned()),
                ("LARAVEL_FROM".to_owned(), "t-testing".to_owned()),
            ],
            "the named file only, by the same rules as dotenv_entries"
        );

        std::fs::write(&testing, "BROKEN LINE WITHOUT EQUALS\n").unwrap();
        let error = Env::dotenv_file_entries(&testing).expect_err("a malformed file fails");
        assert!(error.to_string().contains(".env.testing"), "{error}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dotenv_entries_read_the_environment_file_by_php_laravels_rules() {
        let dir = temp_dir("entries");
        assert_eq!(
            dotenv_entries_in(&dir, &Selection::default()),
            Ok(Vec::new()),
            "a missing file sets nothing"
        );

        std::fs::write(
            dir.join(".env"),
            "# settings\nexport LARAVEL_NAME=\"Acme Support\"\nLARAVEL_GREETING=\"Hi from ${LARAVEL_NAME}\nsee you\" # bye\nLARAVEL_PATH=a #b\nLARAVEL_RAW='${LARAVEL_NAME}'\nLARAVEL_NAME=Acme\n",
        )
        .unwrap();
        std::fs::write(dir.join(".env.staging"), "LARAVEL_NAME=staging\n").unwrap();

        assert_eq!(
            dotenv_entries_in(&dir, &by_app_env(Some("local"))).unwrap(),
            [
                ("LARAVEL_NAME".to_owned(), "Acme".to_owned()),
                (
                    "LARAVEL_GREETING".to_owned(),
                    "Hi from Acme Support\nsee you".to_owned()
                ),
                ("LARAVEL_PATH".to_owned(), "a".to_owned()),
                ("LARAVEL_RAW".to_owned(), "${LARAVEL_NAME}".to_owned()),
            ]
        );
        assert_eq!(
            dotenv_entries_in(&dir, &by_app_env(Some("staging"))).unwrap(),
            [("LARAVEL_NAME".to_owned(), "staging".to_owned())]
        );

        std::fs::write(dir.join(".env"), "LARAVEL_SECRET=\"open\n").unwrap();
        let error = dotenv_entries_in(&dir, &Selection::default()).unwrap_err().to_string();
        assert!(error.contains(".env") && error.contains("LARAVEL_SECRET"), "{error}");
        assert!(!error.contains("open"), "the error never shows a value: {error}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn by_app_env(app_env: Option<&str>) -> Selection {
        Selection {
            argument: None,
            app_env: app_env.map(str::to_owned),
        }
    }

    #[rstest]
    #[case::with_equals(&["migrate", "--env=staging"], Some("staging"))]
    #[case::with_a_space(&["--env", "staging", "migrate"], Some("staging"))]
    #[case::the_first_counts(&["--env=one", "--env=two"], Some("one"))]
    #[case::empty(&["--env="], Some(""))]
    #[case::at_the_end(&["migrate", "--env"], None)]
    #[case::none(&["migrate", "--environment=x", "-e"], None)]
    fn the_env_option_reads_as_in_php_laravel(#[case] arguments: &[&str], #[case] expected: Option<&str>) {
        assert_eq!(
            env_argument(arguments.iter().map(std::ffi::OsString::from)).as_deref(),
            expected
        );
    }

    #[test]
    fn the_env_option_picks_the_file_before_app_env_and_names_the_environment() {
        let dir = temp_dir("env-option");
        std::fs::write(dir.join(".env"), "LARAVEL_FROM=dotenv\nAPP_ENV=local\n").unwrap();
        std::fs::write(dir.join(".env.production"), "LARAVEL_FROM=production\n").unwrap();
        std::fs::write(dir.join(".env.staging"), "LARAVEL_FROM=staging\n").unwrap();
        let selection = |argument: &str, app_env: Option<&str>| Selection {
            argument: Some(argument.to_owned()),
            app_env: app_env.map(str::to_owned),
        };

        let staging = Env::from_process_in(&dir, &selection("staging", Some("production")));
        assert_eq!(staging.get::<String>("LARAVEL_FROM").as_deref(), Some("staging"));
        assert_eq!(staging.get::<String>("APP_ENV").as_deref(), Some("staging"));

        // Without a file for the option, `APP_ENV` picks the file, but the option still names the environment...
        let testing = Env::from_process_in(&dir, &selection("testing", Some("production")));
        assert_eq!(testing.get::<String>("LARAVEL_FROM").as_deref(), Some("production"));
        assert_eq!(testing.get::<String>("APP_ENV").as_deref(), Some("testing"));
        let bare = Env::from_process_in(&dir, &selection("testing", None));
        assert_eq!(bare.get::<String>("LARAVEL_FROM").as_deref(), Some("dotenv"));
        assert_eq!(
            bare.get::<String>("APP_ENV").as_deref(),
            Some("testing"),
            "over `.env`'s `APP_ENV`"
        );

        assert_eq!(
            dotenv_entries_in(&dir, &selection("staging", None)).unwrap(),
            [("LARAVEL_FROM".to_owned(), "staging".to_owned())]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
