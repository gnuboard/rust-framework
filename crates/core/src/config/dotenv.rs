use std::io;
use std::path::Path;

/// Parses a `.env` file's contents into its variables, as PHP Laravel does with phpdotenv.
///
/// A value may be unquoted, or in single or double quotes. Outside single quotes, `${NAME}` becomes
/// the value of the variable `NAME`, from the process's environment or else from an earlier line. A
/// `$` in any other place is an ordinary character, and so is a `${NAME}` whose variable isn't set.
/// Only double quotes have escapes: `\"`, `\\`, `\$`, `\f`, `\n`, `\r`, `\t`, and `\v`. They may
/// also hold a value of several lines. In an unquoted value, `#` starts a comment.
///
/// When the contents assign a variable more than once, the last assignment wins. A name on a line of
/// its own, without an `=`, unsets the variable.
///
/// # Errors
///
/// Returns an error for a syntax mistake. The error names the line number and the variable, but
/// never includes the line's text, which may hold secrets.
pub fn parse(contents: &str) -> Result<Vec<(String, String)>, String> {
    parse_with(contents, |name| std::env::var(name).ok())
}

fn parse_with(contents: &str, process: impl Fn(&str) -> Option<String>) -> Result<Vec<(String, String)>, String> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut vars: Vec<(String, String)> = Vec::new();

    for (number, entry) in entries(contents) {
        let (name, text) = match entry.split_once('=') {
            Some((name, text)) => (trim(name), Some(trim(text))),
            None => (entry.as_str(), None),
        };
        let Some(name) = variable_name(name) else {
            return Err(format!("line {number} is invalid"));
        };
        let Some(text) = text else {
            vars.retain(|(existing, _)| existing != name);
            continue;
        };
        let Some((mut value, references)) = unquote(text) else {
            return Err(format!("line {number} (`{name}`) is invalid"));
        };
        let defined = |name: &str| process(name).or_else(|| self::value(&vars, name).map(str::to_owned));
        // From the last to the first, as phpdotenv resolves them, so the offsets before stay right...
        for at in references.into_iter().rev() {
            if let Some(length) = reference(&value[at..])
                && let Some(found) = defined(&value[at + 2..at + length - 1])
            {
                value.replace_range(at..at + length, &found);
            }
        }

        match vars.iter_mut().find(|(existing, _)| existing == name) {
            Some((_, existing)) => *existing = value,
            None => vars.push((name.to_owned(), value)),
        }
    }

    Ok(vars)
}

/// The file's entries, each with the number of the line it starts on. An entry is one line, or the
/// lines of a value in double quotes. Comments and blank lines are left out.
fn entries(contents: &str) -> Vec<(usize, String)> {
    let mut entries: Vec<(usize, String)> = Vec::new();
    let mut open = false;

    for (index, line) in contents.replace("\r\n", "\n").split(['\n', '\r']).enumerate() {
        if open {
            let (_, entry) = entries.last_mut().expect("an entry is open");
            entry.push('\n');
            entry.push_str(line);
            open = quotes(line) == 0;
            continue;
        }
        if matches!(trim(line).as_bytes().first(), None | Some(b'#')) {
            continue;
        }
        open = opens_quotes(line);
        entries.push((index + 1, line.to_owned()));
    }

    entries
}

/// Whether the line starts a value in double quotes that a later line ends.
fn opens_quotes(line: &str) -> bool {
    line.find("=\"")
        .is_some_and(|start| !line[..start].contains('#') && quotes(line) < 2)
}

/// How many double quotes the line has, not counting escaped ones.
fn quotes(line: &str) -> usize {
    let line = line.replace(r"\\", "");
    line.match_indices('"')
        .filter(|&(at, _)| !line[..at].ends_with('\\'))
        .count()
}

/// Trims the characters that PHP's `trim` does.
fn trim(text: &str) -> &str {
    text.trim_matches([' ', '\n', '\r', '\t', '\0', '\u{b}'])
}

