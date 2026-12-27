//! Explicit external evidence for one controller-approved generation check.
use super::{Digest, FileRevision, InputSnapshot, ReadError, Sha256, check_unchanged, fstat};
use crate::{Entry, ProjectLocation, READ, device, machine, selected_path, validate_relative};
use rustix::fs::{Mode, Stat, openat};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// The controller must approve all reads, supply the full set of bindings
/// in stable role order, and keep the tools and their directories trusted.
/// This observation cannot establish what a worker actually executed.
#[derive(Clone, Copy)]
pub struct GenerationBindings<'a> {
    /// One to 32 absolute, already resolved tool paths. No PATH search.
    pub executables: &'a [&'a Path],
    /// Aggregate limit for a single pass over all the executables.
    pub max_executable_bytes: u64,
    /// Up to 64 approved snapshots. Each is rechecked against its source.
    /// Use [ProjectLocation::snapshot] when the directory name also matters.
    pub inputs: &'a [&'a InputSnapshot<'a>],
    /// Nonzero controller fingerprint covering policy, provider versions
    /// and all additional runtime facts relevant to the environment.
    pub provider: [u8; 32],
}

impl fmt::Debug for GenerationBindings<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GenerationBindings [private]")
    }
}

impl GenerationBindings<'_> {
    /// For an approved one-off trial with no generation to publish. Measure
    /// the tools and input snapshots, then compare the same bindings again
    /// before trusting the result. The evidence never leaves this guard.
    pub fn guard_approved(&self) -> Result<impl Fn() -> Result<(), ReadError> + '_, ReadError> {
        let expected = self.evidence()?;
        Ok(move || {
            if self.evidence()? == expected {
                Ok(())
            } else {
                Err(ReadError::Changed)
            }
        })
    }

    // A changed data revision invalidates a result without changing
    // the environment that produced it.
    pub(crate) fn evidence(&self) -> Result<([u8; 32], [u8; 32]), ReadError> {
        let mut hash = provider_hash(self.provider);
        let inputs = self.bind_tools_and_inputs(std::slice::from_mut(&mut hash))?;
        Ok((hash.finalize().into(), inputs))
    }

    pub(crate) fn matching_provider(
        &self,
        providers: &[[u8; 32]],
        matches: impl Fn([u8; 32]) -> bool,
    ) -> Result<Option<usize>, ReadError> {
        if !(1..=32).contains(&providers.len())
            || providers
                .iter()
                .enumerate()
                .any(|(index, id)| *id == [0; 32] || providers[..index].contains(id))
        {
            return Err(ReadError::Blocked);
        }
        let mut hashes: Vec<_> = providers.iter().copied().map(provider_hash).collect();
        self.bind_tools_and_inputs(&mut hashes)?;
        Ok(hashes
            .into_iter()
            .position(|hash| matches(hash.finalize().into())))
    }

    // Each digest starts with its own provider ID. Share one observation
    // of every tool and input, without changing the original field order.
    fn bind_tools_and_inputs(&self, hashes: &mut [Sha256]) -> Result<[u8; 32], ReadError> {
        let (os, arch) = machine();
        if self.provider == [0; 32]
            || !(1..=32).contains(&self.executables.len())
            || self.inputs.len() > 64
            || os == "unknown"
            || arch == "unknown"
        {
            return Err(ReadError::Blocked);
        }
        for hash in hashes.iter_mut() {
            field(hash, os.as_bytes());
            field(hash, arch.as_bytes());
            hash.update((self.executables.len() as u64).to_le_bytes());
        }
        let mut remaining = self.max_executable_bytes;
        let mut tools = Vec::with_capacity(self.executables.len());
        for path in self.executables {
            let (file, revision) = executable(path, &mut remaining)?;
            for hash in hashes.iter_mut() {
                field(hash, path.as_os_str().as_encoded_bytes());
                bind(hash, &revision);
            }
            tools.push((file, revision));
        }
        let mut inputs = Sha256::new().chain_update(b"slingy-generation-snapshots-v1");
        inputs.update((self.inputs.len() as u64).to_le_bytes());
        for input in self.inputs {
            input.recheck()?;
            bind(&mut inputs, input.revision());
        }
        // A later read may have outlived the first tool's name. Keep the
        // actual handles open and confirm every directory and file again.
        for (path, (file, revision)) in self.executables.iter().zip(tools) {
            let parent = ProjectLocation::open(path.parent().ok_or(ReadError::InvalidPath)?)?;
            let project = parent.project();
            let current = project.lookup(&revision.path)?.ok_or(ReadError::Changed)?;
            if revision.root != (project.device, fstat(&project.root)?.st_ino) {
                return Err(ReadError::Changed);
            }
            unchanged(&revision.info, &current.info)?;
            unchanged(&revision.info, &fstat(file)?)?;
            parent.recheck()?;
        }
        Ok(inputs.finalize().into())
    }
}

