//! PHP's PCRE patterns, as Laravel's `regex:/…/flags` rule writes them, translated into Rust regexes.

use std::fmt::Write as _;

/// The error from [`php_regex`] for a pattern that isn't a PHP pattern, or that Rust's regex engine can't run.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PhpRegexError {
    /// The pattern doesn't start with a delimiter, such as `/` or `#`, or doesn't end with the
    /// matching one.
    #[error("the pattern must be enclosed in delimiters, such as `/[a-z]+/i`")]
    Delimiter,
    /// The pattern has a modifier after its closing delimiter that has no Rust equivalent.
    #[error("the `{0}` modifier isn't supported")]
    Modifier(char),
    /// The pattern uses PCRE syntax that Rust's regex engine doesn't support, such as lookaround or
    /// a backreference. The text names the syntax.
    #[error("{0} aren't supported, because Rust's regex engine doesn't support them")]
    Unsupported(&'static str),
    /// The translated pattern isn't a valid Rust regex.
    #[error(transparent)]
    Regex(#[from] regex::Error),
}

/// Compiles a PHP regular expression, written with delimiters and modifiers as Laravel's `regex`
/// rule takes it, such as `/^[a-z]+$/i`, into a Rust [`Regex`](regex::Regex) that matches the
/// same text.
///
/// A leading `regex:` or `not_regex:`, as in a Laravel rule string, is ignored. The translation
/// keeps PHP's behavior where the two engines differ:
///
/// - The modifiers `i`, `m`, `s`, `x`, and `U` become Rust flags, `A` anchors the pattern at the
///   start, `D` makes `$` match only at the very end, and `S` and `X` are ignored. Without `u`,
///   `\d`, `\w`, `\s`, and `\b` match ASCII only, as in PHP; with `u`, they match Unicode. Any other
///   modifier is an error.
/// - Without the `m` modifier, `$` and `\Z` also match before a newline at the end of the text,
///   as in PHP, where Rust's `$` matches only at the end.
/// - `\e` is the escape character, and `\/` or another escaped delimiter is the delimiter itself.
/// - Lookahead, lookbehind, backreferences, atomic groups, possessive quantifiers, recursion,
///   conditionals, `\K`, `\G`, `\Q…\E`, `\R`, `\X`, `\h`, `\v`, and octal escapes are errors that
///   name the syntax, because Rust's regex engine doesn't support them.
///
/// # Errors
///
/// Returns a [`PhpRegexError`] when the pattern has no delimiters, has an unsupported modifier,
/// uses unsupported syntax, or isn't a valid regex once translated.
///
/// ```
/// use laravel::validation::{PhpRegexError, php_regex};
///
/// let code = php_regex("/^[A-Z]{3}-\\d{4}$/")?;
/// assert!(code.is_match("ABC-1234"));
/// assert!(code.is_match("ABC-1234\n"), "PHP's `$` matches before a final newline");
/// assert!(!code.is_match("ABC-١٢٣٤"), "without `u`, `\\d` is ASCII");
///
/// assert!(matches!(php_regex("/(?<=@)\\w+/"), Err(PhpRegexError::Unsupported(_))));
/// # Ok::<(), PhpRegexError>(())
/// ```
pub fn php_regex(pattern: &str) -> Result<regex::Regex, PhpRegexError> {
    Ok(regex::Regex::new(&translate(pattern)?)?)
}

/// The Rust regex syntax for a PHP pattern.
fn translate(pattern: &str) -> Result<String, PhpRegexError> {
    let pattern = pattern
        .strip_prefix("regex:")
        .or_else(|| pattern.strip_prefix("not_regex:"))
        .unwrap_or(pattern)
        .trim_start();
    let (body, modifiers, delimiter) = split(pattern)?;

    let mut flags = Flags::default();
    for modifier in modifiers.chars() {
        match modifier {
            'i' | 'm' | 's' | 'x' | 'U' => flags.inline.push(modifier),
            'u' => flags.unicode = true,
            'D' => flags.dollar_end_only = true,
            'A' => flags.anchored = true,
            'S' | 'X' | ' ' | '\n' | '\r' => {}
            other => return Err(PhpRegexError::Modifier(other)),
        }
    }
    flags.multiline = flags.inline.contains('m');

    let body = Body::new(body, delimiter, &flags).translate()?;
    let mut translated = String::new();
    if !flags.inline.is_empty() {
        let _ = write!(translated, "(?{})", flags.inline);
    }
    if flags.anchored {
        let _ = write!(translated, r"\A(?:{body})");
    } else {
        translated.push_str(&body);
    }

    Ok(translated)
}

#[derive(Default)]
struct Flags {
    inline: String,
    unicode: bool,
    multiline: bool,
    dollar_end_only: bool,
    anchored: bool,
}

/// The pattern between its delimiters, the modifiers after them, and the closing delimiter.
fn split(pattern: &str) -> Result<(&str, &str, char), PhpRegexError> {
    let mut characters = pattern.char_indices();
    let (_, opening) = characters.next().ok_or(PhpRegexError::Delimiter)?;
    if opening.is_alphanumeric() || opening == '\\' || opening.is_whitespace() {
        return Err(PhpRegexError::Delimiter);
    }
    let closing = match opening {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '<' => '>',
        other => other,
    };

    let start = opening.len_utf8();
    let mut depth = 0_usize;
    let mut escaped = false;
    for (index, character) in characters {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == closing && depth == 0 {
            return Ok((&pattern[start..index], &pattern[index + closing.len_utf8()..], closing));
        } else if character == closing {
            depth -= 1;
        } else if character == opening && opening != closing {
            depth += 1;
        }
    }

    Err(PhpRegexError::Delimiter)
}

struct Body<'a> {
    characters: Vec<char>,
    delimiter: char,
    flags: &'a Flags,
    position: usize,
    output: String,
    in_class: bool,
    /// Whether the last thing written was a quantifier, so a `+` after it makes the quantifier possessive.
    after_quantifier: bool,
}

