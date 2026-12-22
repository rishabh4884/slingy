//! A bounded subset of wheel RECORD. Match the stored path exactly, before
//! any installer-specific relocation. No manifest value becomes a host path.
use super::{ArchiveError, ArchiveReport, MAX_NAME, NamedMember, RecordReport, identity, payload};
use ArchiveError::{InvalidRecord, MetadataLimit, RecordMismatch, Unsupported};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;

const MAX_RECORD_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn verify(
    file: &File,
    entries: &mut [NamedMember],
    archive: ArchiveReport,
    mut headers: Option<&mut identity::Headers>,
) -> Result<RecordReport, ArchiveError> {
    let record = manifest(entries)?;
    if record.data.expanded > MAX_RECORD_BYTES {
        return Err(MetadataLimit);
    }
    let mut bytes = Vec::new();
    payload::visit(file, &record.data, |chunk| bytes.extend_from_slice(chunk))?;
    let mut rows = parse(&bytes, &record.path, archive.files)?;
    let manifest_path = record.path.clone();
    let mut hashed_files = 0;
    for entry in entries {
        // Explicit directories were already required to be empty stored
        // entries with no data and a zero CRC. RECORD cannot hash itself.
        if entry.directory {
            continue;
        }
        if entry.path == manifest_path {
            // Keep a digest of RECORD itself for extraction readback.
            entry.digest = Some(Sha256::digest(&bytes).into());
            continue;
        }
        let pin = rows.remove(entry.path.as_ref()).ok_or(InvalidRecord)?;
        if pin.size != entry.data.expanded {
            return Err(RecordMismatch);
        }
        // Capture just the two small metadata files during the same pass.
        // The caller may interpret them only after the entire RECORD passes.
        let mut buffer = match headers.as_deref_mut() {
            Some(headers) => headers.buffer(entry)?,
            None => None,
        };
        let mut hash = Sha256::new();
        let size = payload::visit(file, &entry.data, |chunk| {
            hash.update(chunk);
            if let Some(buffer) = buffer.as_deref_mut() {
                buffer.extend_from_slice(chunk);
            }
        })?;
        let digest: [u8; 32] = hash.finalize().into();
        if size != pin.size || digest != pin.digest {
            return Err(RecordMismatch);
        }
        entry.digest = Some(digest);
        hashed_files += 1;
    }
    if !rows.is_empty() {
        return Err(InvalidRecord);
    }
    Ok(RecordReport {
        archive,
        hashed_files,
    })
}

// Require a single top-level metadata directory. This checks the presence
// of WHEEL and METADATA, not the package or interpreter claims inside.
fn manifest(entries: &[NamedMember]) -> Result<&NamedMember, ArchiveError> {
    let mut root = None;
    let mut record = None;
    let mut wheel = false;
    let mut metadata = false;
    for entry in entries {
        let (folder, leaf) = entry.path.split_once('/').unwrap_or((&entry.path, ""));
        if !folder.to_ascii_lowercase().ends_with(".dist-info") {
            continue;
        }
        let Some((distribution, version)) = folder
            .strip_suffix(".dist-info")
            .and_then(|label| label.split_once('-'))
        else {
            return Err(InvalidRecord);
        };
        if distribution.is_empty()
            || version.is_empty()
            || root.is_some_and(|prior| prior != folder)
        {
            return Err(InvalidRecord);
        }
        root = Some(folder);
        if entry.directory {
            continue;
        }
        match leaf {
            "RECORD" => record = Some(entry),
            "METADATA" => metadata = true,
            "WHEEL" => wheel = true,
            "RECORD.jws" | "RECORD.p7s" => return Err(Unsupported),
            _ => (),
        }
    }
    record.filter(|_| wheel && metadata).ok_or(InvalidRecord)
}

struct Pin {
    digest: [u8; 32],
    size: u64,
}

fn parse<'a>(
    bytes: &'a [u8],
    manifest: &str,
    files: usize,
) -> Result<BTreeMap<&'a str, Pin>, ArchiveError> {
    let text = str::from_utf8(bytes).map_err(|_| InvalidRecord)?;
    // Restrict this first reader to plain three-field rows. Never guess
    // whether a comma or newline is literal data inside a quoted path.
    if text.contains('"') {
        return Err(Unsupported);
    }
    let mut rows = BTreeMap::new();
    let mut saw_self = false;
    for row in text.lines() {
        let (path, fields) = row.split_once(',').ok_or(InvalidRecord)?;
        let (hash, size) = fields.split_once(',').ok_or(InvalidRecord)?;
        if path.is_empty() || path.len() > MAX_NAME || size.contains(',') {
            return Err(InvalidRecord);
        }
        if path == manifest {
            if saw_self || !hash.is_empty() || !size.is_empty() {
                return Err(InvalidRecord);
            }
            saw_self = true;
            continue;
        }
        if rows.len() >= files.saturating_sub(1) {
            return Err(InvalidRecord);
        }
        let (algorithm, encoded) = hash.split_once('=').ok_or(InvalidRecord)?;
        if algorithm != "sha256" {
            return Err(Unsupported);
        }
        let mut digest = [0; 32];
        if encoded.len() != 43 || URL_SAFE_NO_PAD.decode_slice(encoded, &mut digest) != Ok(32) {
            return Err(InvalidRecord);
        }
        if (size.starts_with('0') && size.len() > 1) || !size.bytes().all(|b| b.is_ascii_digit()) {
            return Err(InvalidRecord);
        }
        let size = size.parse::<u64>().map_err(|_| InvalidRecord)?;
        if rows.insert(path, Pin { digest, size }).is_some() {
            return Err(InvalidRecord);
        }
    }
    if !saw_self || rows.len() + 1 != files {
        return Err(InvalidRecord);
    }
    Ok(rows)
}