fn provider_hash(provider: [u8; 32]) -> Sha256 {
    Sha256::new()
        .chain_update(b"slingy-generation-bindings-v1")
        .chain_update(provider)
}

fn field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

fn bind(hash: &mut Sha256, revision: &FileRevision) {
    let info = &revision.info;
    hash.update(revision.root.0.to_le_bytes());
    hash.update(revision.root.1.to_le_bytes());
    field(hash, revision.path.as_bytes());
    hash.update(device(info).to_le_bytes());
    hash.update(info.st_ino.to_le_bytes());
    hash.update(info.st_uid.to_le_bytes());
    hash.update(info.st_gid.to_le_bytes());
    hash.update(info.st_mode.to_le_bytes());
    hash.update(info.st_nlink.to_le_bytes());
    hash.update(info.st_size.to_le_bytes());
    hash.update(info.st_mtime.to_le_bytes());
    hash.update(info.st_mtime_nsec.to_le_bytes());
    hash.update(info.st_ctime.to_le_bytes());
    hash.update(info.st_ctime_nsec.to_le_bytes());
    hash.update(revision.digest);
}

fn unchanged(before: &Stat, after: &Stat) -> Result<(), ReadError> {
    check_unchanged(before, after)?;
    if before.st_uid != after.st_uid || before.st_gid != after.st_gid {
        return Err(ReadError::Changed);
    }
    Ok(())
}

fn executable_mode(mode: libc::mode_t) -> bool {
    mode & 0o111 != 0 && mode & 0o6002 == 0
}

