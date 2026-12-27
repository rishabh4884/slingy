//! Extract a few wheel tag families from a lock record. These describe a
//! candidate only. They cannot establish runtime or system compatibility.
use sha2::{Digest, Sha256};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Language {
    Python3,
    CPython(u8),
    Stable(u8),
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Libc {
    Glibc,
    Musl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    Any,
    MacArm64,
    MacX86_64,
    MacUniversal2,
    LinuxArm64,
    LinuxX86_64,
    WindowsArm64,
    WindowsX86_64,
    Unknown,
}

#[derive(Clone)]
pub(crate) struct Tags {
    pub(crate) identity: WheelIdentity,
    pub(crate) language: Language,
    pub(crate) platform: Platform,
    pub(crate) libc: Option<Libc>,
}

impl fmt::Debug for Tags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tags")
            .field("language", &self.language)
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

/// Bounded filename evidence for comparing a wheel with the original lock
/// entry. No source locator, query, or credentials are needed for this check.
#[derive(Clone, PartialEq, Eq)]
pub struct WheelIdentity {
    owner: String,
    version: String,
    tag: String,
    build: Option<String>,
}

impl fmt::Debug for WheelIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WheelIdentity [withheld]")
    }
}

impl WheelIdentity {
    /// Compare a single directory entry using the lock reader's filename
    /// rules. Only the distribution name is normalized. A match supplies
    /// no evidence about the archive's contents.
    pub fn matches_filename(&self, name: &str) -> bool {
        filename(name).is_some_and(|tags| tags.identity == *self)
    }

    /// One interpreter should receive at most one build of a distribution,
    /// even when the selected versions or filename spellings differ.
    pub fn same_distribution(&self, other: &Self) -> bool {
        self.owner == other.owner
    }

    /// Normalize distribution names exactly as during lock screening.
    /// Version text must match verbatim, including any local version label.
    pub fn matches_release(&self, name: &str, version: &str) -> bool {
        self.version == version && owner(name).as_ref() == Some(&self.owner)
    }

    /// Check one uncompressed Python-ABI-platform tag and optional build.
    /// Agreement with the filename alone cannot establish compatibility.
    pub fn matches_tag(&self, tag: &str, build: Option<&str>) -> bool {
        !self.tag.contains('.') && self.tag == tag && self.build.as_deref() == build
    }

    pub(crate) fn bind(&self, evidence: &mut Sha256) {
        // Build tags cannot be empty, so zero length denotes absence.
        for field in [
            self.owner.as_str(),
            &self.version,
            &self.tag,
            self.build.as_deref().unwrap_or_default(),
        ] {
            evidence.update((field.len() as u64).to_le_bytes());
            evidence.update(field.as_bytes());
        }
    }
}

fn owner(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    if bytes.len() > 128
        || !bytes.first()?.is_ascii_alphanumeric()
        || !bytes.last()?.is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
    {
        return None;
    }
    // Distribution names ignore case and repeated separator characters.
    Some(
        name.split(['.', '_', '-'])
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-")
            .to_ascii_lowercase(),
    )
}

pub(super) fn url(locator: &str) -> Option<Tags> {
    // Never interpret a query, fragment or URL authority as a filename.
    let path = locator.split(['?', '#']).next()?;
    let url = path
        .strip_prefix("https://")
        .or_else(|| path.strip_prefix("http://"))?;
    let (authority, rest) = url.split_once('/')?;
    if authority.is_empty() || path.contains(['\\', ' ']) || path.chars().any(char::is_control) {
        return None;
    }
    filename(rest.rsplit('/').next()?)
}

