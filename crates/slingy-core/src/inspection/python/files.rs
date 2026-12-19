//! Only read candidate Python files below the selected root. A declaration
//! naming a data file or directory takes precedence over a source reference.
use super::super::{Report, Source, relative};
use std::collections::{BTreeMap, BTreeSet};

type Identity = (u64, u64);
const MAX_PATHS: usize = 8192;
const MAX_FILE: usize = 512 * 1024;
const TOTAL_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct Files<'a> {
    source: &'a dyn Source,
    inputs: BTreeSet<Identity>,
    paths: BTreeMap<String, Option<Identity>>,
    remaining: usize,
}

impl<'a> Files<'a> {
    pub(super) fn new(source: &'a dyn Source, report: &Report) -> Result<Self, String> {
        let mut files = Self {
            source,
            inputs: BTreeSet::new(),
            paths: BTreeMap::new(),
            remaining: TOTAL_BYTES,
        };
        for input in report
            .declarations
            .iter()
            .filter(|d| d.kind == "input")
            .flat_map(|d| &d.files)
            .filter(|f| f.present)
        {
            let id = files
                .identity(&input.path)?
                .ok_or("An input changed during inspection")?;
            files.inputs.insert(id);
        }
        Ok(files)
    }

    fn identity(&mut self, path: &str) -> Result<Option<Identity>, String> {
        if let Some(id) = self.paths.get(path) {
            return Ok(*id);
        }
        if self.paths.len() >= MAX_PATHS {
            return Err("Python inspection reached the path limit".into());
        }
        if !relative(path) {
            return Err("Unsupported Python source path".into());
        }
        let id = self.source.identity(path)?;
        self.paths.insert(path.to_owned(), id);
        Ok(id)
    }

    pub(super) fn present(&mut self, path: &str) -> Result<bool, String> {
        let Some(id) = self.identity(path)? else {
            return Ok(false);
        };
        if !self.inputs.is_empty() {
            if self.inputs.contains(&id) {
                return Err(
                    "The Python source is a declared input. Its contents were left unread".into(),
                );
            }
            for (end, _) in path.match_indices('/') {
                let parent = self
                    .identity(&path[..end])?
                    .ok_or("Source directory changed")?;
                if self.inputs.contains(&parent) {
                    return Err("The Python source is inside a declared input directory. Its contents were left unread".into());
                }
            }
        }
        Ok(true)
    }

    pub(super) fn read(&mut self, path: &str) -> Result<String, String> {
        let changed = "Python source changed during inspection";
        if !self.present(path)? || self.source.identity(path)? != self.paths[path] {
            return Err(changed.into());
        }
        let text = self
            .source
            .read(path, MAX_FILE.min(self.remaining))?
            .ok_or(changed)?;
        self.remaining -= text.len();
        if self.source.identity(path)? != self.paths[path] {
            return Err(changed.into());
        }
        Ok(text)
    }
}
