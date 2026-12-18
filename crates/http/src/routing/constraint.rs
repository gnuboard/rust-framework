//! Which values a route's parameters accept, so a path whose values don't fit is left to the next
//! route that matches it.

use percent_encoding::percent_decode_str;
use regex::Regex;

use super::domain::Domain;
use super::pattern::Segment;

/// A pattern that a route, or a group of routes, gives a parameter by name.
#[derive(Clone, Debug)]
pub(crate) struct Constraint {
    parameter: String,
    pattern: String,
    /// Whether a group set it. A group's constraint is for the routes that have the parameter, so
    /// the others may leave it unused.
    inherited: bool,
}

/// The constraints of a route or a group, at most one for each parameter.
#[derive(Clone, Debug, Default)]
pub(crate) struct Constraints(Vec<Constraint>);

impl Constraints {
    /// Constrain a parameter, in place of its earlier constraint.
    pub(crate) fn set(&mut self, parameter: &str, pattern: String) {
        self.0.retain(|constraint| constraint.parameter != parameter);
        self.0.push(Constraint {
            parameter: parameter.to_owned(),
            pattern,
            inherited: false,
        });
    }

    /// The constraints as the routes of the group get them.
    pub(crate) fn inherited(&self) -> Self {
        Self(
            self.0
                .iter()
                .map(|constraint| Constraint {
                    inherited: true,
                    ..constraint.clone()
                })
                .collect(),
        )
    }

    /// The parameter and pattern of each constraint on one of `parameters`, as the route applies
    /// them: a group's constraint on a parameter the route lacks is left out.
    pub(super) fn on(&self, parameters: &[&str]) -> Vec<(String, String)> {
        self.0
            .iter()
            .filter(|constraint| parameters.contains(&constraint.parameter.as_str()))
            .map(|constraint| (constraint.parameter.clone(), constraint.pattern.clone()))
            .collect()
    }

    fn pattern_of(&self, parameter: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|constraint| constraint.parameter == parameter)
            .map(|constraint| constraint.pattern.as_str())
    }

    /// Why the constraints don't fit a route with these parameters, if they don't.
    pub(super) fn problems(&self, parameters: &[&str]) -> Vec<String> {
        self.0
            .iter()
            .filter_map(|constraint| {
                let Constraint { parameter, pattern, .. } = constraint;
                if !constraint.inherited && !parameters.contains(&parameter.as_str()) {
                    return Some(format!("there's no parameter `{parameter}` to constrain"));
                }
                let error = whole(pattern).err()?;

                Some(format!(
                    "the constraint `{pattern}` of `{parameter}` is invalid: {error}"
                ))
            })
            .collect()
    }
}

/// The pattern of one of a resource's or route's conventional constraints.
pub(super) fn any_of<V: AsRef<str>>(values: impl IntoIterator<Item = V>) -> String {
    values
        .into_iter()
        .map(|value| regex::escape(value.as_ref()))
        .collect::<Vec<_>>()
        .join("|")
}

/// A pattern that has to match the whole value, and whose `.` matches any character, as Laravel
/// compiles a route's patterns.
fn whole(pattern: &str) -> Result<Regex, regex::Error> {
    // Compiled alone first, so a pattern such as `a)(b` can't close the group around it...
    Regex::new(pattern)?;

    Regex::new(&format!(r"(?s)\A(?:{pattern})\z"))
}

/// The values that one of a route's paths accepts for its parameters.
#[derive(Debug)]
pub(super) struct Accepted {
    /// The path's parameters, in order.
    path: Vec<Parameter>,
    /// The constrained parameters of the domain.
    domain: Vec<(String, Regex)>,
}

#[derive(Debug)]
struct Parameter {
    name: String,
    wildcard: bool,
    constraint: Option<Regex>,
}

impl Accepted {
    /// What the route accepts at `path`, one of the paths it matches. The caller has checked the
    /// constraints with [`Constraints::problems`].
    pub(super) fn new(path: &str, domain: Option<&Domain>, constraints: &Constraints) -> Self {
        let constraint = |name: &str| {
            let pattern = constraints.pattern_of(name)?;
            Some(whole(pattern).expect("the constraints are checked before they're used"))
        };

        Self {
            path: path
                .split('/')
                .filter_map(|segment| {
                    let placeholder = Segment::parse(segment).placeholder?;
                    Some(Parameter {
                        name: placeholder.name.to_owned(),
                        wildcard: placeholder.wildcard,
                        constraint: constraint(placeholder.name),
                    })
                })
                .collect(),
            domain: domain
                .into_iter()
                .flat_map(Domain::parameters)
                .filter_map(|name| Some((name.to_owned(), constraint(name)?)))
                .collect(),
        }
    }

    /// Whether the route turns down some of the requests that its path matches.
    pub(super) fn is_constrained(&self) -> bool {
        !self.domain.is_empty() || self.path.iter().any(|parameter| parameter.constraint.is_some())
    }

    /// Whether the two accept the same values for the same parameters.
    pub(super) fn is_same(&self, other: &Self) -> bool {
        fn pattern(constraint: &Regex) -> &str {
            constraint.as_str()
        }
        let path = |accepted: &Self| -> Vec<_> {
            accepted
                .path
                .iter()
                .map(|parameter| {
                    parameter
                        .constraint
                        .as_ref()
                        .map(|constraint| pattern(constraint).to_owned())
                })
                .collect()
        };
        let domain = |accepted: &Self| -> Vec<_> {
            accepted
                .domain
                .iter()
                .map(|(name, constraint)| (name.clone(), pattern(constraint).to_owned()))
                .collect()
        };

        path(self) == path(other) && domain(self) == domain(other)
    }

    /// Whether the route accepts the values of a request's path, in order and still
    /// percent-encoded, and of its domain.
    ///
    /// A parameter holds one segment, so a value with an encoded `/` fits only a wildcard or a
    /// constraint that matches the `/`. PHP Laravel decodes the path before it matches the path, so
    /// there too no other parameter receives a `/`.
    pub(super) fn accepts<'v>(&self, path: impl Iterator<Item = &'v str>, domain: &[(String, String)]) -> bool {
        self.path
            .iter()
            .zip(path)
            .all(|(parameter, value)| match &parameter.constraint {
                Some(constraint) => percent_decode_str(value)
                    .decode_utf8()
                    .is_ok_and(|value| constraint.is_match(&value)),
                None => parameter.wildcard || !has_encoded_slash(value),
            })
            && self.domain.iter().all(|(name, constraint)| {
                domain
                    .iter()
                    .any(|(parameter, value)| parameter == name && constraint.is_match(value))
            })
    }

    /// The values of the path, each with the name of the route's parameter that holds it.
    pub(super) fn named<'v>(&self, path: impl Iterator<Item = &'v str>) -> Vec<(String, String)> {
        self.path
            .iter()
            .zip(path)
            .map(|(parameter, value)| (parameter.name.clone(), value.to_owned()))
            .collect()
    }
}

fn has_encoded_slash(value: &str) -> bool {
    value
        .as_bytes()
        .windows(3)
        .any(|bytes| bytes.eq_ignore_ascii_case(b"%2f"))
}
