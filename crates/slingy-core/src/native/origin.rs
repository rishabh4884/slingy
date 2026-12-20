//! Coarse source hints from uv package records. Never resolve a locator or
//! retain its text. A local-looking path says nothing about its backing store.
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    RemoteIndex,
    LocalIndex,
    RemoteArchive,
    RemoteGit,
    LocalFile,
    LocalDirectory,
    Editable,
    Virtual,
    Unknown,
}

impl SourceKind {
    pub(crate) fn is_local(self) -> bool {
        matches!(
            self,
            Self::LocalIndex
                | Self::LocalFile
                | Self::LocalDirectory
                | Self::Editable
                | Self::Virtual
        )
    }
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum Field {
    Registry,
    Url,
    Git,
    Path,
    Directory,
    Editable,
    Virtual,
    #[serde(other)]
    Other,
}

fn classify(field: Field, value: &str) -> SourceKind {
    use SourceKind::*;
    if value.is_empty()
        || value.trim() != value
        || value.contains('\\')
        || value.chars().any(char::is_control)
    {
        return Unknown;
    }
    if let Some((scheme, rest)) = value.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let host = authority.rsplit('@').next().unwrap_or_default();
        if host.is_empty() || host.starts_with(':') || value.chars().any(char::is_whitespace) {
            return Unknown;
        }
        return match (field, scheme) {
            (Field::Registry, "https" | "http") => RemoteIndex,
            (Field::Url, "https" | "http") => RemoteArchive,
            (Field::Git, "https" | "http" | "ssh" | "git") => RemoteGit,
            _ => Unknown,
        };
    }
    // Leave network shares, scheme-like paths and ambiguous locators open.
    if value.contains("//") || value.contains([':', '?', '#', '@']) {
        return Unknown;
    }
    match field {
        Field::Registry => LocalIndex,
        Field::Path if !matches!(value.rsplit('/').next(), Some("" | "." | "..")) => LocalFile,
        Field::Directory => LocalDirectory,
        Field::Editable => Editable,
        Field::Virtual => Virtual,
        _ => Unknown,
    }
}

impl<'de> Deserialize<'de> for SourceKind {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        input.deserialize_any(Read::Table)
    }
}

enum Read {
    Table,
    Locator(Field),
}

impl<'de> DeserializeSeed<'de> for Read {
    type Value = SourceKind;

    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<Self::Value, D::Error> {
        input.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Read {
    type Value = SourceKind;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("package source metadata")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Self::Value, A::Error> {
        // Only a single recognised field is unambiguous. Consume any
        // additional metadata without buffering or exposing it.
        let mut kind = SourceKind::Unknown;
        if let Read::Table = self
            && let Some(field) = fields.next_key()?
        {
            kind = fields.next_value_seed(Read::Locator(field))?;
        }
        while fields.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {
            kind = SourceKind::Unknown;
        }
        Ok(kind)
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(match self {
            Read::Locator(field) => classify(field, value),
            Read::Table => SourceKind::Unknown,
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut values: A) -> Result<Self::Value, A::Error> {
        while values.next_element::<IgnoredAny>()?.is_some() {}
        Ok(SourceKind::Unknown)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(SourceKind::Unknown)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(SourceKind::Unknown)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(SourceKind::Unknown)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(SourceKind::Unknown)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(SourceKind::Unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::{Deserialize, SourceKind, SourceKind::*};

    fn read(value: &str) -> SourceKind {
        #[derive(Deserialize)]
        struct Row {
            source: Option<SourceKind>,
        }
        let row: Row = toml::from_str(&format!("source = {value}")).unwrap();
        row.source.unwrap()
    }

    #[test]
    fn exposes_only_the_source_category() {
        for (value, kind, json) in [
            (
                "{registry='https://user:canary@example.invalid/simple'}",
                RemoteIndex,
                "remote_index",
            ),
            ("{registry='offline'}", LocalIndex, "local_index"),
            (
                "{url='http://example.invalid/pkg?key=canary'}",
                RemoteArchive,
                "remote_archive",
            ),
            (
                "{git='ssh://git@example.invalid/canary#rev'}",
                RemoteGit,
                "remote_git",
            ),
            ("{path='vendor/canary.whl'}", LocalFile, "local_file"),
            ("{directory='../canary'}", LocalDirectory, "local_directory"),
            ("{editable='.'}", Editable, "editable"),
            ("{virtual='.'}", Virtual, "virtual"),
            ("{canary='private'}", Unknown, "unknown"),
        ] {
            let source = read(value);
            assert_eq!(source, kind);
            assert_eq!(serde_json::to_value(source).unwrap(), json);
            assert!(!format!("{source:?}").contains("canary"));
        }
    }

    #[test]
    fn unexpected_records_stay_unknown() {
        for value in [
            "false",
            "5",
            "-1",
            "0.5",
            "'canary'",
            "[]",
            "{}",
            "[{path='canary'}]",
            "{registry={url='https://example.invalid'}}",
            "{url=['canary']}",
            "{path=true}",
            "{registry='offline', url='https://example.invalid'}",
            "{canary=true, registry='offline'}",
            "{editable='.', virtual='.'}",
            "{url='https://'}",
            "{git='https:///canary'}",
            "{registry='https://@/canary'}",
            "{url='local'}",
            "{registry='custom:canary'}",
            "{registry='s3://canary'}",
            "{path='//host/canary'}",
            r"{directory='\\host\canary'}",
            "{path='.'}",
            "{editable=''}",
            "{virtual=' '}",
            "{path='https://example.invalid'}",
        ] {
            assert_eq!(read(value), Unknown);
        }
    }
}