pub(super) fn filename(name: &str) -> Option<Tags> {
    if name.len() > 255 {
        return None;
    }
    // A wheel has five fields plus an optional digit-led build tag. Reject
    // escapes rather than interpreting bytes from an encoded filename.
    let mut parts = name.strip_suffix(".whl")?.split('-');
    let owner = owner(parts.next()?)?;
    let version = parts.next()?;
    if version.len() > 128
        || !version.as_bytes().first()?.is_ascii_digit()
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+!_".contains(&b))
    {
        return None;
    }
    let platform = parts.next_back()?;
    let abi = parts.next_back()?;
    let python = parts.next_back()?;
    let build = parts.next();
    if let Some(build) = build
        && (!build.as_bytes().first()?.is_ascii_digit()
            || !build
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || parts.next().is_some())
    {
        return None;
    }
    for tag in [python, abi, platform] {
        if !tag
            .split('.')
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        {
            return None;
        }
    }
    let family = system(platform);
    let libc = match family {
        Platform::LinuxArm64 | Platform::LinuxX86_64 if platform.starts_with("manylinux") => {
            Some(Libc::Glibc)
        }
        Platform::LinuxArm64 | Platform::LinuxX86_64 if platform.starts_with("musllinux") => {
            Some(Libc::Musl)
        }
        _ => None,
    };
    Some(Tags {
        identity: WheelIdentity {
            owner,
            version: version.into(),
            tag: format!("{python}-{abi}-{platform}"),
            build: build.map(str::to_owned),
        },
        language: language(python, abi),
        platform: family,
        libc,
    })
}

