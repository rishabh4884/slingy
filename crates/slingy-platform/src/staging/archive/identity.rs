//! Compare bounded headers with the private identity from the lock. Never
//! infer distribution names from import paths, or interpret a description
//! as another set of headers.
use super::{ArchiveError, NamedMember};
use ArchiveError::{IdentityMismatch, InvalidMetadata, MetadataLimit, Unsupported};
use slingy_core::inspection::plan::WheelIdentity;

const MAX_WHEEL: u64 = 64 * 1024;
const MAX_METADATA: u64 = 1024 * 1024;

#[derive(Default)]
pub(super) struct Headers<'a> {
    pub(super) release: &'a str,
    metadata: Vec<u8>,
    wheel: Vec<u8>,
}

impl<'a> Headers<'a> {
    // RECORD already required exactly one top-level metadata directory.
    // A vendored package can contain another, nested one. Ignore it here.
    pub(super) fn buffer(
        &mut self,
        entry: &'a NamedMember,
    ) -> Result<Option<&mut Vec<u8>>, ArchiveError> {
        let Some((root, leaf)) = entry.path.split_once('/') else {
            return Ok(None);
        };
        let Some(release) = root.strip_suffix(".dist-info") else {
            return Ok(None);
        };
        let (buffer, limit) = match leaf {
            "METADATA" => {
                self.release = release;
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

    pub(super) fn check(&self, identity: &WheelIdentity) -> Result<bool, ArchiveError> {
        let (name, version) = self.release.split_once('-').ok_or(InvalidMetadata)?;
        let [Some(format), Some(distribution), Some(release)] =
            fields(&self.metadata, ["Metadata-Version", "Name", "Version"])?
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
            &self.wheel,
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
        Ok(pure)
    }
}

// Read only the named single-line fields. Other headers such as License
// can have continuation lines and Requires-Dist can appear many times.
fn fields<'a, const N: usize>(
    bytes: &'a [u8],
    names: [&str; N],
) -> Result<[Option<&'a str>; N], ArchiveError> {
    let text = str::from_utf8(bytes).map_err(|_| InvalidMetadata)?;
    let mut values = [None; N];
    let mut allow_fold = false;
    for line in text.lines() {
        if line.is_empty() {
            break;
        }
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
