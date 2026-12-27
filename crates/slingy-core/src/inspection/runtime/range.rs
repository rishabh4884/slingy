//! Numeric stable Python releases only. An intersection describes compatible
//! version numbers, without assuming any such interpreter exists.
type Version = [u32; 3];

#[derive(Clone, Copy, Debug)]
pub(super) struct Range {
    start: Version,
    // Exclusive. None means no upper bound.
    end: Option<Version>,
}

impl Range {
    const ALL: Self = Self {
        start: [0; 3],
        end: None,
    };

    pub(super) fn intersection(self, other: Self) -> Self {
        let end = match (self.end, other.end) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        Self {
            start: self.start.max(other.start),
            end,
        }
    }

    pub(super) fn is_empty(self) -> bool {
        self.end.is_some_and(|end| end <= self.start)
    }

    pub(super) fn contains_release(self, actual: &str) -> Option<bool> {
        let (version, _) = release(actual)?;
        Some(self.start <= version && self.end.is_none_or(|end| version < end))
    }
}

/// Unsupported syntax yields None, even if earlier clauses already conflict.
pub(super) fn parse(value: &str) -> Option<Range> {
    let standalone = !value.contains(',');
    value.split(',').try_fold(Range::ALL, |range, part| {
        Some(range.intersection(clause(part.trim(), standalone)?))
    })
}

fn release(number: &str) -> Option<(Version, usize)> {
    let mut version = [0u32; 3];
    let mut last = 0;
    for (index, component) in number.split('.').enumerate() {
        if !component.bytes().all(|b| b.is_ascii_digit())
            || (component.starts_with('0') && component.len() > 1)
        {
            return None;
        }
        *version.get_mut(index)? = component.parse().ok()?;
        last = index;
    }
    Some((version, last))
}

fn clause(value: &str, standalone: bool) -> Option<Range> {
    let op_len = value
        .bytes()
        .take_while(|b| matches!(b, b'=' | b'<' | b'>'))
        .count();
    let (op, number) = value.split_at(op_len);
    let number = number.trim_start();
    let wildcard = number.strip_suffix(".*");
    let (version, last) = release(wildcard.unwrap_or(number))?;
    if wildcard.is_some() && (op != "==" || last != 1) {
        return None;
    }

    // Bare selectors preserve precision. Explicit comparisons use zero-filled
    // triples, so ==3.12 means 3.12.0 while ==3.12.* spans the whole series.
    let mut range = Range::ALL;
    match op {
        "" if standalone => {
            range.start = version;
            range.end = Some(next(version, last)?);
        }
        "==" => {
            range.start = version;
            range.end = Some(next(version, if wildcard.is_some() { 1 } else { 2 })?);
        }
        ">=" => range.start = version,
        ">" => range.start = next(version, 2)?,
        "<=" => range.end = Some(next(version, 2)?),
        "<" => range.end = Some(version),
        _ => return None,
    }
    Some(range)
}

fn next(mut version: Version, component: usize) -> Option<Version> {
    version[component] = version[component].checked_add(1)?;
    Some(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlaps(left: &str, right: &str) -> bool {
        !parse(left)
            .unwrap()
            .intersection(parse(right).unwrap())
            .is_empty()
    }

    #[test]
    fn bare_prefixes_and_explicit_equalities_have_different_precision() {
        assert!(overlaps("3", "3.12.7"));
        assert!(overlaps("3.12", "3.12.7"));
        assert!(overlaps("==3.12.*", "3.12.7"));
        assert!(!overlaps("==3.12.*", "3.13"));
        assert!(overlaps("==3.12", "3.12.0"));
        assert!(!overlaps("==3.12", "3.12.1"));
        assert!(!overlaps("3.12.0", "3.12.1"));
        assert!(!overlaps("3", "4"));
    }

    #[test]
    fn strict_bounds_advance_by_one_patch_and_compare_numerically() {
        assert!(parse(">3.9.9, <3.9.10").unwrap().is_empty());
        assert!(overlaps(">3.9.9, <=3.9.10", "3.9.10"));
        assert!(overlaps(">= 3.9, < 3.12", "3.10"));
        assert!(!overlaps(">=3.12,<3.13", "3.13"));
        assert!(!overlaps("<=3.12", ">3.12.0"));
        assert!(overlaps(">3.12", "3.12.1"));
        assert!(parse("<0").unwrap().is_empty());
    }

    #[test]
    fn unknown_syntax_cannot_prove_a_conflict() {
        for value in [
            "",
            ">",
            "3.",
            ".3",
            "3..1",
            "03.1",
            "3.12.1.0",
            "3.12rc1",
            "-1",
            "+2",
            "~=3.10",
            "!=3.12",
            "===3",
            "==3.*",
            "3.12.*",
            ">=3.12.*",
            "==3.12.1.*",
            "3.12,<4",
            ">=3,",
            ">=3,,<4",
            ">4,<3,!=3.5",
            ">=3 || <4",
        ] {
            assert!(parse(value).is_none(), "{value}");
        }
    }

    #[test]
    fn oversized_components_and_overflowing_successors_stay_unknown() {
        for value in [
            "4294967296",
            "4294967295",
            "==3.4294967295.*",
            ">3.12.4294967295",
        ] {
            assert!(parse(value).is_none(), "{value}");
        }
    }
}