fn decimal(value: &str) -> Option<u8> {
    if value.len() > 1 && value.starts_with('0') || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn language(python: &str, abi: &str) -> Language {
    if python == "py3" && abi == "none" {
        return Language::Python3;
    }
    let Some(minor) = python.strip_prefix("cp3").and_then(decimal) else {
        return Language::Unknown;
    };
    match abi {
        "abi3" => Language::Stable(minor),
        "none" => Language::CPython(minor),
        _ if abi == python => Language::CPython(minor),
        _ => Language::Unknown,
    }
}

fn system(tag: &str) -> Platform {
    use Platform::*;
    match tag {
        "any" => Any,
        "win_amd64" => WindowsX86_64,
        "win_arm64" => WindowsArm64,
        "linux_x86_64" | "manylinux1_x86_64" | "manylinux2010_x86_64" | "manylinux2014_x86_64" => {
            LinuxX86_64
        }
        "linux_aarch64" | "manylinux2014_aarch64" => LinuxArm64,
        _ => {
            // Require both numeric components, but do not infer that the
            // target meets the stated macOS or C library version floor.
            let mut parts = tag.splitn(4, '_');
            let family = parts.next();
            if parts.next().and_then(decimal).is_none() || parts.next().and_then(decimal).is_none()
            {
                return Unknown;
            }
            match (family, parts.next()) {
                (Some("macosx"), Some("arm64")) => MacArm64,
                (Some("macosx"), Some("x86_64")) => MacX86_64,
                (Some("macosx"), Some("universal2")) => MacUniversal2,
                (Some("manylinux" | "musllinux"), Some("aarch64")) => LinuxArm64,
                (Some("manylinux" | "musllinux"), Some("x86_64")) => LinuxX86_64,
                _ => Unknown,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_filename_must_match_every_locked_field() {
        let id =
            url("https://example.invalid/files/demo_pkg-1.0+local-2a-py3-none-any.whl?key=secret")
                .unwrap()
                .identity;
        assert!(id.matches_filename("Demo.._Pkg-1.0+local-2a-py3-none-any.whl"));
        for name in [
            "other-1.0+local-2a-py3-none-any.whl",
            "demo_pkg-1+local-2a-py3-none-any.whl",
            "demo_pkg-1.0+LOCAL-2a-py3-none-any.whl",
            "demo_pkg-1.0+local-py3-none-any.whl",
            "demo_pkg-1.0+local-2A-py3-none-any.whl",
            "demo_pkg-1.0+local-2a-py2.py3-none-any.whl",
            "demo_pkg-1.0+local-2a-py3-abi3-any.whl",
            "demo_pkg-1.0+local-2a-py3-none-linux_x86_64.whl",
            "subdir/demo_pkg-1.0+local-2a-py3-none-any.whl",
            "demo_pkg-1.0+local-2a-py3-none-any.whl?key=secret",
        ] {
            assert!(!id.matches_filename(name));
        }
    }

    #[test]
    fn keeps_owner_checks_private_and_separate_from_display() {
        let tags = url("https://user:password@example.invalid/p/canary_pkg-1+private-2a-cp312-cp312-win_arm64.whl?token=secret#fragment").unwrap();
        let id = &tags.identity;
        assert!(id.matches_release("Canary.-Pkg", "1+private"));
        assert!(!id.matches_release("canary", "1+private"));
        assert!(!id.matches_release("canary_pkg", "1"));
        assert!(!id.matches_release("_canary_pkg", "1+private"));
        assert!(id.matches_tag("cp312-cp312-win_arm64", Some("2a")));
        assert!(!id.matches_tag("cp312-cp312-win_arm64", None));
        assert!(!id.matches_tag("cp312-cp312-win_arm64", Some("2A")));
        assert!(!id.matches_tag("cp312-abi3-win_arm64", Some("2a")));
        assert_eq!(tags.language, Language::CPython(12));
        assert_eq!(tags.platform, Platform::WindowsArm64);
        let debug = format!("{tags:?} {id:?}");
        for token in [
            "password", "canary", "private", "secret", "fragment", "example", "cp312", "2a",
        ] {
            assert!(!debug.contains(token));
        }
    }

    #[test]
    fn compressed_tags_cannot_supply_a_single_tag_match() {
        for tag in [
            "py2.py3-none-any",
            "py3-none.abi3-any",
            "py3-none-any.win32",
        ] {
            let id = filename(&format!("pkg-1-{tag}.whl")).unwrap().identity;
            assert!(!id.matches_tag(tag, None));
            assert!(!id.matches_tag("py3-none-any", None));
        }
    }

    #[test]
    fn recognises_only_simple_language_and_abi_pairs() {
        use Language::*;
        for (tag, expected) in [
            ("py3-none", Python3),
            ("cp39-none", CPython(9)),
            ("cp310-cp310", CPython(10)),
            ("cp38-abi3", Stable(8)),
            ("cp311-cp312", Unknown),
            ("cp313-cp313t", Unknown),
            ("cp37-cp37m", Unknown),
            ("py2.py3-none", Unknown),
            ("py3-abi3", Unknown),
            ("cp3-abi3", Unknown),
            ("cp301-abi3", Unknown),
            ("cp3999-none", Unknown),
            ("cp311-none.abi3", Unknown),
        ] {
            let tags = filename(&format!("demo-1-{tag}-any.whl")).unwrap();
            assert_eq!(tags.language, expected, "{tag}");
        }
    }

    #[test]
    fn recognises_platform_families_without_guessing_unfamiliar_tags() {
        use Platform::*;
        for (tag, expected) in [
            ("any", Any),
            ("macosx_11_0_arm64", MacArm64),
            ("macosx_10_9_x86_64", MacX86_64),
            ("macosx_12_0_universal2", MacUniversal2),
            ("linux_aarch64", LinuxArm64),
            ("manylinux2014_x86_64", LinuxX86_64),
            ("manylinux_2_17_aarch64", LinuxArm64),
            ("musllinux_1_2_x86_64", LinuxX86_64),
            ("win_arm64", WindowsArm64),
            ("win_amd64", WindowsX86_64),
            ("win32", Unknown),
            ("macosx_x_0_arm64", Unknown),
            ("manylinux_xyz_aarch64", Unknown),
            ("linux_x86_64.any", Unknown),
            ("manylinux_2_17_x86_64.manylinux2014_x86_64", Unknown),
        ] {
            let tags = filename(&format!("demo-1-cp312-cp312-{tag}.whl")).unwrap();
            assert_eq!(tags.platform, expected, "{tag}");
        }
    }

    #[test]
    fn rejects_missing_owners_escapes_and_filename_lookalikes() {
        for locator in [
            "https://demo-1-py3-none-any.whl",
            "https://example.invalid/?file=/demo-1-py3-none-any.whl",
            "https://example.invalid/data#/demo-1-py3-none-any.whl",
            "demo-1-py3-none-%61ny.whl",
            "demo-1-py3-none-any.whl.bak",
            "demo-1--py3-none-any.whl",
            "demo-1-build-py3-none-any.whl",
            "demo-1-3-2-py3-none-any.whl",
            "demo-1-py3-none.whl",
            "demo-1-py3--any.whl",
            "demo-1-py3-none-any..any.whl",
            "demo-1-py3-none-any\n.whl",
            "demo-1-py3-none-λ.whl",
            ".demo-1-py3-none-any.whl",
            "demo--py3-none-any.whl",
            "../demo-1-py3-none-any.whl",
            &format!("{}-1-py3-none-any.whl", "a".repeat(260)),
        ] {
            assert!(filename(locator).is_none(), "{locator:?}");
            assert!(url(locator).is_none(), "{locator:?}");
        }
    }
}
