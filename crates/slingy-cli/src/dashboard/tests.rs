use super::*;
use crate::Command;

#[test]
fn registration_and_previous_verification_are_distinct_from_current_files() {
    let menu = |state, page| project_menu("fixture", "present", &state, page);
    assert!(menu(Err(HistoryIssue::Unregistered), 0).contains("Unregistered"));
    assert!(!menu(Err(HistoryIssue::Unavailable), 0).contains("Unregistered"));
    let empty = menu(
        Ok(Main {
            active: None,
            bags: None,
        }),
        0,
    );
    assert!(empty.contains("Registered") && empty.contains("No verified checkpoint"));
    assert!(!empty.contains("Create Bag"));

    let state = || {
        Ok(Main {
            active: Some(4),
            bags: Some((1..=6).map(|i| format!("trial-{i}")).collect()),
        })
    };
    let first = menu(state(), 0);
    assert!(first.contains("Active H4 verified previously"));
    assert!(first.contains("[5] trial-5") && !first.contains("trial-6"));
    let last = menu(state(), 1);
    assert!(last.contains("[1] trial-6") && !last.contains("trial-5"));
    let names = state().unwrap().bags.unwrap();
    assert_eq!(listed(&names, 0).len(), 5);
    assert_eq!(listed(&names, 1), ["trial-6"]);
    assert!(listed(&names, 2).is_empty());
}

#[test]
fn bag_commands_never_fall_through_to_main_or_start_a_shell() {
    let bag = |key| route(key, Some("trial"), true, "");
    for key in ["h", "A", "i", "C", "c", "dashboard", "sh", "run", "p;run"] {
        assert!(bag(key).is_err());
    }
    for key in ["t", "s", "d", "v"] {
        let (target, options) = bag(key).unwrap();
        assert!(matches!(target, Target::Files(_)));
        assert!(matches!(
            options.action,
            Some(Command::Inspect | Command::Validate | Command::Show)
        ));
    }
    for (key, action) in [("f", "diff"), ("w", "path")] {
        let (target, command) = bag(key).unwrap();
        assert!(matches!(target, Target::Report(_)));
        assert_eq!(command.bag, [action, "trial"]);
    }
    // The menu becomes available with the CLI grammar for one-off checks.
    let available = parse(&["bag", "check", "trial", "--preview"]).is_ok();
    assert_eq!(bag_menu("trial").contains("Check preview"), available);
    for key in ["p", "R"] {
        let result = bag(key);
        assert_eq!(result.is_ok(), available);
        if let Ok((target, command)) = result {
            assert_eq!(command.action, Some(Command::Bag));
            assert_eq!(command.bag, ["check", "trial"]);
            assert_eq!(command.preview, key == "p");
            assert_eq!(matches!(target, Target::Approval), key == "R");
        }
    }
}

#[test]
fn actions_reuse_the_foreground_command_and_names_cannot_inject_flags() {
    for key in ["c", "C"] {
        for name in [
            "--help",
            "--preview",
            "--",
            "-V",
            "main",
            "a b",
            "a\nb",
            "a/../b",
        ] {
            assert!(route(key, None, true, name).is_err());
        }
        let (target, command) = route(key, None, true, "trial").unwrap();
        assert_eq!(command.bag, ["create", "trial"]);
        assert_eq!(command.bag_source.as_deref(), Some("main"));
        let (_, copy) = route(key, Some("source"), true, "trial").unwrap();
        assert_eq!(copy.bag_source.as_deref(), Some("source"));
        assert_eq!(copy.bag, ["create", "trial"]);
        assert!(route(key, Some("source"), true, "source").is_err());
        assert_eq!(command.preview, key == "c");
        assert_eq!(matches!(target, Target::Approval), key == "C");
    }
    for (key, action) in [("A", Command::Init), ("R", Command::Run)] {
        let (target, command) = route(key, None, key == "R", "").unwrap();
        assert!(matches!(target, Target::Approval));
        assert_eq!(command.action, Some(action));
        assert!(!command.preview && !command.json && !command.non_interactive);
    }
}

#[test]
fn untrusted_results_and_names_cannot_control_the_terminal() {
    let hostile = "\x1b]52;c;secret\x07\r\u{202e}\x1b[2J";
    let mut capture = Capture::default();
    write!(capture, "{hostile}").unwrap();
    capture.write_all(&vec![b'x'; 65536]).unwrap();
    writeln!(capture, "private_tail").unwrap();
    let excerpt = capture.text(false);
    assert!(excerpt.contains("View limited") && !excerpt.contains("private_tail"));
    for text in [excerpt, bag_menu(hostile)] {
        assert!(!text.contains(['\r', '\x1b', '\x07', '\u{202e}']));
    }
}