impl<'a> Body<'a> {
    fn new(body: &str, delimiter: char, flags: &'a Flags) -> Self {
        Self {
            characters: body.chars().collect(),
            delimiter,
            flags,
            position: 0,
            output: String::with_capacity(body.len()),
            in_class: false,
            after_quantifier: false,
        }
    }

    fn peek(&self, offset: usize) -> Option<char> {
        self.characters.get(self.position + offset).copied()
    }

    fn rest_starts_with(&self, text: &str) -> bool {
        text.chars()
            .enumerate()
            .all(|(offset, expected)| self.peek(offset) == Some(expected))
    }

    fn translate(mut self) -> Result<String, PhpRegexError> {
        while let Some(character) = self.peek(0) {
            let quantifier = self.after_quantifier;
            self.after_quantifier = false;
            match character {
                '\\' => self.escape()?,
                '[' if !self.in_class => self.open_class(),
                ']' if self.in_class => {
                    self.in_class = false;
                    self.output.push(']');
                    self.position += 1;
                }
                _ if self.in_class => {
                    self.literal_in_class(character);
                    self.position += 1;
                }
                '(' if self.peek(1) == Some('?') => self.group()?,
                '$' => {
                    self.output.push_str(self.end_of_text());
                    self.position += 1;
                }
                '+' if quantifier => return Err(PhpRegexError::Unsupported("possessive quantifiers")),
                '*' | '+' => {
                    self.output.push(character);
                    self.position += 1;
                    self.after_quantifier = true;
                }
                '?' => {
                    self.output.push('?');
                    self.position += 1;
                    // `+?` is lazy, while `?` after another symbol is a quantifier itself...
                    self.after_quantifier = !quantifier;
                }
                '{' => self.braces(),
                '}' => {
                    self.output.push_str(r"\}");
                    self.position += 1;
                }
                _ => {
                    self.output.push(character);
                    self.position += 1;
                }
            }
        }

        Ok(self.output)
    }

