//! Count uv lock records without keeping locators or digest values. Sizes
//! describe alternatives, so adding them would misstate the download cost.
use super::wheel;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;

#[derive(Debug, Default, Clone, Serialize)]
pub struct ArtifactSummary {
    pub wheels: Counts,
    pub source: Counts,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct Counts {
    pub files: usize,
    pub with_sha256: usize,
    pub with_size: usize,
    pub min_bytes: Option<u64>,
    pub max_bytes: Option<u64>,
}

// A release can have hundreds of builds. Keep per-file evidence only for
// parsable wheel tags. Counts cover all tables, including unclassified ones.
const DETAILS: usize = 1024;

#[derive(Debug, Default)]
pub(crate) struct Wheels {
    pub counts: Counts,
    pub entries: Vec<Wheel>,
}

#[derive(Debug)]
pub(crate) struct Wheel {
    pub position: usize,
    pub bytes: Option<u64>,
    pub sha256: bool,
    pub tags: wheel::Tags,
}

#[derive(Default)]
struct File {
    present: bool,
    bytes: Option<u64>,
    sha256: bool,
    has_locator: bool,
    tags: Option<wheel::Tags>,
}

impl Counts {
    fn include(&mut self, file: &File) {
        if !file.present {
            return;
        }
        self.files += 1;
        self.with_sha256 += usize::from(file.sha256);
        if let Some(size) = file.bytes {
            self.with_size += 1;
            self.min_bytes = Some(self.min_bytes.map_or(size, |old| old.min(size)));
            self.max_bytes = Some(self.max_bytes.map_or(size, |old| old.max(size)));
        }
    }
}

pub(super) fn wheels<'de, D: Deserializer<'de>>(input: D) -> Result<Wheels, D::Error> {
    let mut wheels = Wheels::default();
    Read::Wheels(&mut wheels).deserialize(input)?;
    Ok(wheels)
}

pub(super) fn source<'de, D: Deserializer<'de>>(input: D) -> Result<Counts, D::Error> {
    let mut file = File::default();
    Read::File(&mut file).deserialize(input)?;
    let mut counts = Counts::default();
    counts.include(&file);
    Ok(counts)
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum Field {
    Hash,
    Size,
    Filename,
    Url,
    Path,
    #[serde(other)]
    Other,
}

// Fold every file directly into the package's counters. Unknown fields and
// unexpected TOML shapes are consumed without buffering or copying them.
enum Read<'a> {
    Wheels(&'a mut Wheels),
    Locator(&'a mut File, Field),
    File(&'a mut File),
    Hash(&'a mut File),
    Size(&'a mut File),
}

impl<'de> DeserializeSeed<'de> for Read<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<(), D::Error> {
        input.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Read<'_> {
    type Value = ();

    fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt.write_str("lock artifact metadata")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut values: A) -> Result<(), A::Error> {
        if let Read::Wheels(wheels) = self {
            for position in 1.. {
                let mut file = File::default();
                if values.next_element_seed(Read::File(&mut file))?.is_none() {
                    break;
                }
                wheels.counts.include(&file);
                if wheels.entries.len() < DETAILS
                    && let Some(tags) = file.tags
                {
                    wheels.entries.push(Wheel {
                        position,
                        bytes: file.bytes,
                        sha256: file.sha256,
                        tags,
                    });
                }
            }
        } else {
            while values.next_element::<IgnoredAny>()?.is_some() {}
        }
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<(), A::Error> {
        if let Read::File(file) = self {
            file.present = true;
            while let Some(key) = fields.next_key()? {
                match key {
                    Field::Hash => fields.next_value_seed(Read::Hash(file))?,
                    Field::Size => fields.next_value_seed(Read::Size(file))?,
                    Field::Filename | Field::Url | Field::Path => {
                        if file.has_locator {
                            // Two competing locators need provider confirmation.
                            file.tags = None;
                            fields.next_value::<IgnoredAny>()?;
                        } else {
                            file.has_locator = true;
                            fields.next_value_seed(Read::Locator(file, key))?;
                        }
                    }
                    Field::Other => {
                        fields.next_value::<IgnoredAny>()?;
                    }
                }
            }
        } else {
            while fields.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        }
        Ok(())
    }

    fn visit_str<E>(self, value: &str) -> Result<(), E> {
        match self {
            Read::Hash(file) => {
                file.sha256 = value.strip_prefix("sha256:").is_some_and(|hex| {
                    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
                });
            }
            Read::Locator(file, Field::Url) => file.tags = wheel::url(value),
            // uv uses a bare path for a wheel from a local flat index.
            // Treat it as metadata only. Never resolve or follow the path.
            Read::Locator(file, Field::Filename | Field::Path) => {
                file.tags = wheel::filename(value)
            }
            _ => {}
        }
        Ok(())
    }

    fn visit_u64<E>(self, size: u64) -> Result<(), E> {
        if let Read::Size(file) = self {
            file.bytes = Some(size);
        }
        Ok(())
    }

    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<(), E> {
        match u64::try_from(value) {
            Ok(size) => self.visit_u64(size),
            Err(_) => Ok(()),
        }
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Record {
        #[serde(default, deserialize_with = "wheels")]
        wheels: Wheels,
        #[serde(default, deserialize_with = "source")]
        sdist: Counts,
    }

    #[test]
    fn counts_alternatives_separately_without_retaining_sensitive_fields() {
        let hex = "aB09".repeat(16);
        let input = format!(
            r#"
            wheels = [
                {{url = "https://canary", hash = "sha256:{hex}", size = 50}},
                {{filename = "canary.whl", size = 0}},
                {{hash = "sha256:{hex}0", size = 9223372036854775807}},
                {{hash = "sha256:{hex}", size = 9223372036854775807}},
                {{hash = "sha256:{hex}", size = 9223372036854775807}},
            ]
            sdist = {{url = "canary", hash = "sha256:{hex}", size = 33}}
        "#
        );
        let record: Record = toml::from_str(&input).unwrap();
        let summary = ArtifactSummary {
            wheels: record.wheels.counts,
            source: record.sdist,
        };
        assert_eq!(summary.wheels.files, 5);
        assert_eq!(summary.wheels.with_sha256, 3);
        assert_eq!(summary.wheels.with_size, 5);
        assert_eq!(summary.wheels.min_bytes, Some(0));
        assert_eq!(summary.wheels.max_bytes, Some(i64::MAX as u64));
        assert_eq!(summary.source.files, 1);
        assert_eq!(summary.source.with_sha256, 1);
        assert_eq!(summary.source.min_bytes, Some(33));
        assert_eq!(summary.source.max_bytes, Some(33));
        let json = serde_json::to_string(&summary).unwrap();
        assert!(!json.contains("canary"));
        assert!(!json.contains(&hex));
    }

    #[test]
    fn malformed_fields_do_not_mask_other_entries() {
        let hex = "a".repeat(63);
        let input = format!(
            r#"
            wheels = [
                false, 0, "private", [],
                {{hash = "sha256:{hex}g", size = -1}},
                {{hash = "sha256:{hex}", size = "0"}},
                {{hash = "sha512:{hex}a", size = 1.5}},
                {{hash = [0], size = {{bytes = 9}}}},
                {{size = 11}},
            ]
            sdist = {{ hash = false }}
        "#
        );
        let record: Record = toml::from_str(&input).unwrap();
        assert_eq!(record.wheels.counts.files, 5);
        assert_eq!(record.wheels.counts.with_sha256, 0);
        assert_eq!(record.wheels.counts.with_size, 1);
        assert_eq!(record.wheels.counts.min_bytes, Some(11));
        assert_eq!(record.sdist.files, 1);
        assert_eq!(record.sdist.with_size, 0);
        assert!(record.sdist.min_bytes.is_none() && record.sdist.max_bytes.is_none());
    }

    #[test]
    fn absent_or_unsupported_collections_are_empty() {
        for input in [
            "",
            "wheels = []",
            "wheels = {size = 2}\nsdist = [{size = 1}]",
            "wheels = 'unknown'\nsdist = 5",
        ] {
            let record: Record = toml::from_str(input).unwrap();
            assert_eq!(record.wheels.counts.files, 0);
            assert_eq!(record.sdist.files, 0);
        }
    }

    #[test]
    fn literal_names_and_urls_follow_separate_rules() {
        let pkg: Record = toml::from_str(
            r#"
        wheels = [
            {filename="example-1-py3-none-any.whl#not-a-wheel"},
            {filename="https://invalid.example/example-1-py3-none-any.whl"},
            {url="example-1-py3-none-any.whl"},
            {url="https://invalid.example/example-1-py3-none-any.whl#download"},
            {filename="example-1-py3-none-any.whl"},
            {path="example-1-py3-none-any.whl"},
            {path="../example-1-py3-none-any.whl"},
            {path="https://invalid.example/example-1-py3-none-any.whl"}
        ]
    "#,
        )
        .unwrap();
        assert_eq!(pkg.wheels.counts.files, 8);
        let positions: Vec<_> = pkg.wheels.entries.iter().map(|w| w.position).collect();
        assert_eq!(positions, [4, 5, 6]);
    }

    #[test]
    fn excess_wheels_stay_in_coverage_counts() {
        let input = format!(
            "wheels = [{}]",
            "{filename='pkg-1-py3-none-any.whl'},".repeat(DETAILS + 1)
        );
        let record: Record = toml::from_str(&input).unwrap();
        assert_eq!(record.wheels.counts.files, DETAILS + 1);
        assert_eq!(record.wheels.entries.len(), DETAILS);
    }
}