/// A variable's name, without a leading `export` or the quotes around it, or `None` when it isn't a
/// valid name.
fn variable_name(name: &str) -> Option<&str> {
    let name = name
        .strip_prefix("export")
        .filter(|rest| rest.starts_with(is_space))
        .map_or(name, |rest| rest.trim_start_matches(is_space));
    let name = ['"', '\'']
        .into_iter()
        .find_map(|quote| name.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(name);
    let valid = |character: char| {
        matches!(character, '_' | '.') || character.is_lowercase() || character.is_uppercase() || character.is_numeric()
    };

    (!name.is_empty() && name.chars().all(valid)).then_some(name)
}

/// ASCII whitespace, as PHP's `ctype_space` counts it.
const fn is_space(character: char) -> bool {
    matches!(character, ' ' | '\t'..='\r')
}

#[derive(Clone, Copy)]
enum State {
    Start,
    Unquoted,
    SingleQuoted,
    DoubleQuoted,
    Escape,
    /// After the value, where only whitespace or a comment may follow.
    End,
}

/// The value that the text after a variable's `=` writes, without its quotes, escapes, and comment,
/// and the offset of each `$` that may start a reference. Returns `None` for a syntax mistake.
fn unquote(text: &str) -> Option<(String, Vec<usize>)> {
    let mut value = String::with_capacity(text.len());
    let mut references = Vec::new();
    let mut state = State::Start;

    for character in text.chars() {
        // The process's environment can't hold a NUL...
        if character == '\0' {
            return None;
        }
        state = match (state, character) {
            (State::Start, '\'') => State::SingleQuoted,
            (State::Start, '"') => State::DoubleQuoted,
            (State::Start | State::Unquoted | State::End, '#') => break,
            (State::Unquoted | State::End, space) if is_space(space) => State::End,
            (State::End, _) => return None,
            (State::SingleQuoted, '\'') | (State::DoubleQuoted, '"') => State::End,
            (State::DoubleQuoted, '\\') => State::Escape,
            (State::Escape, escaped) => {
                value.push(match escaped {
                    '"' | '\\' | '$' => escaped,
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'v' => '\u{b}',
                    _ => return None,
                });
                State::DoubleQuoted
            }
            (state, character) => {
                if character == '$' && !matches!(state, State::SingleQuoted) {
                    references.push(value.len());
                }
                value.push(character);
                if matches!(state, State::Start) {
                    State::Unquoted
                } else {
                    state
                }
            }
        };
    }

    // A comment ends the loop before its state changes, and can only follow a complete value...
    (!matches!(state, State::SingleQuoted | State::DoubleQuoted | State::Escape)).then_some((value, references))
}

/// The length of the `${NAME}` that the text starts with, if it does.
fn reference(text: &str) -> Option<usize> {
    let name = text.strip_prefix("${")?.split_once('}')?.0;
    let valid = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.');

    (!name.is_empty() && name.bytes().all(valid)).then_some(name.len() + 3)
}

pub fn value<'a>(vars: &'a [(String, String)], key: &str) -> Option<&'a str> {
    vars.iter()
        .find_map(|(name, value)| (name == key).then_some(value.as_str()))
}

/// Whether the line assigns the variable `key`.
pub fn assigns(line: &str, key: &str) -> bool {
    matches!(parse(line).as_deref(), Ok([(name, _)]) if name == key)
}

pub fn read(path: &Path) -> Result<Option<Vec<(String, String)>>, String> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("`{}` can't be read: {error}", path.display())),
    };

    parse(&contents)
        .map(Some)
        .map_err(|error| format!("`{}`: {error}", path.display()))
}

