use super::*;

fn module(body: &str) -> Result<Document> {
    parse(&format!("module 1\n{body}"), true)
}

#[test]
fn tracks_comments_strings_and_references_across_line_endings() {
    let doc = parse(
        "slingy 1 # heading\r\nproject \"🪶#a\" include \"lib.slingy\"\r\n\
         task build { using @a, @b reading @one or @two run @tool \"\" }# end",
        false,
    )
    .unwrap();
    assert_eq!(doc.project.as_deref(), Some("🪶#a"));
    let path = &doc.includes[0];
    assert_eq!(
        (path.line, path.column, path.value.as_str()),
        (2, 23, "lib.slingy")
    );
    let task = &doc.items[0];
    assert_eq!((task.name.line, task.name.column), (3, 6));
    assert_eq!(task.fields["using"][0].column, 20);
    assert_eq!(task.fields["using"][1].value, "b");
    assert_eq!(task.fields["reading"][1].value, "two");
    assert_eq!(task.fields["run"].len(), 1);
    assert_eq!(task.fields["run"][0].value, "tool");
}

#[test]
fn root_and_module_headers_are_distinct() {
    assert!(parse("module 1", true).unwrap().project.is_none());
    assert!(parse("module 1", false).is_err());
    assert!(parse("slingy 1 project \"a\"", true).is_err());
    for s in [
        "slingy 2 project \"a\"",
        "slingy 01 project \"a\"",
        "slingy 1project \"a\"",
        "slingy 1 project\"a\"",
        "slingy 1 project \"a\"include \"b\"",
        "slingy 1 project \"a\" task a { run @b } include \"b\"",
        "slingy 1 project \"a\"\r",
        "slingy 1 project \"a\" }",
    ] {
        assert!(parse(s, false).is_err(), "{s}");
    }
}

