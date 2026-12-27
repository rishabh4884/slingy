//! Compare a verified wheel's ordinary requirements with a single approved
//! selection. Only a single named extra can make a requirement inactive.
use crate::inspection::runtime::{matches_wheel_constraint, valid_wheel_constraint};
use crate::native::key;
use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequirementIssue {
    Unsupported,
    Python,
    Missing,
    Version,
}

/// Private evidence for a single archive. Never print names or values from
/// METADATA, which can contain local paths, credentials or private sources.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct WheelRequirements {
    python: Option<String>,
    distributions: Vec<(String, Option<String>)>,
    extra_only: usize,
}

impl fmt::Debug for WheelRequirements {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Wheel requirements [private]")
    }
}

fn field(value: &str) -> Result<&str, RequirementIssue> {
    if value.len() > 256 || !value.is_ascii() {
        return Err(RequirementIssue::Unsupported);
    }
    Ok(value.trim_matches([' ', '\t']))
}

fn constraint(value: &str) -> Result<String, RequirementIssue> {
    if !valid_wheel_constraint(value) {
        return Err(RequirementIssue::Unsupported);
    }
    Ok(value.to_owned())
}

fn identifier(name: &str) -> bool {
    name.len() <= 128
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.ends_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

// A positive equality with one nonempty literal is false for every base
// install. No negation, escaping, trailing condition or environment query.
fn named_extra(marker: &str) -> bool {
    let Some((key, value)) = marker.split_once("==") else {
        return false;
    };
    if key.trim_matches([' ', '\t']) != "extra" {
        return false;
    }
    let value = value.trim_matches([' ', '\t']);
    ['\'', '"'].into_iter().any(|quote| {
        value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
            .is_some_and(identifier)
    })
}

impl WheelRequirements {
    /// Accept one explicit numeric interpreter constraint. The caller must
    /// discard the entire result on any unsupported field.
    pub fn set_python(&mut self, value: &str) -> Result<(), RequirementIssue> {
        if self.python.is_some() {
            return Err(RequirementIssue::Unsupported);
        }
        self.python = Some(constraint(field(value)?)?);
        Ok(())
    }

    /// A bare name or a name with stable numeric comparisons. Validate the
    /// complete declaration even when only an optional extra needs it.
    pub fn add_distribution(&mut self, value: &str) -> Result<(), RequirementIssue> {
        if self.distributions.len() + self.extra_only >= 128 {
            return Err(RequirementIssue::Unsupported);
        }
        let value = field(value)?;
        let (value, optional) = match value.split_once(';') {
            Some((spec, marker)) if named_extra(marker) => (spec, true),
            Some(_) => return Err(RequirementIssue::Unsupported),
            None => (value, false),
        };
        let end = value
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
            .count();
        let (name, tail) = value.split_at(end);
        if !identifier(name) {
            return Err(RequirementIssue::Unsupported);
        }
        let tail = tail.trim_matches([' ', '\t']);
        let spec = if tail.is_empty() {
            None
        } else {
            let spec = tail
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .unwrap_or(tail);
            Some(constraint(spec)?)
        };
        if optional {
            self.extra_only += 1;
        } else {
            self.distributions.push((key(name, true), spec));
        }
        Ok(())
    }

    /// Only for selections with no extras enabled. Supply the measured Python
    /// release and each build linked from this wheel. Return the count of
    /// inactive requirements after checking every unconditional declaration.
    pub fn check_base<'a>(
        &self,
        python: &str,
        dependencies: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<usize, RequirementIssue> {
        use RequirementIssue::*;
        if let Some(spec) = &self.python
            && !matches_wheel_constraint(spec, python).ok_or(Unsupported)?
        {
            return Err(Python);
        }
        let mut locked = BTreeMap::new();
        for (name, version) in dependencies {
            if locked.insert(key(name, true), version).is_some() {
                return Err(Unsupported);
            }
        }
        for (name, spec) in &self.distributions {
            let actual = locked.get(name).ok_or(Missing)?;
            if let Some(spec) = spec
                && !matches_wheel_constraint(spec, actual).ok_or(Unsupported)?
            {
                return Err(Version);
            }
        }
        Ok(self.extra_only)
    }
}

#[cfg(test)]
mod tests {
    use super::{RequirementIssue::*, WheelRequirements};

    #[test]
    fn a_repeated_name_must_meet_every_constraint_on_the_verified_release() {
        let mut fields = WheelRequirements::default();
        fields.set_python(">=3.9,<4").unwrap();
        fields
            .add_distribution("Canary.Widget (>=1.1, <2)")
            .unwrap();
        fields.add_distribution("canary_widget==1.2.*").unwrap();
        fields.add_distribution("data").unwrap();
        let check = |python, version| {
            fields.check_base(python, [("canary--widget", version), ("data", "4")])
        };
        assert_eq!(check("3.10.1", "1.2"), Ok(0));
        assert_eq!(check("3.8.9", "1.2"), Err(Python));
        assert_eq!(check("3.10.1", "1.1"), Err(Version));
        assert_eq!(check("3.10.1", "1.2rc1"), Err(Unsupported));
        assert_eq!(
            fields.check_base("3.10.1", [("canary-widget", "1.2")]),
            Err(Missing)
        );
        assert!(!format!("{fields:?}").contains("canary"));
        assert_eq!(fields.set_python(">=3.9"), Err(Unsupported));
    }

    #[test]
    fn dormant_extras_still_count_and_cannot_hide_a_required_dependency() {
        let mut fields = WheelRequirements::default();
        fields
            .add_distribution("data (>=3) ; extra == 'io'")
            .unwrap();
        fields.add_distribution("data>=1").unwrap();
        assert_eq!(fields.check_base("3.11.4", []), Err(Missing));
        assert_eq!(fields.check_base("3.11.4", [("data", "1")]), Ok(1));
        for _ in 2..128 {
            fields.add_distribution("other;extra==\"xyz-a\"").unwrap();
        }
        assert_eq!(
            fields.add_distribution("other;extra=='a'"),
            Err(Unsupported)
        );
        assert_eq!(fields.check_base("3.11.4", [("data", "1")]), Ok(127));
    }

    #[test]
    fn unsupported_requirement_forms_cannot_become_unconditional_or_unbounded() {
        for value in [
            "",
            "pkg.",
            "_pkg",
            "π",
            "pkg 1.0",
            "pkg ()",
            "pkg >=3)",
            "pkg[extra]",
            "pkg @ file:///private",
            "pkg; extra == ''",
            "pkg; extra != 'dev'",
            "pkg; extra == 'dev' or extra == 'docs'",
            "pkg; extra == 'dev' or python_version > '3'",
            "pkg; extra == 'dev'; extra == 'dev'",
            "pkg; extra == 'dev\"",
            "pkg >=oops; extra == 'dev'",
            "pkg @ https://example.invalid; extra == 'dev'",
            "pkg\n",
            "pkg >=1,!=1.2",
            "pkg (>=1) ; os_name=='posix'",
            &"a".repeat(129),
            &format!("pkg{}>=1", " ".repeat(256)),
        ] {
            assert_eq!(
                WheelRequirements::default().add_distribution(value),
                Err(Unsupported),
                "{value}"
            );
        }
        let mut fields = WheelRequirements::default();
        for _ in 0..128 {
            fields.add_distribution("a").unwrap();
        }
        assert_eq!(fields.add_distribution("a"), Err(Unsupported));
    }
}