    /// Where `$` and `\Z` match.
    fn end_of_text(&self) -> &'static str {
        if self.flags.multiline {
            "$"
        } else if self.flags.dollar_end_only {
            r"\z"
        } else {
            r"(?:\n?\z)"
        }
    }

    fn open_class(&mut self) {
        self.in_class = true;
        self.output.push('[');
        self.position += 1;
        if self.peek(0) == Some('^') {
            self.output.push('^');
            self.position += 1;
        }
        // A `]` first in a class is a literal...
        if self.peek(0) == Some(']') {
            self.output.push_str(r"\]");
            self.position += 1;
        }
    }

    /// A character in a class that Rust would read as class syntax, where PCRE reads a literal.
    fn literal_in_class(&mut self, character: char) {
        match character {
            '[' if self.peek(1) != Some(':') => self.output.push_str(r"\["),
            '&' | '~' if self.peek(1) == Some(character) => {
                self.output.push('\\');
                self.output.push(character);
            }
            _ => self.output.push(character),
        }
    }

    /// A counted quantifier such as `{2,5}`, or a literal `{`, which PCRE allows and Rust doesn't.
    fn braces(&mut self) {
        let rest: String = self.characters[self.position..].iter().collect();
        let counted = rest.find('}').filter(|end| {
            let inside = &rest[1..*end];
            let (min, max) = inside.split_once(',').unwrap_or((inside, ""));
            !min.is_empty()
                && min.bytes().all(|byte| byte.is_ascii_digit())
                && max.bytes().all(|byte| byte.is_ascii_digit())
        });
        match counted {
            Some(end) => {
                self.output.push_str(&rest[..=end]);
                self.position += rest[..=end].chars().count();
                self.after_quantifier = true;
            }
            None => {
                self.output.push_str(r"\{");
                self.position += 1;
            }
        }
    }

    fn group(&mut self) -> Result<(), PhpRegexError> {
        let unsupported = [
            ("(?=", "lookaheads"),
            ("(?!", "lookaheads"),
            ("(?<=", "lookbehinds"),
            ("(?<!", "lookbehinds"),
            ("(?>", "atomic groups"),
            ("(?|", "branch resets"),
            ("(?(", "conditionals"),
            ("(?R", "recursive patterns"),
            ("(?&", "subroutine calls"),
            ("(?P>", "subroutine calls"),
            ("(?P=", "backreferences"),
            ("(?+", "subroutine calls"),
            ("(?-1", "subroutine calls"),
        ];
        if let Some((_, name)) = unsupported.iter().find(|(prefix, _)| self.rest_starts_with(prefix)) {
            return Err(PhpRegexError::Unsupported(name));
        }
        if self.peek(2).is_some_and(|character| character.is_ascii_digit()) {
            return Err(PhpRegexError::Unsupported("subroutine calls"));
        }
        if self.rest_starts_with("(?#") {
            // A comment, which Rust doesn't have, runs to the next `)`...
            while let Some(character) = self.peek(0) {
                self.position += 1;
                if character == ')' {
                    break;
                }
            }
            return Ok(());
        }
        if self.rest_starts_with("(?'") {
            // A name in quotes, which Rust writes in angle brackets...
            self.output.push_str("(?P<");
            self.position += 3;
            while let Some(character) = self.peek(0) {
                self.position += 1;
                if character == '\'' {
                    break;
                }
                self.output.push(character);
            }
            self.output.push('>');
            return Ok(());
        }

        self.output.push_str("(?");
        self.position += 2;
        Ok(())
    }

    fn escape(&mut self) -> Result<(), PhpRegexError> {
        let Some(next) = self.peek(1) else {
            self.output.push('\\');
            self.position += 1;
            return Ok(());
        };
        self.position += 2;
        let ascii = !self.flags.unicode;
        let class = self.in_class;
        let replacement: Option<&str> = match next {
            '1'..='9' if !class => return Err(PhpRegexError::Unsupported("backreferences")),
            '0'..='7' => return Err(PhpRegexError::Unsupported("octal escapes")),
            'k' | 'g' => return Err(PhpRegexError::Unsupported("backreferences")),
            'K' => return Err(PhpRegexError::Unsupported(r"`\K` resets")),
            'G' => return Err(PhpRegexError::Unsupported(r"`\G` anchors")),
            'Q' | 'E' => return Err(PhpRegexError::Unsupported(r"`\Q…\E` quotes")),
            'R' => return Err(PhpRegexError::Unsupported(r"`\R` newline sequences")),
            'X' => return Err(PhpRegexError::Unsupported(r"`\X` grapheme clusters")),
            'C' => return Err(PhpRegexError::Unsupported(r"`\C` single bytes")),
            'h' | 'H' => return Err(PhpRegexError::Unsupported(r"`\h` horizontal space classes")),
            'v' | 'V' => return Err(PhpRegexError::Unsupported(r"`\v` vertical space classes")),
            'e' => Some(r"\x1B"),
            'Z' if !class => Some(if self.flags.multiline || !self.flags.dollar_end_only {
                r"(?:\n?\z)"
            } else {
                r"\z"
            }),
            'd' if ascii => Some(if class { "0-9" } else { "[0-9]" }),
            'w' if ascii => Some(if class { "0-9A-Za-z_" } else { "[0-9A-Za-z_]" }),
            's' if ascii => Some(if class {
                r"\t\n\x0B\x0C\r "
            } else {
                r"[\t\n\x0B\x0C\r ]"
            }),
            // Rust reads a class inside a class as a union, so these work in both places...
            'D' if ascii => Some("[^0-9]"),
            'W' if ascii => Some("[^0-9A-Za-z_]"),
            'S' if ascii => Some(r"[^\t\n\x0B\x0C\r ]"),
            'b' if ascii && !class => Some(r"(?-u:\b)"),
            'B' if ascii && !class => Some(r"(?-u:\B)"),
            _ => None,
        };

        match replacement {
            Some(replacement) => self.output.push_str(replacement),
            None if next == self.delimiter && !regex_syntax_meta(next) => self.output.push(next),
            None => {
                self.output.push('\\');
                self.output.push(next);
            }
        }
        Ok(())
    }
}

