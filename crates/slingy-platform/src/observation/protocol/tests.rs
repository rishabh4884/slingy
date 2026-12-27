use super::*;
use std::io::{self, Write};
use std::process::{Command, Stdio};

#[test]
fn bounded_unique_absolute_names() {
    for name in [
        "",
        ".local",
        "x..y",
        "x.",
        "x/y",
        "x-y",
        "x.1",
        "1x",
        "a\nsecret",
        "x\0",
        "café",
        &"a".repeat(257),
        &["a"; 33].join("."),
    ] {
        assert_eq!(
            Request::new(&[name.into()]).unwrap_err(),
            WorkerError::InvalidJob
        );
    }
    assert_eq!(
        Request::new(&["a".into(), "a".into()]).unwrap_err(),
        WorkerError::InvalidJob
    );
    let request = Request::new(&["_x.Y2".into(), "_x.y2".into()]).unwrap();
    assert_eq!(request.frame(), b"\0\0\0\x0b_x.Y2\n_x.y2");
    assert!(!format!("{request:?}").contains("_x"));
    assert!(Request::new(&[["a"; 32].join(".")]).is_ok());
}

#[test]
fn zero_and_maximum_frames() {
    let empty = Request::new(&[]).unwrap();
    assert_eq!(empty.frame(), [0; 4]);
    assert_eq!(empty.decode(b"MOD1\0\0"), Some(Vec::new()));
    let mut names: Vec<_> = (0..MAX_MODULES).map(|n| format!("n{n:0255}")).collect();
    let request = Request::new(&names).unwrap();
    let frame = request.frame();
    let length = MAX_MODULES * 257 - 1;
    assert_eq!(frame.len(), 4 + length);
    assert_eq!(frame[..4], (length as u32).to_be_bytes());
    let mut report = b"MOD1\x02\0".to_vec();
    report.resize(MAX_REPORT_BYTES, 0);
    assert_eq!(request.decode(&report).unwrap().len(), MAX_MODULES);
    names.push("extra".into());
    assert_eq!(Request::new(&names).unwrap_err(), WorkerError::InvalidJob);
}

#[test]
fn only_complete_reports_are_decoded_in_requested_order() {
    let request = Request::new(&["zz_private".into(), "aa_private".into()]).unwrap();
    let report = b"MOD1\0\x02\x01\0\x01\x03";
    let observations = request.decode(report).unwrap();
    assert_eq!(observations[0].module, "zz_private");
    assert_eq!(observations[0].before, Origin::Builtin);
    assert_eq!(observations[0].after, Origin::Builtin);
    assert_eq!(observations[1].module, "aa_private");
    assert_eq!(observations[1].before, Origin::Absent);
    assert_eq!(observations[1].after, Origin::WheelModule);
    assert!(!format!("{observations:?}").contains("_private"));
    for n in 0..report.len() {
        assert!(request.decode(&report[..n]).is_none());
    }
    for (index, byte) in [(0, b'X'), (3, b'2'), (5, 3), (6, 7), (9, 255)] {
        let mut invalid = *report;
        invalid[index] = byte;
        assert!(request.decode(&invalid).is_none());
    }
    let mut extra = report.to_vec();
    extra.push(0);
    assert!(request.decode(&extra).is_none());
}

#[test]
fn snapshot_reads_only_plain_metadata_and_keeps_script_bytes_intact() -> io::Result<()> {
    use Origin::*;
    let cases = [
        ("sys", Builtin, Builtin),
        ("missing", Absent, Absent),
        ("negative", Absent, Unknown),
        ("demo", Absent, WheelPackage),
        ("demo.api", Absent, WheelModule),
        ("outside", Absent, Other),
        ("mismatch", Absent, Unknown),
        ("alias", Absent, Unknown),
        ("frozen", Absent, Frozen),
        ("lazy", Absent, Unknown),
        ("proxy", Absent, Unknown),
        ("spec_proxy", Absent, Unknown),
        ("path_proxy", Absent, Unknown),
    ];
    let names: Vec<_> = cases.iter().map(|(name, _, _)| name.to_string()).collect();
    let request = Request::new(&names).unwrap();
    // Fixed interpreter probe with no actual filesystem dependencies.
    let probe = r#"
names = read_modules(sys.stdin.buffer.read)
assert sys.stdin.buffer.read() == b'end'
library = '/private/library'
before = snapshot(names, library)
def install(name, path):
    module = type(sys)(name)
    module.__file__ = path
    module.__spec__ = type(sys.__spec__)(name, None, origin=path)
    sys.modules[name] = module
    return module

class Proxy:
    def __getattribute__(self, key):
        raise SystemExit(2)
    def __eq__(self, value):
        raise SystemExit(3)
class Lazy(type(sys)):
    def __getattribute__(self, key):
        raise SystemExit(4)

sys.modules['negative'] = None
install('demo', library + '/demo/__init__.py')
install('demo.api', library + '/demo/api.py')
install('outside', library + '2/outside.py')
install('mismatch', library + '/mismatch.py').__file__ = '/mismatch.py'
install('alias', library + '/alias.py').__spec__.name = 'renamed'
install('frozen', 'frozen')
sys.modules['lazy'] = Lazy('lazy')
sys.modules['proxy'] = Proxy()
install('spec_proxy', 'built-in').__spec__ = Proxy()
install('path_proxy', 'path').__file__ = Proxy()
report_modules(1, names, before, library)
del sys.modules['lazy'], sys.modules['proxy']
"#;
    let mut child = Command::new("/usr/bin/python3")
        .current_dir("/")
        .env_clear()
        .args(["-I", "-S", "-B", "-c"])
        .arg(format!("{SNAPSHOT}\n{probe}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = request.frame();
    input.extend_from_slice(b"end");
    child.stdin.take().unwrap().write_all(&input)?;
    let output = child.wait_with_output()?;
    assert!(output.status.success(), "probe exited {}", output.status);
    let observations = request.decode(&output.stdout).unwrap();
    for (item, (name, before, after)) in observations.iter().zip(cases) {
        assert_eq!(item.module, name);
        assert_eq!((item.before, item.after), (before, after), "{name}");
    }
    Ok(())
}
