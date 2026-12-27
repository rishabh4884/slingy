//! Only the controller selects names. The worker returns two bounded rows
//! of tags in that order. An incomplete row, an extra byte or an unknown
//! tag invalidates the entire observation, without reinterpreting stdout.
use crate::python_worker::WorkerError;
use std::collections::BTreeSet;
use std::fmt;

pub const MAX_MODULES: usize = 512;
const MAGIC: &[u8; 4] = b"MOD1";
const HEADER: usize = MAGIC.len() + 2;
pub const MAX_REPORT_BYTES: usize = HEADER + 2 * MAX_MODULES;

/// The origin reported in the interpreter's module table at one instant.
/// Wheel origins describe matching import paths. Confirm the corresponding
/// file in the held generation before attributing it to a distribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Absent,
    Builtin,
    Frozen,
    WheelModule,
    WheelPackage,
    Other,
    Unknown,
}

impl Origin {
    fn decode(tag: u8) -> Option<Self> {
        Some(match tag {
            0 => Self::Absent,
            1 => Self::Builtin,
            2 => Self::Frozen,
            3 => Self::WheelModule,
            4 => Self::WheelPackage,
            5 => Self::Other,
            6 => Self::Unknown,
            _ => return None,
        })
    }
}

#[derive(PartialEq, Eq)]
pub struct Observation {
    pub module: String,
    pub before: Origin,
    pub after: Origin,
}

pub(super) struct Request {
    names: Vec<String>,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Request [private]")
    }
}

impl fmt::Debug for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Observation [private]")
    }
}

impl Request {
    pub(super) fn new(modules: &[String]) -> Result<Self, WorkerError> {
        let mut seen = BTreeSet::new();
        if modules.len() > MAX_MODULES
            || modules
                .iter()
                .any(|name| !slingy_core::native::python_module(name) || !seen.insert(name))
        {
            return Err(WorkerError::InvalidJob);
        }
        Ok(Self {
            names: modules.to_vec(),
        })
    }

    /// Prefix the worker's existing script frame. No names go on argv.
    pub(super) fn frame(&self) -> Vec<u8> {
        let body = self.names.join("\n");
        let mut frame = Vec::with_capacity(4 + body.len());
        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
        frame.extend_from_slice(body.as_bytes());
        frame
    }

    pub(super) fn decode(&self, bytes: &[u8]) -> Option<Vec<Observation>> {
        let count = self.names.len();
        if bytes.len() != HEADER + count * 2
            || !bytes.starts_with(MAGIC)
            || u16::from_be_bytes([bytes[4], bytes[5]]) as usize != count
        {
            return None;
        }
        let (before, after) = bytes[HEADER..].split_at(count);
        self.names
            .iter()
            .enumerate()
            .map(|(i, module)| {
                Some(Observation {
                    module: module.clone(),
                    before: Origin::decode(before[i])?,
                    after: Origin::decode(after[i])?,
                })
            })
            .collect()
    }
}

// Capture the ordinary CPython dictionary descriptors before project code
// can register module proxies or lazy attribute hooks. Inspect only exact
// module and spec objects and strings, without loading or resolving paths.
// The table is mutable by the trusted script, so this is diagnostic only.
pub(super) const SNAPSHOT: &str = r#"
import os, sys

def read_modules(take):
    prefix = take(4)
    if len(prefix) != 4:
        raise SystemExit(1)
    size = int.from_bytes(prefix, 'big')
    if size > 512 * 257 - 1:
        raise SystemExit(1)
    if not size:
        return ()
    body = take(size)
    if len(body) != size:
        raise SystemExit(1)
    names = tuple(body.decode('ascii').split('\n'))
    if len(names) > 512 or len(set(names)) != len(names):
        raise SystemExit(1)
    for name in names:
        if len(name) > 256 or name.count('.') >= 32 or not all(p.isidentifier() for p in name.split('.')):
            raise SystemExit(1)
    return names

# Even a plain dict can invoke application equality hooks on lookup.
# Only read exact strings from bounded, ordinary metadata dictionaries.
def _plain(mapping, limit, type=type, dict=dict, str=str, len=len):
    if type(mapping) is not dict or len(mapping) > limit:
        return False
    for key in mapping:
        if type(key) is not str:
            return False
    return True

def _origin(name, module, library, module_type=type(sys), spec_type=type(sys.__spec__),
            type=type, str=str,
            module_dict=type(sys).__dict__['__dict__'].__get__,
            spec_dict=type(sys.__spec__).__dict__['__dict__'].__get__):
    if type(module) is not module_type:
        return 6
    fields = module_dict(module)
    if not _plain(fields, 4096):
        return 6
    spec = fields.get('__spec__')
    if type(spec) is not spec_type:
        return 6
    metadata = spec_dict(spec)
    if not _plain(metadata, 128):
        return 6
    identity = metadata.get('name')
    origin = metadata.get('origin')
    if type(identity) is not str or identity != name or type(origin) is not str:
        return 6
    if origin == 'built-in':
        return 1
    if origin == 'frozen':
        return 2
    path = fields.get('__file__')
    if type(path) is not str or not path or path != origin:
        return 6
    if library:
        stem = library + '/' + name.replace('.', '/')
        if path == stem + '.py':
            return 3
        if path == stem + '/__init__.py':
            return 4
    return 5

def snapshot(names, library, system=sys.__dict__, classify=_origin,
             len=len, bytes=bytes, bytearray=bytearray):
    modules = system.get('modules') if _plain(system, 4096) else None
    if not _plain(modules, 8192):
        return b'\x06' * len(names)
    row = bytearray()
    for name in names:
        try:
            row.append(classify(name, modules[name], library) if name in modules else 0)
        except Exception:
            row.append(6)
    return bytes(row)

def report_modules(events, names, before, library, capture=snapshot, write=os.write, len=len):
    after = capture(names, library)
    frame = b'MOD1' + len(names).to_bytes(2, 'big') + before + after
    while frame:
        n = write(events, frame)
        if n <= 0:
            raise OSError()
        frame = frame[n:]
"#;

#[cfg(test)]
mod tests;
