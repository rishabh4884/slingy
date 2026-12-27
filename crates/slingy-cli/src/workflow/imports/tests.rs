use super::*;

#[test]
fn namespace_directories_never_identify_a_wheel_and_shared_files_appear_once() {
    let modules = ["ns.api", "ns.tools", "ns.Tools", "base.child", "base", "os"].map(String::from);
    let files = paths(&modules, |path| match path {
        "lib/site-packages/ns/api.py" => Some(0),
        "lib/site-packages/ns/tools/__init__.py" => Some(1),
        "lib/site-packages/base/__init__.py" => Some(2),
        "lib/site-packages/base/child.py" => Some(3),
        "lib/site-packages/ns.py" => panic!("parent module is not a package"),
        _ => None,
    });
    assert_eq!(
        files,
        BTreeMap::from([
            ("ns/api.py".into(), 0),
            ("ns/tools/__init__.py".into(), 1),
            ("base/__init__.py".into(), 2),
            ("base/child.py".into(), 3),
        ])
    );
}

#[test]
fn absent_matches_are_silent_and_large_results_have_a_visible_limit() {
    let mut out = Vec::new();
    display(
        &mut out,
        &[],
        &Runtime::Snapshot {
            rows: vec![],
            limited: false,
        },
    )
    .unwrap();
    assert!(out.is_empty());
    let rows: Vec<_> = (0..18)
        .map(|i| Match {
            path: format!("part{i}.py"),
            name: "pkg".into(),
            version: "1".into(),
        })
        .collect();
    display(&mut out, &rows, &Runtime::Unavailable).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.matches("pkg 1").count(), 16);
    assert!(text.contains("2 more matching files") && text.contains("loading unconfirmed"));
}

#[test]
fn names_prioritise_exact_imports_then_unique_parents_and_disclose_truncation() {
    let modules = ["pkg", "pkg.sub.api", "pkg.sub.io", "pkg.sub.tools.reader"].map(String::from);
    let (names, limited) = sample(&modules);
    assert_eq!(&names[..4], &modules);
    assert_eq!(&names[4..], &["pkg.sub", "pkg.sub.tools"]);
    assert!(!limited);
    let mut many: Vec<_> = (0..MAX_MODULES).map(|n| format!("m{n}")).collect();
    assert_eq!(sample(&many), (many.clone(), false));
    many[0] = "one.two".into();
    assert_eq!(sample(&many), (many.clone(), true));
    many.push("another".into());
    assert_eq!(sample(&many), (many[..MAX_MODULES].to_vec(), true));
}

fn observation(name: &str, before: Origin, after: Origin) -> Observation {
    Observation {
        module: name.into(),
        before,
        after,
    }
}

#[test]
fn a_present_name_only_supports_its_own_exact_wheel_path() {
    use Origin::*;
    let matches = [
        "one.py",
        "one/__init__.py",
        "one/two.py",
        "one/two/__init__.py",
        "sys.py",
        "weak.py",
    ]
    .map(|path| Match {
        path: path.into(),
        name: "dist".into(),
        version: "2".into(),
    });
    let rows = vec![
        observation("one", Absent, WheelPackage),
        observation("one.two", Absent, WheelModule),
        observation("sys", Builtin, Builtin),
        observation("weak", WheelModule, Unknown),
        observation("old", WheelModule, Absent),
        observation("frozen", Other, Frozen),
        observation("skip", Absent, Absent),
    ];
    let mut bytes = Vec::new();
    display(
        &mut bytes,
        &matches,
        &Runtime::Snapshot {
            rows,
            limited: false,
        },
    )
    .unwrap();
    let text = String::from_utf8(bytes).unwrap();
    assert_eq!(text.matches("reported after run").count(), 2);
    assert_eq!(text.matches("loading unconfirmed").count(), 4);
    for expected in [
        "one/__init__.py   ←   dist 2   ·   reported after run",
        "one/two.py   ←   dist 2   ·   reported after run",
        "sys   ·   already present   ·   built-in",
        "weak   ·   uncertain",
        "old   ·   absent after run",
        "frozen   ·   origin changed   ·   frozen",
        "skip   ·   absent both times",
    ] {
        assert!(text.contains(expected), "{text}");
    }
}

#[test]
fn hidden_rows_remain_available_for_matching_and_no_observation_means_no_claim() {
    use Origin::*;
    let matches = [Match {
        path: "last.py".into(),
        name: "pkg".into(),
        version: "2".into(),
    }];
    let mut rows: Vec<_> = (0..MAX_ROWS)
        .map(|n| observation(&format!("m{n}"), Absent, Other))
        .collect();
    rows.push(observation("last", Absent, WheelModule));
    let mut bytes = Vec::new();
    display(
        &mut bytes,
        &matches,
        &Runtime::Snapshot {
            rows,
            limited: true,
        },
    )
    .unwrap();
    let text = String::from_utf8(bytes).unwrap();
    assert_eq!(text.matches("appeared during run").count(), MAX_ROWS);
    assert!(text.contains("1 more sampled") && text.contains("stopped at 512"));
    assert!(text.contains("last.py   ←   pkg 2   ·   reported after run"));
    for (runtime, label) in [
        (Runtime::Legacy, "original worker"),
        (Runtime::Unavailable, "observations unavailable"),
    ] {
        let mut bytes = Vec::new();
        display(&mut bytes, &matches, &runtime).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains(label) && text.contains("loading unconfirmed"));
        assert!(!text.contains("reported after run"));
    }
}