#[test]
fn decodes_json_strings_without_expanding_expressions() {
    let doc = parse(r#"slingy 1 project "\uD83E\uDEB6\"$HOME""#, false).unwrap();
    assert_eq!(doc.project.as_deref(), Some("🪶\"$HOME"));
    for bad in [
        r#""\uD800""#,
        r#""\u0000""#,
        r#""\x42""#,
        "\"a\tb\"",
        "\"a\nb\"",
        "\"a",
    ] {
        assert!(parse(&format!("slingy 1 project {bad}"), false).is_err());
    }
}

#[test]
fn keeps_relationships_and_discards_sensitive_literals() {
    let doc = module(
        r#"
        secret key { from private "hidden-label" expose as "TOKEN" }
        settings defaults { "MODE" = "hidden-value" "COUNT"=2 "FLAG"=true }
        task serve {
            connecting @db requesting @key configured by @defaults
            run @server "hidden-argument"
        }
    "#,
    )
    .unwrap();
    assert!(!format!("{doc:?}").contains("hidden"));
    assert!(doc.items[0].fields.contains_key("from private"));
    assert_eq!(doc.items[2].fields["configured by"][0].value, "defaults");
}

#[test]
fn diagnostics_locate_bad_references_and_do_not_echo_input() {
    let error = module("task t {\n  using app\n}").unwrap_err();
    assert_eq!((error.line, error.column), (3, 9));
    assert!(error.message.contains('@'));
    let error = module("task t { run @tool \u{1b}[2Jhidden }").unwrap_err();
    assert!(!error.message.contains(['\u{1b}', '\n']));
    assert!(!error.message.contains("hidden"));
    assert!(
        module("task t { run @tool")
            .unwrap_err()
            .message
            .contains('}')
    );
}

#[test]
fn rejects_malformed_and_duplicate_fields() {
    for bad in [
        "task t { run @tool run @other }",
        "task t { using @a, run @b }",
        "task t { using @a or @b run @c }",
        "task t { run @tool \"a\"\"b\" }",
        "task t { run @tool\"a\" }",
        "task t { run @tool nested { } }",
        "task t { run @ }",
        "task T { run @tool }",
        "runtime lang { using \"x\" }",
        "packages p { using \"x\" from \"y\" locked \"z\" into @x }",
        "input a { from \"x\" from private \"y\" expose as \"Z\" }",
        "secret a { from \"x\" expose as \"Z\" }",
        "settings s { \"A\" = 1 \"\\u0041\" = 2 }",
        "settings s { \"A\" = 9007199254740992 }",
        "settings s { \"A\" = 01 }",
        "service s { using \"x\" version \"1\" storage private port auto ready within 0s }",
    ] {
        assert!(module(bad).is_err(), "{bad}");
    }
}

#[test]
fn assertions_have_kind_specific_grammar() {
    let check = |assertions: &str| {
        module(&format!(
            "check ok {{ for @task expect {assertions} timeout 1m }}"
        ))
    };
    for value in [
        r#"video "a" { codec "x" resolution 4 x 3 duration 3s within 5ms }"#,
        r#"http "/" { status 204 response within 1s }"#,
        r#"metric "m" { minimum -0.5 maximum 1.0 }"#,
    ] {
        check(value).unwrap();
    }
    for value in [
        r#"metric "m" {}"#,
        r#"metric "m" { minimum NaN }"#,
        r#"http "/" { status 600 }"#,
        r#"http "/" { status 200 status 404 }"#,
        r#"http "/" { response within 9007199254740991m }"#,
        r#"http "/" { response within 0001s }"#,
        r#"video "a" { status 200 }"#,
    ] {
        assert!(check(value).is_err(), "{value}");
    }
}

#[test]
fn check_hints_keep_typed_assertions_out_of_the_public_document() {
    let text = r#"module 1
        hardware fast { requires "compute" }
        check clip { for @job timeout 1m expect video "canary.mp4" {
            codec "canary-codec" resolution 1280 x 720 duration 2m within 3s
        } }
        check exact { for @job expect video "other" { duration 12ms } timeout 1m }
        check response { for @job expect http "/canary" {
            response within 750ms status 204
        } timeout 3s }
        check score { for @job expect metric "canary" {
            maximum 9.100 minimum -0.000001
        } timeout 2s }
    "#;
    let mut checks = BTreeMap::new();
    let doc = parse_with_hints(text, true, |name, hint| {
        let Hint::Check(value) = hint else {
            panic!("unexpected hint")
        };
        assert!(checks.insert(name.to_owned(), value).is_none());
    })
    .unwrap();
    assert_eq!(checks.len(), 4);
    assert_eq!(checks["clip"].subject, "canary.mp4");
    assert!(matches!(&checks["clip"].assertions, Assertions::Video {
        codec: Some(codec), resolution: Some((1280, 720)), duration: Some((120_000, 3000)),
    } if codec == "canary-codec"));
    assert!(matches!(
        checks["exact"].assertions,
        Assertions::Video {
            codec: None,
            resolution: None,
            duration: Some((12, 0)),
        }
    ));
    assert!(matches!(
        checks["response"].assertions,
        Assertions::Http {
            status: Some(204),
            response_ms: Some(750),
        }
    ));
    assert!(matches!(&checks["score"].assertions, Assertions::Metric {
        minimum: Some(min), maximum: Some(max),
    } if min == "-0.000001" && max == "9.100"));
    assert_eq!(doc.items[1].fields["timeout"][0].value, "1m");
    assert_eq!(doc.items[1].fields["expect"][0].value, "video");
    let public = parse(text, true).unwrap();
    for output in [
        format!("{doc:?}"),
        format!("{public:?}"),
        format!("{checks:?}"),
    ] {
        for hidden in ["canary", "1280", "750ms", "9.100", "0.000001"] {
            assert!(!output.contains(hidden));
        }
    }
}

#[test]
fn compare_bounds_without_rounding_or_revealing_their_values() {
    for (low, high) in [
        ("0.000000000000000000001", "0.000000000000000000002"),
        ("9007199254740991.1", "9007199254740991.11"),
        ("-10.000001", "-9.999"),
        ("-0.301", "-0.30"),
        ("-0.00001", "-0"),
        ("-0.00", "0.01"),
    ] {
        assert_eq!(compare_decimal(low, high), Some(Ordering::Less));
        assert_eq!(compare_decimal(high, low), Some(Ordering::Greater));
        for invalid in [
            format!("minimum {high} maximum {low}"),
            format!("maximum {low} minimum {high}"),
        ] {
            let err = module(&format!(
                r#"check score {{ for @job expect metric "canary" {{ {invalid} }} timeout 1s }}"#
            ))
            .unwrap_err();
            assert_eq!(err.message, "metric minimum exceeds maximum");
        }
    }
    for (a, b) in [("-0", "0.0000"), ("123", "123.0"), ("-1.20", "-1.2")] {
        assert_eq!(compare_decimal(a, b), Some(Ordering::Equal));
        module(&format!(
            r#"check score {{ for @job expect metric "m" {{ minimum {a} maximum {b} }} timeout 1s }}"#
        )).unwrap();
    }
}

#[test]
fn measured_values_and_timeouts_follow_literal_limits() {
    let tiny = format!("0.{}1", "0".repeat(65_533));
    assert_eq!(compare_decimal("0", &tiny), Some(Ordering::Less));
    for invalid in [
        "NaN",
        "inf",
        "-Infinity",
        "",
        "+1",
        " 1",
        "1\n",
        "1.0 ",
        "01",
        "1.",
        ".1",
        "-.1",
        "--1",
        "0.1.2",
        "1e3",
        "9007199254740992",
        &format!("{tiny}1"),
    ] {
        assert_eq!(compare_decimal(invalid, "1"), None);
        assert_eq!(compare_decimal("1", invalid), None);
    }
    assert_eq!(milliseconds("1ms"), Some(1));
    assert_eq!(milliseconds("6s"), Some(6000));
    assert_eq!(milliseconds("1m"), Some(60_000));
    assert_eq!(
        milliseconds("9007199254740991ms"),
        Some(9_007_199_254_740_991)
    );
    for invalid in [
        "",
        "0ms",
        "-1s",
        " 1s",
        "1s ",
        "1h",
        "1.5s",
        "02s",
        "9007199254740992ms",
        "9007199254740991m",
    ] {
        assert_eq!(milliseconds(invalid), None);
    }
}

#[test]
fn incomplete_recording_is_root_only_and_cannot_confuse_stale_and_partial() {
    let root = |body: &str| {
        parse(
            &format!("slingy 1 project \"p\" recording current {{ {body} }}"),
            false,
        )
    };
    let doc = root(r#"status "partial" outdated @tool reason "missing""#).unwrap();
    assert_eq!(doc.items[0].fields["outdated"][0].value, "tool");
    assert!(root(r#"status "stale" reason "unavailable""#).is_ok());
    assert!(root(r#"status "partial" reason "missing""#).is_err());
    assert!(root(r#"status "stale" outdated @tool reason "missing""#).is_err());
    assert!(module(r#"recording current { status "stale" reason "missing" }"#).is_err());
}

#[test]
fn limits_are_checked_before_expansion() {
    assert!(module(&"include \"part\" ".repeat(MAX_INCLUDES + 1)).is_err());
    assert!(module(&format!("task {} {{ run @a }}", "x".repeat(65))).is_err());
    let arg = |n| module(&format!("task t {{ run @a \"{}\" }}", "x".repeat(n)));
    // The byte limit includes both quote marks.
    assert!(arg(65_534).is_ok());
    assert!(arg(65_535).unwrap_err().message.contains("64 KiB"));
    assert!(
        module(&format!(
            "task t {{ using {} @a run @b }}",
            "@x,".repeat(MAX_ENTRIES)
        ))
        .is_err()
    );
}