/// Loads a `.env` file's variables into the process's environment, without replacing variables
/// that are already set.
///
/// # Safety
///
/// `set_var` is `unsafe` in Rust 2024 because C code on another thread may read the environment
/// without a lock. Call `export` only while no other thread can read or write the environment,
/// such as before the async runtime and the logging thread start.
pub unsafe fn export(vars: &[(String, String)]) {
    for (key, value) in vars {
        if std::env::var_os(key).is_none() {
            // SAFETY: the caller guarantees no other thread reads or writes the environment...
            unsafe { std::env::set_var(key, value) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_assignment_wins() {
        let vars = parse("\u{feff}APP_NAME=Laravel\nexport APP_KEY=one\n  APP_KEY = two\n# APP_KEY=three\n").unwrap();

        assert_eq!(value(&vars, "APP_NAME"), Some("Laravel"));
        assert_eq!(value(&vars, "APP_KEY"), Some("two"));
        assert_eq!(vars.len(), 2);

        assert_eq!(parse("APP_KEY=one\nAPP_KEY\n").unwrap(), []);
    }

    /// The expected values are what phpdotenv 5.8.1 reads.
    #[rstest::rstest]
    #[case::a_dollar_before_text(r#"A="pa$sword1""#, "pa$sword1")]
    #[case::a_dollar_at_the_end(r#"A="abc$""#, "abc$")]
    #[case::an_unquoted_dollar("A=pa$sword$", "pa$sword$")]
    #[case::a_reference(r#"A="${NAME} Support""#, "Acme Support")]
    #[case::an_unquoted_reference("A=${NAME}-${NAME}", "Acme-Acme")]
    #[case::a_reference_to_the_process(r#"A="${HOME_DIR}/x""#, "/home/acme/x")]
    #[case::an_unset_reference(r#"A="${MISSING}""#, "${MISSING}")]
    #[case::an_invalid_reference(r#"A="${NA-ME}${""#, "${NA-ME}${")]
    #[case::an_escaped_reference(r#"A="\${NAME}""#, "${NAME}")]
    #[case::a_reference_in_single_quotes(r"A='${NAME} \n'", r"${NAME} \n")]
    #[case::a_reference_that_a_reference_completes("A=$${OPEN}", "Acme")]
    #[case::escapes(r#"A="a\n\t\"\\b""#, "a\n\t\"\\b")]
    #[case::an_unquoted_backslash(r"A=a\nb\c", r"a\nb\c")]
    #[case::several_lines("A=\"one\ntwo=\\\"2\\\"\nthree\" # end", "one\ntwo=\"2\"\nthree")]
    #[case::a_comment("A=one # two", "one")]
    #[case::a_comment_without_a_space("A=one#two", "one")]
    #[case::a_quoted_hash(r#"A="one # two" # three"#, "one # two")]
    #[case::an_empty_value("A=", "")]
    #[case::an_equals_sign("A=base64:abc==", "base64:abc==")]
    #[case::a_quoted_name("'A'=one", "one")]
    fn values_read_as_they_do_in_php(#[case] line: &str, #[case] expected: &str) {
        let contents = format!("NAME=Acme\nOPEN='{{NAME}}'\n{line}\n");
        let process = |name: &str| (name == "HOME_DIR").then(|| "/home/acme".to_owned());
        let vars = parse_with(&contents, process).unwrap();

        assert_eq!(value(&vars, "A"), Some(expected));
    }

    #[rstest::rstest]
    #[case::text_after_quotes(r#"A="one" two"#)]
    #[case::text_after_a_space("A=one two")]
    #[case::an_unknown_escape(r#"A="\d""#)]
    #[case::an_unfinished_value("A='one")]
    #[case::no_name("=one")]
    #[case::a_nul("A=one\0two")]
    fn mistakes_in_php_are_mistakes_here(#[case] line: &str) {
        assert!(parse(line).is_err());
    }

    #[test]
    fn the_process_environment_takes_precedence_in_references() {
        let process = |name: &str| (name == "NAME").then(|| "Server".to_owned());
        let vars = parse_with("NAME=Acme\nA=${NAME}\n", process).unwrap();

        assert_eq!(value(&vars, "A"), Some("Server"));
    }

    /// PHP applications that write `.env` files quote a value after escaping `\`, `"`, and `${`.
    #[test]
    fn values_written_by_php_read_back_unchanged() {
        for written in [
            "",
            "pa$sword1",
            "abc$",
            "$",
            "$$",
            "${APP_KEY}",
            "$${APP_KEY}",
            "a${",
            r"\",
            r"\\${A}",
            r"\$",
            "\"quoted\"",
            "'",
            "#1 # 2",
            " a b ",
            "a=b",
            r"C:\new\table",
            "비밀번호$",
            "}{$",
            "!@#$%^&*()",
        ] {
            let escaped = written.replace('\\', r"\\").replace('"', "\\\"").replace("${", r"\${");
            let contents = format!("APP_KEY=secret\nA=secret\nDB_PASSWORD=\"{escaped}\"\nLAST=1\n");
            let vars = parse(&contents).unwrap();

            assert_eq!(value(&vars, "DB_PASSWORD"), Some(written), "{contents}");
            assert_eq!(value(&vars, "LAST"), Some("1"), "{contents}");
        }
    }

    #[test]
    fn lines_assign_variables_however_theyre_written() {
        for line in [
            "APP_KEY=",
            "export APP_KEY=base64:x",
            "APP_KEY = \"x\"",
            "\u{feff}APP_KEY=x",
        ] {
            assert!(assigns(line, "APP_KEY"), "{line}");
        }
        for line in ["# APP_KEY=x", "APP_KEYS=x", "APP_NAME=APP_KEY", ""] {
            assert!(!assigns(line, "APP_KEY"), "{line}");
        }
    }

    #[test]
    fn mistakes_name_the_line_and_variable_without_the_values() {
        for (contents, expected) in [
            (
                "APP_NAME=Laravel\nMAIL_PASSWORD=hunter2 secret\nAPP_KEY=base64:secret\n",
                "line 2 (`MAIL_PASSWORD`) is invalid",
            ),
            (
                "APP_NAME=Laravel\n\nexport APP_KEY=\"base64:secret\nDB_PASSWORD=secret\n",
                "line 3 (`APP_KEY`) is invalid",
            ),
        ] {
            let message = parse(contents).unwrap_err();

            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("secret"), "{message}");
        }
    }

    #[test]
    fn malformed_assignments_do_not_print_the_line_as_a_variable_name() {
        for line in ["MAIL_PASSWORD sesame", "MAIL_PASSWORD sesame=tail"] {
            assert_eq!(parse(line).unwrap_err(), "line 1 is invalid");
        }
    }

    #[test]
    fn missing_files_are_fine() {
        assert!(matches!(read(Path::new("/nonexistent/.env")), Ok(None)));
    }
}
