//! Count uv lock records without keeping locators or digest values. Sizes
//! describe alternatives, so adding them would misstate the download cost.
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

pub(super) fn wheels<'de, D: Deserializer<'de>>(input: D) -> Result<Counts, D::Error> {
    let mut counts = Counts::default();
    Read::Wheels(&mut counts).deserialize(input)?;
    Ok(counts)
}

pub(super) fn source<'de, D: Deserializer<'de>>(input: D) -> Result<Counts, D::Error> {
    let mut counts = Counts::default();
    Read::File(&mut counts).deserialize(input)?;
    Ok(counts)
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum Field {
    Hash,
    Size,
    #[serde(other)]
    Other,
}

// Fold every file directly into the package's counters. Unknown fields and
// unexpected TOML shapes are consumed without buffering or copying them.
enum Read<'a> {
    Wheels(&'a mut Counts),
    File(&'a mut Counts),
    Hash(&'a mut Counts),
    Size(&'a mut Counts),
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
        if let Read::Wheels(counts) = self {
            while values.next_element_seed(Read::File(counts))?.is_some() {}
        } else {
            while values.next_element::<IgnoredAny>()?.is_some() {}
        }
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<(), A::Error> {
        if let Read::File(counts) = self {
            counts.files += 1;
            while let Some(key) = fields.next_key()? {
                match key {
                    Field::Hash => fields.next_value_seed(Read::Hash(counts))?,
                    Field::Size => fields.next_value_seed(Read::Size(counts))?,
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
        if let Read::Hash(counts) = self
            && let Some(hex) = value.strip_prefix("sha256:")
            && hex.len() == 64
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            counts.with_sha256 += 1;
        }
        Ok(())
    }

    fn visit_u64<E>(self, size: u64) -> Result<(), E> {
        if let Read::Size(counts) = self {
            counts.with_size += 1;
            counts.min_bytes = Some(counts.min_bytes.map_or(size, |old| old.min(size)));
            counts.max_bytes = Some(counts.max_bytes.map_or(size, |old| old.max(size)));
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
        wheels: Counts,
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
            wheels: record.wheels,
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
        assert_eq!(record.wheels.files, 5);
        assert_eq!(record.wheels.with_sha256, 0);
        assert_eq!(record.wheels.with_size, 1);
        assert_eq!(record.wheels.min_bytes, Some(11));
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
            assert_eq!(record.wheels.files, 0);
            assert_eq!(record.sdist.files, 0);
        }
    }
}
