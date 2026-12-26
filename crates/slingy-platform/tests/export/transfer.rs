//! A single tree from the trusted export fixture. No branch, history or
//! transport. Never accept a project or object pack from outside this test.
#[path = "../support/git.rs"]
mod commands;

use commands::{feed, git, init};
use slingy_core::git::{ObjectFormat, staged};
use std::fs;
use std::path::Path;

const FILES: [&str; 5] = [
    ".slingy",
    "app/job.py",
    "pyproject.toml",
    "sample.z",
    "uv.lock",
];
const FORMAT: ObjectFormat = ObjectFormat::Sha256;
// Pin the synthetic project's exact bytes across the Mac and Linux trials.
// Revisit this only when intentionally changing one of the five inputs.
const TREE: &str = "0e114c22981bacb790660ecbb79f2b797777b1e6cfca117ca58a4d2197a62450";

pub(super) struct Transfer {
    tree: String,
    pack: Vec<u8>,
}

fn checked_tree(repo: &Path) -> String {
    let index = git(repo, &["ls-files", "--stage", "-z"]);
    let entries = staged(&index, FORMAT).unwrap();
    assert_eq!(entries.len(), FILES.len());
    for (entry, name) in entries.iter().zip(FILES) {
        assert_eq!(entry.path, name.as_bytes());
        assert!(!entry.executable);
    }
    let tree = String::from_utf8(git(repo, &["write-tree"])).unwrap();
    let id = tree.strip_suffix('\n').unwrap();
    assert_eq!(id, TREE, "the shared export fixture changed");
    id.to_owned()
}

impl Transfer {
    pub(super) fn capture(root: &Path) -> Self {
        init(root, FORMAT);
        let mut args = vec!["add", "--"];
        args.extend(FILES);
        git(root, &args);
        let tree = checked_tree(root);
        let pack = feed(
            root,
            &["pack-objects", "--stdout", "--revs"],
            format!("{tree}\n").as_bytes(),
        );
        Self { tree, pack }
    }

    pub(super) fn checkout(self, empty: &Path) -> String {
        assert_eq!(fs::read_dir(empty).unwrap().count(), 0);
        init(empty, FORMAT);
        feed(empty, &["unpack-objects", "--strict"], &self.pack);
        assert!(
            git(
                empty,
                &["fsck", "--full", "--strict", "--unreachable", &self.tree]
            )
            .is_empty()
        );
        git(empty, &["read-tree", &self.tree]);
        assert_eq!(checked_tree(empty), self.tree);
        git(empty, &["checkout-index", "--all", "--index"]);
        // HEAD is unborn. Compare the worktree to the captured tree directly.
        git(
            empty,
            &["diff", "--quiet", "--no-ext-diff", &self.tree, "--"],
        );
        assert!(git(empty, &["ls-files", "--others", "-z"]).is_empty());
        self.tree
    }
}

pub(super) fn check_sample_edit(repo: &Path) {
    // The named input was deliberately edited during the supervised run.
    // No registration, generation, staged change or output belongs here.
    assert_eq!(checked_tree(repo), TREE);
    assert_eq!(
        git(
            repo,
            &["diff", "--no-ext-diff", "--name-only", "-z", TREE, "--"]
        ),
        b"sample.z\0"
    );
    assert!(git(repo, &["ls-files", "--others", "-z"]).is_empty());
}

#[test]
fn only_the_five_reviewed_files_survive_the_sender() {
    let sender = super::Fixture::new();
    sender.define(true);
    fs::write(sender.0.join("app/framelevels.py"), b"local").unwrap();
    fs::create_dir(sender.0.join("out")).unwrap();
    fs::write(sender.0.join(super::SUBJECT), b"previous").unwrap();
    let expected = FILES.map(|name| fs::read(sender.0.join(name)).unwrap());
    let transfer = Transfer::capture(&sender.0);
    let source = sender.0.clone();
    drop(sender);
    assert!(!source.try_exists().unwrap());

    let receiver = super::Fixture::empty();
    transfer.checkout(&receiver.0);
    receiver.review(true);
    receiver.check_private_case();
    for (name, bytes) in FILES.into_iter().zip(expected) {
        assert_eq!(fs::read(receiver.0.join(name)).unwrap(), bytes);
    }
    for excluded in ["sample.z.adjacent", "app/framelevels.py", "out"] {
        assert!(!receiver.0.join(excluded).try_exists().unwrap());
    }
}
