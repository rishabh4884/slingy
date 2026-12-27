use super::super::cloning::{Backend, Destination, by_name, into_empty};
use super::*;
use std::io::Write;
use std::os::unix::fs::FileExt;

fn opt_in<'a>(store: &'a SetupStore<'a>, checkout: &'a ProjectLocation) -> CaptureProposal<'a> {
    store
        .review_capture_with(
            checkout,
            CaptureLimits::default(),
            CaptureMethod::CloneOrCopy,
            &RUN,
        )
        .unwrap()
}

#[test]
fn duplicate_payloads_pay_full_cost_and_remain_independently_writable() {
    use rustix::fs::{Mode, OFlags, openat};
    use std::time::{Duration, UNIX_EPOCH};

    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let main = checkout.normalized_path();
    directory(&main.join("sub"));
    let data = [0xff; 8193];
    let first = main.join("payload");
    let second = main.join("sub/payload");
    for (path, seconds) in [(&first, 1000), (&second, 2000)] {
        write(path, data);
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        File::open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }
    let default = review(&store, &checkout);
    assert_eq!(default.method(), CaptureMethod::Copy);
    let cost = default.report().space.required_bytes;
    let baseline = default.copy_approved(&RUN).unwrap();
    let counts = baseline.transfers();
    assert_eq!((counts.cloned_files, counts.copied_files), (0, 3));

    let proposal = opt_in(&store, &checkout);
    assert_eq!(proposal.method(), CaptureMethod::CloneOrCopy);
    assert_eq!(proposal.clone_candidates(), 1);
    assert_eq!(proposal.report().space.required_bytes, cost);
    assert_eq!(
        proposal.report().bytes,
        (DEFINITION.len() + 2 * data.len()) as u64
    );
    let capture = proposal.copy_approved(&RUN).unwrap();
    let counts = capture.transfers();
    eprintln!("Private capture   {counts:?}");
    assert!(matches!(
        (counts.cloned_files, counts.copied_files),
        (1, 2) | (0, 3)
    ));

    let dest = capture.directory();
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let sub = openat(dest, "sub", crate::READ | OFlags::DIRECTORY, Mode::empty()).unwrap();
    let a = File::from(openat(dest, "payload", flags, Mode::empty()).unwrap());
    let b = File::from(openat(&sub, "payload", flags, Mode::empty()).unwrap());
    let mut inodes = std::collections::BTreeSet::new();
    for (path, file) in [(&first, &a), (&second, &b)] {
        let source = path.metadata().unwrap();
        let copy = file.metadata().unwrap();
        assert_eq!(copy.mode() & 0o7777, 0o700);
        assert_eq!(copy.modified().unwrap(), source.modified().unwrap());
        for meta in [source, copy] {
            assert_eq!(meta.nlink(), 1);
            assert!(inodes.insert(meta.ino()));
        }
    }
    let mut read = [0; 8193];
    write(&first, b"main");
    a.read_exact_at(&mut read, 0).unwrap();
    assert_eq!(read, data);
    a.write_all_at(b"seed", 4094).unwrap();
    b.read_exact_at(&mut read, 0).unwrap();
    assert_eq!(read, data);
    b.write_all_at(b"edit", 4094).unwrap();
    a.read_exact_at(&mut read, 0).unwrap();
    assert_eq!(&read[4094..4098], b"seed");
    assert_eq!(fs::read(first).unwrap(), b"main");
    assert_eq!(fs::read(second).unwrap(), data);
}

#[test]
fn matching_size_alone_empty_files_and_different_execute_bits_do_not_qualify() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let main = checkout.normalized_path();
    for (name, data) in [("a", ""), ("b", ""), ("c", "aa"), ("d", "ab"), ("e", "aa")] {
        write(&main.join(name), data);
    }
    fs::set_permissions(main.join("e"), fs::Permissions::from_mode(0o700)).unwrap();
    let proposal = opt_in(&store, &checkout);
    assert_eq!(proposal.clone_candidates(), 0);
    let capture = proposal.copy_approved(&RUN).unwrap();
    let counts = capture.transfers();
    assert_eq!((counts.cloned_files, counts.copied_files), (0, 6));
}

