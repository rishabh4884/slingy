//! Only count measurements can appear in failure messages. A numeric
//! result may contain private data and belongs to the passing output view.
use slingy_core::inspection::plan::{Measurement, Verification};
use slingy_platform::setup::generation::GenerationTrial;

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
