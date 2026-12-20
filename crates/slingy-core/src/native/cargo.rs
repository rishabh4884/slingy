use super::{Native, NativeError, decode, identifier, requirement};
use serde::{Deserialize, de::IgnoredAny};
use std::collections::BTreeMap;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Manifest {
    package: Option<Package>,
    workspace: Option<Workspace>,
    lints: Option<Setting>,
    target: BTreeMap<String, Groups>,
    #[serde(flatten)]
    direct: Groups,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct Package {
    name: Option<String>,
    rust_version: Option<Minimum>,
    workspace: Option<IgnoredAny>,
    authors: Option<Setting>,
    categories: Option<Setting>,
    description: Option<Setting>,
    documentation: Option<Setting>,
    edition: Option<Setting>,
    exclude: Option<Setting>,
    homepage: Option<Setting>,
    include: Option<Setting>,
    keywords: Option<Setting>,
    license: Option<Setting>,
    license_file: Option<Setting>,
    publish: Option<Setting>,
    readme: Option<Setting>,
    repository: Option<Setting>,
    version: Option<Setting>,
}

// Only Cargo's inheritable fields matter here. Discard their direct values
// and leave arbitrary tables such as package.metadata out of the decision.
#[derive(Deserialize)]
#[serde(untagged)]
enum Setting {
    Inherited { workspace: bool },
    Direct(IgnoredAny),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Minimum {
    Explicit(String),
    Inherited { workspace: bool },
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Workspace {
    package: Package,
    members: Vec<String>,
    exclude: Vec<String>,
    dependencies: Dependencies,
}

type Dependencies = BTreeMap<String, Spec>;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct Groups {
    dependencies: Dependencies,
    dev_dependencies: Dependencies,
    build_dependencies: Dependencies,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Spec {
    Version(String),
    Details {
        package: Option<String>,
        version: Option<String>,
        path: Option<IgnoredAny>,
        workspace: Option<bool>,
        optional: Option<bool>,
    },
}

pub(super) fn read(source: &str) -> Result<Native, NativeError> {
    let manifest: Manifest = decode(source, "Cargo.toml")?;
    if manifest.package.is_none() && manifest.workspace.is_none() {
        return Err("Cargo.toml needs a package or workspace table".into());
    }

    let mut report = Native::default();
    if let Some(package) = manifest.package {
        let name = package.name.ok_or("Cargo package is missing a name")?;
        report.name = Some(identifier(&name)?.into());
        report.workspace_declared = package.workspace.is_some()
            || [
                package.authors,
                package.categories,
                package.description,
                package.documentation,
                package.edition,
                package.exclude,
                package.homepage,
                package.include,
                package.keywords,
                package.license,
                package.license_file,
                package.publish,
                package.readme,
                package.repository,
                package.version,
                manifest.lints,
            ]
            .into_iter()
            .any(|value| matches!(value, Some(Setting::Inherited { workspace: true })));
        match package.rust_version {
            Some(Minimum::Explicit(version)) => {
                let minimum = requirement(&version)?;
                report.runtime = Some(format!("Rust >={minimum}"));
                report.rust_minimum = Some(minimum);
            }
            Some(Minimum::Inherited { workspace: true }) => {
                report.workspace_declared = true;
                report.note("The Rust version comes from the workspace.");
            }
            Some(Minimum::Inherited { workspace: false }) => {
                return Err("Invalid Rust version inheritance".into());
            }
            None => {}
        }
    }
    groups(&mut report, manifest.direct, "")?;
    if !manifest.target.is_empty() {
        report
            .note("Target-specific declarations are listed without evaluating target conditions.");
        for group in manifest.target.into_values() {
            groups(&mut report, group, "target.")?;
        }
    }
    if let Some(workspace) = manifest.workspace {
        if report.name.is_none()
            && let Some(Minimum::Explicit(version)) = workspace.package.rust_version
        {
            report.runtime = Some(format!(
                "Rust >={} (workspace default)",
                requirement(&version)?
            ));
        }
        if !workspace.dependencies.is_empty() {
            report.note("Workspace dependencies are available for members to inherit.");
            dependencies(
                &mut report,
                workspace.dependencies,
                "workspace.dependencies",
            )?;
        }
        report.workspace(workspace.members, workspace.exclude)?;
    }
    Ok(report)
}

fn groups(report: &mut Native, groups: Groups, prefix: &str) -> Result<(), NativeError> {
    for (suffix, entries) in [
        ("dependencies", groups.dependencies),
        ("dev-dependencies", groups.dev_dependencies),
        ("build-dependencies", groups.build_dependencies),
    ] {
        dependencies(report, entries, &format!("{prefix}{suffix}"))?;
    }
    Ok(())
}

fn dependencies(
    report: &mut Native,
    entries: Dependencies,
    group: &str,
) -> Result<(), NativeError> {
    for (key, spec) in entries {
        let (name, version, local_source) = match spec {
            Spec::Version(version) => (key, Some(version), false),
            Spec::Details {
                package,
                version,
                path,
                workspace,
                optional,
            } => {
                if workspace == Some(true) {
                    report.workspace_declared = true;
                    report.note("Some declarations inherit workspace requirements. Renamed packages may need workspace context.");
                }
                if optional == Some(true) {
                    report.note("Optional crates are listed without evaluating active features.");
                }
                // Cargo locks the package name, even if imported through an alias.
                (package.unwrap_or(key), version, path.is_some())
            }
        };
        report.add(
            &name,
            group,
            version.as_deref().map(requirement).transpose()?,
            local_source,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::read;

    #[test]
    fn path_evidence_stays_with_its_declaration_even_when_renamed_or_versioned() {
        let report = read(
            r#"
            [package]
            name = "app"
            [dependencies]
            alias = { package = "helper", path = "../canary", version = "1" }
            plain = "2"
            [dev-dependencies]
            helper = { git = "https://example.invalid/canary" }
            [target.'cfg(unix)'.build-dependencies]
            build = { path = "canary" }
            [workspace.dependencies]
            shared = { path = "/canary" }
            "#,
        )
        .unwrap();
        let declarations: Vec<_> = report
            .dependencies
            .iter()
            .map(|dep| (dep.name.as_str(), dep.group.as_str(), dep.local_source))
            .collect();
        assert_eq!(
            declarations,
            [
                ("helper", "dependencies", true),
                ("plain", "dependencies", false),
                ("helper", "dev-dependencies", false),
                ("build", "target.build-dependencies", true),
                ("shared", "workspace.dependencies", true),
            ]
        );
        assert_eq!(report.dependencies[0].requirement.as_deref(), Some("1"));
        assert!(!format!("{report:?}").contains("canary"));
    }
}
