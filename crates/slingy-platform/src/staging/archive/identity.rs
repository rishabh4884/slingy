//! Compare bounded headers with the private identity from the lock. Never
//! infer distribution names from import paths, or interpret a description
//! as another set of headers.
use super::{ArchiveError, NamedMember};
use ArchiveError::{IdentityMismatch, InvalidMetadata, MetadataLimit, Unsupported};
use slingy_core::inspection::plan::{RequirementIssue, WheelIdentity, WheelRequirements};

const MAX_WHEEL: u64 = 64 * 1024;
const MAX_METADATA: u64 = 1024 * 1024;

#[derive(Default)]
pub(super) struct Headers {
    release: String,
    metadata: Vec<u8>,
    wheel: Vec<u8>,
}

pub(super) struct Checked<'a> {
    pub(super) release: &'a str,
    pub(super) root_is_purelib: bool,
    metadata: &'a str,
}

impl Headers {
    // RECORD already required exactly one top-level metadata directory.
    // A vendored package can contain another, nested one. Ignore it here.
    pub(super) fn buffer(
        &mut self,
        entry: &NamedMember,
    ) -> Result<Option<&mut Vec<u8>>, ArchiveError> {
        let Some((root, leaf)) = entry.path.split_once('/') else {
            return Ok(None);
        };
        let Some(release) = root.strip_suffix(".dist-info") else {
            return Ok(None);
        };
        let (buffer, limit) = match leaf {
            "METADATA" => {
                self.release = release.to_owned();
                (&mut self.metadata, MAX_METADATA)
            }
            "WHEEL" => (&mut self.wheel, MAX_WHEEL),
            _ => return Ok(None),
        };
        if entry.data.expanded > limit {
            return Err(MetadataLimit);
        }
        Ok(Some(buffer))
    }

    pub(super) fn check(&self, identity: &WheelIdentity) -> Result<Checked<'_>, ArchiveError> {
        let (name, version) = self.release.split_once('-').ok_or(InvalidMetadata)?;
        let metadata = str::from_utf8(&self.metadata).map_err(|_| InvalidMetadata)?;
        let [Some(format), Some(distribution), Some(release)] =
            fields(metadata, ["Metadata-Version", "Name", "Version"])?
        else {
            return Err(InvalidMetadata);
        };
        if !matches!(
            format,
            "1.1" | "1.2" | "2.1" | "2.2" | "2.3" | "2.4" | "2.5" | "2.6"
        ) {
            return Err(Unsupported);
        }
        let [Some(wheel), Some(pure), Some(tag), build] = fields(
            str::from_utf8(&self.wheel).map_err(|_| InvalidMetadata)?,
            ["Wheel-Version", "Root-Is-Purelib", "Tag", "Build"],
        )?
        else {
            return Err(InvalidMetadata);
        };
        if wheel != "1.0" || tag.contains('.') {
            return Err(Unsupported);
        }
        let pure = match pure {
            "true" => true,
            "false" => false,
            _ => return Err(InvalidMetadata),
        };
        if !identity.matches_release(name, version)
            || !identity.matches_release(distribution, release)
            || !identity.matches_tag(tag, build)
        {
            return Err(IdentityMismatch);
        }
        Ok(Checked {
            release: &self.release,
            root_is_purelib: pure,
            metadata,
        })
    }
}

impl Checked<'_> {
    // Only the set review needs these fields. The bounded METADATA buffer
    // has already passed RECORD, header syntax and release identity checks.
    pub(super) fn requirements(&self) -> Result<WheelRequirements, RequirementIssue> {
        let mut requirements = WheelRequirements::default();
        let mut previous_requirement = false;
        for line in header_lines(self.metadata) {
            if line.starts_with([' ', '\t']) {
                if previous_requirement {
                    return Err(RequirementIssue::Unsupported);
                }
                continue;
            }
            let (key, value) = line.split_once(':').ok_or(RequirementIssue::Unsupported)?;
            if key.eq_ignore_ascii_case("Requires-Python") {
                requirements.set_python(value)?;
            } else if key.eq_ignore_ascii_case("Requires-Dist") {
                requirements.add_distribution(value)?;
            } else if key.eq_ignore_ascii_case("Requires") {
                return Err(RequirementIssue::Unsupported);
            } else {
                previous_requirement = false;
                continue;
            }
            previous_requirement = true;
        }
        Ok(requirements)
    }
}

fn header_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().take_while(|line| !line.is_empty())
}

// Read only the named single-line fields. Other headers such as License
// can have continuation lines and Requires-Dist can appear many times.
fn fields<'a, const N: usize>(
    text: &'a str,
    names: [&str; N],
) -> Result<[Option<&'a str>; N], ArchiveError> {
    let mut values = [None; N];
    let mut allow_fold = false;
    for line in header_lines(text) {
        if line.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
            return Err(InvalidMetadata);
        }
        if line.starts_with([' ', '\t']) {
            if !allow_fold {
                return Err(InvalidMetadata);
            }
            continue;
        }
        let (key, value) = line.split_once(':').ok_or(InvalidMetadata)?;
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(InvalidMetadata);
        }
        let Some(index) = names.iter().position(|name| name.eq_ignore_ascii_case(key)) else {
            allow_fold = true;
            continue;
        };
        allow_fold = false;
        let value = value.trim_start_matches([' ', '\t']);
        if value.is_empty() || values[index].replace(value).is_some() {
            return Err(InvalidMetadata);
        }
    }
    Ok(values)
}