/// Whether Rust's regex syntax gives the character a meaning, so it stays escaped.
fn regex_syntax_meta(character: char) -> bool {
    regex::escape(&character.to_string()).len() > character.len_utf8()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, text: &str) -> bool {
        php_regex(pattern)
            .unwrap_or_else(|error| panic!("{pattern}: {error}"))
            .is_match(text)
    }

    #[test]
    fn delimiters_and_modifiers_translate() {
        assert_eq!(translate("/^a$/").unwrap(), r"^a(?:\n?\z)");
        assert_eq!(translate("#^a$#im").unwrap(), "(?im)^a$");
        assert_eq!(translate("~a$~D").unwrap(), r"a\z");
        assert_eq!(translate("{a{2}}A").unwrap(), r"\A(?:a{2})");
        assert_eq!(translate("regex:/a\\/b/").unwrap(), "a/b");
        assert_eq!(translate("/a\\.b/").unwrap(), r"a\.b");

        assert!(matches!(translate("abc"), Err(PhpRegexError::Delimiter)));
        assert!(matches!(translate("/abc"), Err(PhpRegexError::Delimiter)));
        assert!(matches!(translate("/abc/e"), Err(PhpRegexError::Modifier('e'))));
    }

    #[test]
    fn matching_follows_php() {
        assert!(matches("/^[a-z]+$/", "abc\n"));
        assert!(!matches("/^[a-z]+$/D", "abc\n"));
        assert!(!matches("/^[a-z]+$/", "abc\nd"));
        assert!(matches("/^abc$/m", "x\nabc\ny"));
        assert!(matches("/^ABC$/i", "abc"));
        assert!(matches("/^\\d+$/", "123"));
        assert!(!matches("/^\\d+$/", "١٢٣"));
        assert!(matches("/^\\d+$/u", "١٢٣"));
        assert!(matches("/^[\\w-]+$/", "a_b-c"));
        assert!(!matches("/^\\w+$/", "café"));
        assert!(matches("/^\\w+$/u", "café"));
        assert!(matches("/^a{,2}$/", "a{,2}"), "a brace that isn't a count is literal");
        assert!(matches("/^[]a]+$/", "]a"));
        assert!(matches("/^(?'year'\\d{4})$/", "2026"));
        assert!(matches("/^a(?# a comment)b$/", "ab"));
        assert!(matches("/^a+?$/", "aa"));
        assert!(matches("/^\\e$/", "\u{1b}"));
    }

    #[test]
    fn unsupported_syntax_is_named() {
        for (pattern, name) in [
            ("/(?=a)/", "lookaheads"),
            ("/(?<!a)b/", "lookbehinds"),
            ("/(a)\\1/", "backreferences"),
            ("/(?<n>a)\\k<n>/", "backreferences"),
            ("/(?>a)/", "atomic groups"),
            ("/a++/", "possessive quantifiers"),
            ("/a{2}+/", "possessive quantifiers"),
            ("/(a|(?R))/", "recursive patterns"),
            ("/a\\Kb/", r"`\K` resets"),
        ] {
            match translate(pattern) {
                Err(PhpRegexError::Unsupported(found)) => assert_eq!(found, name, "{pattern}"),
                other => panic!("{pattern}: {other:?}"),
            }
        }
    }
}
