use super::{Project, packaged, select};

fn package(name: &str, version: u8, fields: &str) -> String {
    format!(
        "[[package]]\nname='{name}'\nversion='{version}'\n{fields}\nwheels=[{{filename='{name}-{version}-py3-none-any.whl',size=11,hash='sha256:{}'}}]\n",
        "b".repeat(64)
    )
}

fn project(lock: String) -> Project {
    let mut project = packaged();
    project.files[2].1 = lock;
    project
}

#[test]
fn a_multi_hop_cycle_uses_only_reachable_rows_and_keeps_all_immediate_parents() {
    let lock = package("unused", 1, "dependencies=[{name='missing'}]")
        + &package("leaf", 1, "dependencies=[{name='pkg'}]")
        + &package("pkg", 1, "dependencies=[{name='Mid.Lib'},{name='mid-lib'}]")
        + &package("mid_lib", 2, "dependencies=[{name='leaf', version='1'}]")
        + &package("leaf", 2, "resolution-markers=['canary']");
    let project = project(lock);
    let (plan, job) = select(&project).unwrap();
    let [leaf, root, mid] = job.wheels.as_slice() else {
        panic!("expected three distinct reachable builds");
    };
    assert_eq!([leaf.row, root.row, mid.row], [2, 3, 4]);
    assert!(!leaf.direct && root.direct && !mid.direct);
    assert_eq!(leaf.required_by, [4]);
    assert_eq!(root.required_by, [2]);
    assert_eq!(mid.required_by, [3]);
    assert_eq!(plan.wheel_reviews.len(), 3);
    assert_eq!(plan.wheel_reviews[0].version, "1");
}

#[test]
fn an_edge_edit_changes_review_evidence_even_when_it_selects_the_same_builds() {
    let mut project =
        project(package("pkg", 1, "dependencies=[{name='leaf'}]") + &package("leaf", 1, ""));
    project.files[1].1 = "project.dependencies=['pkg','leaf']".into();
    let (first, job) = select(&project).unwrap();
    assert!(job.wheels[1].direct);
    assert_eq!(job.wheels[1].required_by, [1]);
    project.files[2].1 = package("pkg", 1, "") + &package("leaf", 1, "");
    let (second, updated) = select(&project).unwrap();
    assert!(updated.wheels[1].direct && updated.wheels[1].required_by.is_empty());
    assert_ne!(first.generation_evidence(), second.generation_evidence());
}

#[test]
fn every_reachable_link_must_be_unconditional_even_below_a_valid_direct_package() {
    for qualifier in [
        "marker='canary'",
        "extra=['canary']",
        "source={registry='https://canary.invalid'}",
        "specifier='>=1'",
        "future={condition=['canary']}",
    ] {
        let project = project(
            package("pkg", 1, "dependencies=[{name='mid'}]")
                + &package(
                    "mid",
                    1,
                    &format!("dependencies=[{{name='leaf',{qualifier}}}]"),
                )
                + &package("leaf", 1, ""),
        );
        let (_, json) = project.review();
        assert!(json.contains("lock_links"));
        assert!(!select(&project).unwrap_err().contains("canary"));
    }
    for fields in [
        "resolution-markers=['canary']",
        "marker='canary'",
        "optional-dependencies={extra=[]}",
        "dev-dependencies={dev=[]}",
        "source={git='https://canary.invalid'}",
        "source={path='canary'}",
    ] {
        let project = project(
            package("pkg", 1, "dependencies=[{name='leaf'}]") + &package("leaf", 1, fields),
        );
        assert!(select(&project).is_err(), "{fields}");
    }
    for header in [
        "resolution-markers",
        "supported-markers",
        "required-markers",
        "conflicts",
    ] {
        let project = project(
            format!("{header}=['canary']\n")
                + &package("pkg", 1, "dependencies=[{name='leaf'}]")
                + &package("leaf", 1, ""),
        );
        assert!(select(&project).is_err(), "{header}");
    }
}

#[test]
fn a_broken_branch_never_yields_a_partial_or_ambiguous_selection() {
    let root = package("pkg", 1, "dependencies=[{name='leaf'}]");
    let leaf = package("leaf", 1, "");
    for invalid in [
        String::new(),
        "[[package]]\nname='leaf'\n".into(),
        "[[package]]\nname='leaf'\nversion='1'\n".into(),
        leaf.replace("size=11,", ""),
        leaf.replace("sha256:", "sha512:"),
        leaf.replace("py3-none-any", "cp312-abi3-any"),
        leaf.clone() + &package("LEAF", 1, ""),
        leaf.clone() + &package("leaf", 2, ""),
        package("leaf", 1, "dependencies=[{name='missing'}]"),
    ] {
        assert!(
            select(&project(root.clone() + &invalid)).is_err(),
            "{invalid}"
        );
    }
    let pinned = package(
        "pkg",
        1,
        "dependencies=[{name='leaf',version='1'},{name='mid'}]",
    ) + &package("mid", 1, "dependencies=[{name='LEAF',version='2'}]");
    assert!(select(&project(pinned.clone() + &leaf)).is_err());
    let conflict = project(pinned + &leaf + &package("leaf", 2, ""));
    assert!(select(&conflict).unwrap_err().contains("different builds"));
}