fn executable(path: &Path, remaining: &mut u64) -> Result<(File, FileRevision), ReadError> {
    let raw = path.to_str().ok_or(ReadError::InvalidPath)?;
    validate_relative(raw.strip_prefix('/').ok_or(ReadError::InvalidPath)?)?;
    if selected_path(path).as_os_str() != path.as_os_str() {
        return Err(ReadError::InvalidPath);
    }
    let parent = ProjectLocation::open(path.parent().ok_or(ReadError::InvalidPath)?)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(ReadError::InvalidPath)?;
    let project = parent.project();
    let node = project.lookup(name)?.ok_or(ReadError::NotFile)?;
    let info = node.info;
    if node.kind != Entry::File || info.st_size == 0 {
        return Err(ReadError::NotFile);
    }
    if !executable_mode(info.st_mode) {
        return Err(ReadError::Blocked);
    }
    let size = u64::try_from(info.st_size).map_err(|_| ReadError::TooLarge)?;
    *remaining = remaining.checked_sub(size).ok_or(ReadError::TooLarge)?;
    let file = File::from(openat(&node.parent, name, READ, Mode::empty())?);
    unchanged(&info, &fstat(&file)?)?;
    // The budget is shared. Detect growth through the final metadata
    // checks instead of consuming a byte from the following tool.
    let mut reader = (&file).take(size);
    let mut hash = Sha256::new();
    let mut buffer = [0; 16384];
    while reader.limit() != 0 {
        let count = reader.read(&mut buffer).map_err(|_| ReadError::Io)?;
        if count == 0 {
            return Err(ReadError::Changed);
        }
        hash.update(&buffer[..count]);
    }
    unchanged(&info, &fstat(&file)?)?;
    parent.recheck()?;
    let revision = FileRevision {
        root: (project.device, fstat(&project.root)?.st_ino),
        path: name.to_owned(),
        info,
        digest: hash.finalize().into(),
    };
    Ok((file, revision))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Project, tests::Fixture};
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;

    fn tool(root: &Path, name: &str) -> PathBuf {
        let path = root.join(name);
        fs::write(&path, b"0123").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    fn bindings<'a>(executables: &'a [&'a Path]) -> GenerationBindings<'a> {
        GenerationBindings {
            executables,
            max_executable_bytes: 8,
            inputs: &[],
            provider: [1; 32],
        }
    }

    #[test]
    fn one_off_trial_rechecks_tools_and_snapshot_sources() {
        let fixture = Fixture::new();
        let root = fixture.0.canonicalize().unwrap();
        let path = tool(&root, "interpreter");
        let tools = [path.as_path()];
        let check = bindings(&tools);
        let confirm = check.guard_approved().unwrap();
        confirm().unwrap();
        fs::write(&path, "0124").unwrap();
        assert_eq!(confirm(), Err(ReadError::Changed));

        let location = ProjectLocation::open(&root).unwrap();
        fs::write(root.join("data"), "old").unwrap();
        let input = location.snapshot("data", 3).unwrap().unwrap();
        let check = GenerationBindings {
            inputs: &[&input],
            ..bindings(&tools)
        };
        let confirm = check.guard_approved().unwrap();
        confirm().unwrap();
        fs::write(root.join("data"), "new").unwrap();
        assert_eq!(confirm(), Err(ReadError::Changed));
    }

    #[test]
    fn one_budget_covers_all_tools_and_is_independent_of_identity() {
        let fixture = Fixture::new();
        let root = fixture.0.canonicalize().unwrap();
        let a = tool(&root, "one");
        let b = tool(&root, "two");
        let paths = [a.as_path(), b.as_path()];
        let mut choice = bindings(&paths);
        let original = choice.evidence().unwrap();
        assert_ne!(original, bindings(&[&b, &a]).evidence().unwrap());
        choice.max_executable_bytes = 7;
        assert_eq!(choice.evidence(), Err(ReadError::TooLarge));
        choice.max_executable_bytes = 9;
        assert_eq!(original, choice.evidence().unwrap());
        choice.provider = [2; 32];
        assert_ne!(original, choice.evidence().unwrap());
        choice.provider = [0; 32];
        assert_eq!(choice.evidence(), Err(ReadError::Blocked));
        assert_eq!(bindings(&[]).evidence(), Err(ReadError::Blocked));
        assert_eq!(
            bindings(&[a.as_path(); 33]).evidence(),
            Err(ReadError::Blocked)
        );
    }

    #[test]
    fn provider_selection_preserves_the_original_digest_with_one_tool_budget() {
        let fixture = Fixture::new();
        let root = fixture.0.canonicalize().unwrap();
        let a = tool(&root, "one");
        let b = tool(&root, "two");
        let paths = [a.as_path(), b.as_path()];
        let choice = bindings(&paths);

        // Compute the pre-selection format independently of the batched
        // encoder. The paths and revisions depend on the test filesystem.
        let mut expected = Sha256::new()
            .chain_update(b"slingy-generation-bindings-v1")
            .chain_update(choice.provider);
        let (os, arch) = machine();
        field(&mut expected, os.as_bytes());
        field(&mut expected, arch.as_bytes());
        expected.update(2u64.to_le_bytes());
        let mut budget = 8;
        for path in paths {
            let (_, revision) = executable(path, &mut budget).unwrap();
            field(&mut expected, path.as_os_str().as_encoded_bytes());
            bind(&mut expected, &revision);
        }
        assert_eq!(budget, 0);
        let expected: [u8; 32] = expected.finalize().into();
        assert_eq!(choice.evidence().unwrap().0, expected);

        let mut providers: Vec<_> = (1u8..=32).rev().map(|id| [id; 32]).collect();
        let find = |choice: GenerationBindings<'_>, ids: &[[u8; 32]]| {
            choice.matching_provider(ids, |digest| digest == expected)
        };
        assert_eq!(find(choice, &providers), Ok(Some(31)));
        assert_eq!(find(choice, &providers[..31]), Ok(None));
        assert_eq!(
            find(
                GenerationBindings {
                    max_executable_bytes: 7,
                    ..choice
                },
                &providers
            ),
            Err(ReadError::TooLarge)
        );
        providers.push([33; 32]);
        assert_eq!(find(choice, &providers), Err(ReadError::Blocked));
    }

    #[test]
    fn same_size_edits_and_identical_replacements_change_the_evidence() {
        let fixture = Fixture::new();
        let root = fixture.0.canonicalize().unwrap();
        let path = tool(&root, "private-canary");
        let tools = [path.as_path()];
        let choice = bindings(&tools);
        let first = choice.evidence().unwrap();
        fs::rename(tool(&root, "replacement"), &path).unwrap();
        let next = choice.evidence().unwrap();
        assert_ne!(first, next);
        fs::write(&path, b"0124").unwrap();
        assert_ne!(next, choice.evidence().unwrap());
        assert_eq!(format!("{choice:?}"), "GenerationBindings [private]");
    }

    #[test]
    fn reject_ambiguous_paths_links_and_unsafe_modes() {
        let fixture = Fixture::new();
        let root = fixture.0.canonicalize().unwrap();
        let path = tool(&root, "program");
        let observe = |path: &Path| bindings(&[path]).evidence();
        for name in ["./program", "child/../program", "program/", "/"] {
            assert!(observe(&root.join(name)).is_err());
        }
        assert!(observe(Path::new("program")).is_err());
        // Some filesystems clear the special bits on chmod. Exercise
        // those masks directly without setting them on a real file.
        assert!(!executable_mode(0o4700) && !executable_mode(0o2700));
        for mode in [0o600, 0o707] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(matches!(observe(&path), Err(ReadError::Blocked)));
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&path, root.join("link")).unwrap();
        symlink(&root, root.join("alias")).unwrap();
        assert!(observe(&root.join("link")).is_err());
        assert!(observe(&root.join("alias/program")).is_err());
        fs::hard_link(&path, root.join("other")).unwrap();
        assert_eq!(observe(&path), Err(ReadError::HardLink));
    }

    #[test]
    fn named_input_rejects_replacement_of_the_whole_external_directory() {
        let fixture = Fixture::new();
        let root = fixture.0.canonicalize().unwrap();
        let path = tool(&root, "program");
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        fs::write(data.join("sample"), b"old").unwrap();
        let location = ProjectLocation::open(&data).unwrap();
        let snapshot = location.snapshot("sample", 3).unwrap().unwrap();
        let tools = [path.as_path()];
        let selected = GenerationBindings {
            inputs: &[&snapshot],
            ..bindings(&tools)
        };
        assert!(selected.evidence().is_ok());
        fs::rename(&data, root.join("original")).unwrap();
        fs::create_dir(&data).unwrap();
        fs::write(data.join("sample"), b"old").unwrap();
        assert_eq!(selected.evidence(), Err(ReadError::Changed));
        assert_eq!(snapshot.bytes(), b"old");
    }

    #[test]
    fn snapshot_revisions_are_rechecked_on_each_observation() {
        let fixture = Fixture::new();
        let root = fixture.0.canonicalize().unwrap();
        let path = tool(&root, "program");
        let project = Project::open(&root).unwrap();
        let sample = root.join("sample");
        fs::write(&sample, b"old").unwrap();
        let snapshot = || project.snapshot("sample", 3).unwrap().unwrap();
        let original = snapshot();
        let too_many = GenerationBindings {
            inputs: &[&original; 65],
            executables: &[&path],
            max_executable_bytes: 4,
            provider: [1; 32],
        };
        assert!(matches!(too_many.evidence(), Err(ReadError::Blocked)));
        let observe = |input: &InputSnapshot<'_>| {
            GenerationBindings {
                inputs: &[input],
                ..bindings(&[&path])
            }
            .evidence()
        };
        let before = observe(&original).unwrap();
        assert_eq!(before, observe(&snapshot()).unwrap());
        fs::write(&sample, b"new").unwrap();
        assert_eq!(observe(&original), Err(ReadError::Changed));
        let after = observe(&snapshot()).unwrap();
        assert_eq!(before.0, after.0);
        assert_ne!(before.1, after.1);
    }
}