#[test]
fn cancellation_and_a_same_size_edit_stop_duplicate_capture() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let second = checkout.normalized_path().join("also");
    write(&second, DEFINITION);
    let stop = AtomicBool::new(true);
    assert_eq!(
        opt_in(&store, &checkout).copy_approved(&stop).unwrap_err(),
        Error::Cancelled
    );
    let proposal = opt_in(&store, &checkout);
    assert_eq!(proposal.clone_candidates(), 1);
    write(&second, DEFINITION.replace("private", "changed"));
    assert_eq!(proposal.copy_approved(&RUN).unwrap_err(), Error::Changed);
}

#[test]
fn unsupported_native_operations_fall_back_to_a_verified_copy_on_a_fresh_target() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let main = checkout.normalized_path();
    write(&main.join("same"), DEFINITION);
    let backends: [Backend; 2] = [
        |_, input, parent, name| by_name(input, parent, name, || Err(Errno::NOTSUP)),
        |_, input, parent, name| into_empty(input, parent, name, |_| Err(Errno::NOTTY)),
    ];
    for backend in backends {
        let proposal = opt_in(&store, &checkout);
        let published = proposal.main.staging.normalized_path().join(&proposal.name);
        let draft = proposal.prepare_with(&RUN, backend).unwrap();
        let capture = draft.publish(&RUN).unwrap();
        assert_eq!(
            capture.transfers(),
            CaptureTransfers {
                cloned_files: 0,
                copied_files: 2
            }
        );
        let second = published.join("same");
        assert_eq!(fs::read_to_string(&second).unwrap(), DEFINITION);
        write(&second, "edit");
        assert_eq!(
            fs::read_to_string(published.join(".slingy")).unwrap(),
            DEFINITION
        );
        assert_eq!(fs::read_to_string(main.join("same")).unwrap(), DEFINITION);
    }
}

// Exercise both native calling conventions even on a host without reflinks.
// The simulated successful call writes fixture bytes to the fresh inode.
#[test]
fn a_mixed_result_counts_only_successful_calls_from_the_private_seed() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    for name in ["a", "b", "c"] {
        write(&checkout.normalized_path().join(name), DEFINITION);
    }
    let proposal = opt_in(&store, &checkout);
    assert_eq!(proposal.clone_candidates(), 3);
    let draft = proposal
        .prepare_with(&RUN, |seed, input, parent, name| {
            let (first, _) = disk::open(parent, ".slingy", None).unwrap();
            assert_eq!(
                first.metadata().unwrap().ino(),
                seed.metadata().unwrap().ino()
            );
            let mut bytes = [0; DEFINITION.len()];
            seed.read_exact_at(&mut bytes, 0).unwrap();
            match name {
                "a" => into_empty(input, parent, name, |mut file| {
                    file.write_all(&bytes).unwrap();
                    Ok(())
                }),
                "b" => by_name(input, parent, name, || {
                    input
                        .create(parent, name)
                        .unwrap()
                        .write_all(&bytes)
                        .unwrap();
                    Ok(())
                }),
                "c" => into_empty(input, parent, name, |_| Err(Errno::NOTSUP)),
                _ => panic!("unexpected clone source"),
            }
        })
        .unwrap();
    let capture = draft.publish(&RUN).unwrap();
    assert_eq!(
        capture.transfers(),
        CaptureTransfers {
            cloned_files: 2,
            copied_files: 2
        }
    );
}

#[test]
fn a_changed_private_seed_stops_before_fallback_writes() {
    use rustix::fs::{Mode, OFlags, openat};

    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    write(&checkout.normalized_path().join("same"), DEFINITION);
    let proposal = opt_in(&store, &checkout);
    let parent = proposal.main.staging.normalized_path();
    let result = proposal.prepare_with(&RUN, |_, input, parent, name| {
        into_empty(input, parent, name, |_| {
            let flags = OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let seed = File::from(openat(parent, ".slingy", flags, Mode::empty()).unwrap());
            seed.set_len(1).unwrap();
            Err(Errno::NOTSUP)
        })
    });
    assert!(matches!(result, Err(Error::Changed)));
    assert_eq!(
        parent
            .join(&proposal.draft)
            .join("same")
            .metadata()
            .unwrap()
            .len(),
        0
    );
    assert!(!parent.join(&proposal.name).exists());
    assert_eq!(
        fs::read_to_string(checkout.normalized_path().join(".slingy")).unwrap(),
        DEFINITION
    );
}

