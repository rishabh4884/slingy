//! Python source uses the same input exclusions as project metadata.
use super::super::inputs::{Failure, Scope};
use super::super::{Report, Source};

const MAX_FILE: usize = 512 * 1024;
const TOTAL_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct Files<'a> {
    scope: Scope<'a>,
    remaining: usize,
}

impl<'a> Files<'a> {
    pub(super) fn new(source: &'a dyn Source, report: &Report) -> Result<Self, String> {
        Ok(Self {
            scope: Scope::new(source, report)?,
            remaining: TOTAL_BYTES,
        })
    }

    pub(super) fn present(&mut self, path: &str) -> Result<bool, String> {
        self.scope.present(path)
    }

    pub(super) fn read(&mut self, path: &str) -> Result<String, String> {
        self.scope
            .read(path, MAX_FILE, &mut self.remaining)
            .map_err(Failure::message)?
            .ok_or_else(|| "Python source changed during inspection".into())
    }
}
