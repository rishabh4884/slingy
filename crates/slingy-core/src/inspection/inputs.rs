//! Shared read boundary for native metadata and Python source. An input
//! declaration wins even when a different spelling or role refers to it.
use super::{Report, Source, relative};
use std::collections::{BTreeMap, BTreeSet};

type Identity = (u64, u64);
const MAX_PATHS: usize = 8192;

pub(super) enum Failure {
    Input,
    Read(String),
}

impl From<String> for Failure {
    fn from(reason: String) -> Self {
        Self::Read(reason)
    }
}

impl Failure {
    pub(super) fn message(self) -> String {
        match self {
            Self::Input => "Skipped a declared input or a file within it".into(),
            Self::Read(reason) => reason,
        }
    }
}

pub(super) struct Scope<'a> {
    source: &'a dyn Source,
    names: BTreeSet<String>,
    inputs: BTreeSet<Identity>,
    paths: BTreeMap<String, Result<Option<Identity>, String>>,
}

impl<'a> Scope<'a> {
    pub(super) fn new(source: &'a dyn Source, report: &Report) -> Result<Self, String> {
        let mut scope = Self {
            source,
            names: BTreeSet::new(),
            inputs: BTreeSet::new(),
            paths: BTreeMap::new(),
        };
        for input in report
            .declarations
            .iter()
            .filter(|d| d.kind == "input")
            .flat_map(|d| &d.files)
        {
            // Reserve missing names too. A later file appearing at this path
            // must not become a source candidate during the same inspection.
            scope.names.insert(input.path.clone());
            if let Some(id) = scope.identity(&input.path)? {
                scope.inputs.insert(id);
            } else if input.present {
                return Err("An input changed during inspection".into());
            }
        }
        Ok(scope)
    }

    fn identity(&mut self, path: &str) -> Result<Option<Identity>, String> {
        if let Some(result) = self.paths.get(path) {
            return result.clone();
        }
        if self.paths.len() >= MAX_PATHS {
            return Err("Inspection reached the path limit".into());
        }
        if !relative(path) {
            return Err("Unsupported project path".into());
        }
        let result = self.source.identity(path);
        self.paths.insert(path.to_owned(), result.clone());
        result
    }

    fn candidate(&mut self, path: &str) -> Result<Option<Identity>, Failure> {
        if !self.names.is_empty() {
            // Check parents first so even lookup of a child never needs to
            // descend into a known input directory.
            for prefix in path
                .match_indices('/')
                .map(|(end, _)| &path[..end])
                .chain([path])
            {
                if self.names.contains(prefix) {
                    return Err(Failure::Input);
                }
                let Some(id) = self.identity(prefix)? else {
                    return Ok(None);
                };
                if self.inputs.contains(&id) {
                    return Err(Failure::Input);
                }
            }
        }
        Ok(self.identity(path)?)
    }

    pub(super) fn present(&mut self, path: &str) -> Result<bool, String> {
        self.candidate(path)
            .map(|id| id.is_some())
            .map_err(Failure::message)
    }

    pub(super) fn read(
        &mut self,
        path: &str,
        limit: usize,
        remaining: &mut usize,
    ) -> Result<Option<String>, Failure> {
        let Some(expected) = self.candidate(path)? else {
            return Ok(None);
        };
        let changed = || Failure::Read("Project file changed during inspection".into());
        if self.source.identity(path)? != Some(expected) {
            return Err(changed());
        }
        // A failed read can consume the entire allowance before UTF-8 or
        // stability checks fail. Only refund unused bytes on success.
        let allowance = limit.min(*remaining);
        if allowance == 0 {
            return Err(Failure::Read("Inspection reached the byte limit".into()));
        }
        *remaining -= allowance;
        let text = self.source.read(path, allowance)?.ok_or_else(changed)?;
        *remaining += allowance.saturating_sub(text.len());
        if self.source.identity(path)? != Some(expected) {
            return Err(changed());
        }
        Ok(Some(text))
    }
}