#[test]
fn failed_or_ambiguous_clones_never_publish_or_overwrite_an_entry() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    write(&checkout.normalized_path().join("same"), DEFINITION);
    let failures: [(Backend, Error, Option<&str>); 5] = [
        (
            |_, input, parent, name| by_name(input, parent, name, || Err(Errno::ACCESS)),
            Error::Storage,
            None,
        ),
        (
            |_, input, parent, name| into_empty(input, parent, name, |_| Err(Errno::NOSPC)),
            Error::Storage,
            Some(""),
        ),
        (
            |_, input, parent, name| {
                by_name(input, parent, name, || {
                    let mut new = input.create(parent, name).unwrap();
                    new.write_all(b"preserve").unwrap();
                    Err(Errno::NOTSUP)
                })
            },
            Error::Occupied,
            Some("preserve"),
        ),
        (
            |_, input, parent, name| {
                into_empty(input, parent, name, |mut file| {
                    file.write_all(b"partial").unwrap();
                    Err(Errno::OPNOTSUPP)
                })
            },
            Error::Changed,
            Some("partial"),
        ),
        (
            |_, input, parent, name| {
                into_empty(input, parent, name, |mut file| {
                    file.write_all(b"partial").unwrap();
                    Err(Errno::IO)
                })
            },
            Error::Storage,
            Some("partial"),
        ),
    ];
    for (backend, expected, remaining) in failures {
        let proposal = opt_in(&store, &checkout);
        let parent = proposal.main.staging.normalized_path();
        let result = proposal
            .prepare_with(&RUN, backend)
            .and_then(|draft| draft.publish(&RUN));
        assert_eq!(result.unwrap_err(), expected);
        assert!(!parent.join(&proposal.name).exists());
        let file = parent.join(&proposal.draft).join("same");
        match remaining {
            None => assert!(!file.exists()),
            Some(contents) => assert_eq!(fs::read_to_string(file).unwrap(), contents),
        }
    }
}

#[test]
fn a_reported_success_still_needs_a_distinct_inode_and_the_reviewed_digest() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    write(&checkout.normalized_path().join("same"), DEFINITION);
    let backends: [Backend; 2] = [
        |seed, _, _, _| Ok(Destination::Cloned(seed.try_clone().unwrap())),
        |_, input, parent, name| {
            into_empty(input, parent, name, |mut file| {
                file.write_all(DEFINITION.replace("private", "changed").as_bytes())
                    .unwrap();
                Ok(())
            })
        },
    ];
    for backend in backends {
        let proposal = opt_in(&store, &checkout);
        let parent = proposal.main.staging.normalized_path();
        let result = proposal
            .prepare_with(&RUN, backend)
            .and_then(|draft| draft.publish(&RUN));
        assert_eq!(result.unwrap_err(), Error::Changed);
        assert!(!parent.join(&proposal.name).exists());
    }
}

#[test]
fn a_full_copy_shortfall_stops_before_the_first_clone_or_draft() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    write(&checkout.normalized_path().join("same"), DEFINITION);
    let proposal = store
        .review_capture_with(
            &checkout,
            CaptureLimits {
                reserve_bytes: 1 << 62,
                ..CaptureLimits::default()
            },
            CaptureMethod::CloneOrCopy,
            &RUN,
        )
        .unwrap();
    assert_eq!(proposal.clone_candidates(), 1);
    let parent = proposal.main.staging.normalized_path();
    assert!(matches!(
        proposal.prepare_with(&RUN, |_, _, _, _| panic!("over budget")),
        Err(Error::Shortfall(_))
    ));
    assert_eq!(fs::read_dir(parent).unwrap().count(), 0);
}

#[test]
fn only_the_largest_repeated_groups_are_eligible_for_a_pinned_descriptor() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let main = checkout.normalized_path();
    for size in 1..=33 {
        for prefix in ["a", "b"] {
            write(&main.join(format!("{prefix}{size}")), vec![0; size]);
        }
    }
    let proposal = opt_in(&store, &checkout);
    assert_eq!(proposal.clone_candidates(), 32);
    let draft = proposal
        .prepare_with(&RUN, |seed, input, parent, name| {
            assert!(input.size() > 1);
            assert_eq!(seed.metadata().unwrap().len(), input.size());
            into_empty(input, parent, name, |_| Err(Errno::NOTTY))
        })
        .unwrap();
    assert_eq!(draft.publish(&RUN).unwrap().transfers().copied_files, 67);
}
