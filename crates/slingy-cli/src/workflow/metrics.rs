//! Only count measurements can appear in failure messages. A numeric
//! result may contain private data and belongs to the passing output view.
use slingy_core::inspection::plan::{CheckOutcome, Measurement, Verification};
use slingy_platform::setup::generation::GenerationTrial;
use std::time::Duration;

// Count LF-delimited records, including a final nonempty unterminated
// record. Binary output never needs UTF-8 decoding or numeric parsing.
pub(super) fn count(bytes: &[u8], subject: &str) -> Option<usize> {
    match subject {
        "stdout.bytes" => Some(bytes.len()),
        "stdout.lines" => Some(
            bytes.iter().filter(|&&byte| byte == b'\n').count()
                + usize::from(bytes.last().is_some_and(|&byte| byte != b'\n')),
        ),
        _ => None,
    }
}

/// Compare one trusted run's complete stdout against every selected check.
/// The caller binds the output and elapsed time to that run and enforces
/// the worker deadline. This comparison creates no checkpoint evidence.
pub(crate) fn check_output(
    checks: &[Verification],
    bytes: &[u8],
    elapsed: Duration,
) -> Result<(), String> {
    const UNSUPPORTED: &str = "Unsupported stdout check";
    if checks.is_empty() {
        return Err("No stdout checks selected".into());
    }
    for check in checks {
        let subject = check.stdout_metric().ok_or(UNSUPPORTED)?;
        let measured = count(bytes, subject);
        let decimal;
        let value = match measured {
            Some(n) => {
                decimal = n.to_string();
                Measurement::Metric(&decimal)
            }
            None if subject == "stdout.number" => Measurement::stdout_number(bytes)
                .ok_or("stdout.number needs a single decimal number")?,
            None => return Err(UNSUPPORTED.into()),
        };
        match check.compare(subject, elapsed, &[value]) {
            CheckOutcome::Matched => {}
            CheckOutcome::TimedOut => return Err(format!("{subject} check timed out")),
            _ => {
                return Err(match measured {
                    Some(n) => format!("Check failed. Measured {subject} = {n}"),
                    None => format!("{subject} check failed"),
                });
            }
        }
    }
    Ok(())
}

pub(super) fn submit(
    trial: &mut GenerationTrial<'_>,
    check: &Verification,
    bytes: &[u8],
) -> Result<(), String> {
    let name = check.check();
    let unsupported =
        || format!("Check @{name} has no supported measurement. Main was not switched");
    let subject = check.stdout_metric().ok_or_else(unsupported)?;
    if subject == "stdout.number" {
        let value = Measurement::stdout_number(bytes).ok_or_else(|| {
            format!("Check @{name} failed. {subject} needs a single decimal number. Main was not switched")
        })?;
        trial.measure(name, subject, value).map_err(|_| {
            format!("Check @{name} failed for {subject}. Review the allowed range and timeout. Main was not switched")
        })
    } else {
        let value = count(bytes, subject).ok_or_else(unsupported)?;
        trial.measure(name, subject, Measurement::Metric(&value.to_string())).map_err(|_| {
            format!("Check @{name} failed. Measured {subject} = {value}. Review the limits and timeout. Main was not switched")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, Verification, check_output};
    use slingy_core::inspection::plan::{Request, plan};
    use slingy_core::inspection::{Entry, Source};

    struct Definition(String);

    impl Source for Definition {
        fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
            Ok(match path {
                ".slingy" => Some((1, 1)),
                "job.py" => Some((1, 2)),
                _ => None,
            })
        }

        fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
            Ok(self.identity(path)?.map(|_| Entry::File))
        }

        fn read(&self, path: &str, _: usize) -> Result<Option<String>, String> {
            Ok(match path {
                ".slingy" => Some(self.0.clone()),
                "job.py" => Some("pass\n".into()),
                _ => None,
            })
        }
    }

    fn checks(rules: &str) -> Vec<Verification> {
        let source = Definition(format!(
            r#"slingy 1 project "private"
            runtime py {{ using "cpython" version "3" }}
            task job {{ run @py "job.py" }}
            {rules}"#
        ));
        plan(&source, Request::default())
            .unwrap()
            .1
            .unwrap()
            .verification
    }

    #[test]
    fn every_check_must_pass_within_its_own_deadline() {
        let rules = checks(
            r#"
            check a { for @job expect metric "stdout.lines" { minimum 1 maximum 1 } timeout 5s }
            check b { for @job expect metric "stdout.number" { minimum 42 maximum 42 } timeout 2s }
            check c { for @job expect metric "stdout.bytes" { minimum 3 maximum 4 } timeout 4s }
        "#,
        );
        assert_eq!(rules.len(), 3);
        let limit = Duration::from_secs(2);
        assert_eq!(check_output(&rules, b"42\r\n", limit), Ok(()));
        assert_eq!(check_output(&rules, b"42.0", limit), Ok(()));
        for (bytes, message) in [
            (b"42".as_slice(), "Check failed. Measured stdout.bytes = 2"),
            (b"43\n", "stdout.number check failed"),
            (b"42\n\n", "Check failed. Measured stdout.lines = 2"),
        ] {
            assert_eq!(check_output(&rules, bytes, limit).unwrap_err(), message);
        }
        assert_eq!(
            check_output(&rules, b"42\n", limit + Duration::from_nanos(1)).unwrap_err(),
            "stdout.number check timed out"
        );
    }

    #[test]
    fn exact_decimal_checks_withhold_names_bounds_and_output() {
        let rules = checks(
            r#"
            check private { for @job expect metric "stdout.number" {
                minimum -1.123456789012345678901 maximum -1.123456789012345678901
            } timeout 1s }
        "#,
        );
        assert!(check_output(&rules, b"-1.1234567890123456789010\n", Duration::ZERO).is_ok());
        assert_eq!(
            check_output(&rules, b"-1.123456789012345678902", Duration::ZERO).unwrap_err(),
            "stdout.number check failed"
        );
        for bytes in [
            b"".as_slice(),
            b"canary",
            b"\xff",
            b"42\n\n",
            b"1e3",
            b" 1",
            b"42\r",
        ] {
            assert_eq!(
                check_output(&rules, bytes, Duration::ZERO).unwrap_err(),
                "stdout.number needs a single decimal number"
            );
        }
    }

    #[test]
    fn count_checks_use_binary_records_and_missing_or_unsupported_checks_fail() {
        let rules = checks(
            r#"
            check private { for @job expect metric "stdout.lines" { minimum 2 maximum 2 } timeout 1s }
            check size { for @job expect metric "stdout.bytes" { minimum 4 maximum 4 } timeout 1s }
        "#,
        );
        assert!(check_output(&rules, b"\xff\r\n\0", Duration::ZERO).is_ok());
        assert!(check_output(&rules, b"\xff\n\0\n", Duration::ZERO).is_ok());
        assert_eq!(
            check_output(&rules, b"", Duration::ZERO).unwrap_err(),
            "Check failed. Measured stdout.lines = 0"
        );
        assert!(check_output(&[], b"", Duration::ZERO).is_err());
        for declaration in [
            r#"metric "private.subject" { minimum 42 }"#,
            r#"http "private.endpoint" { status 200 }"#,
        ] {
            let unsupported = checks(&format!(
                "check canary {{ for @job expect {declaration} timeout 2s }}"
            ));
            assert_eq!(
                check_output(&unsupported, b"private", Duration::ZERO).unwrap_err(),
                "Unsupported stdout check"
            );
        }
    }
}
