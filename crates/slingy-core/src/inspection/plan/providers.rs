//! Join the selected declarations to the metadata we already hold. There is
//! no lookup on PATH, tool invocation, source resolution or lock selection here.
use super::{Report, graph::Documents, manifests::native_lock};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
pub struct Provider {
    pub component: String,
    /// The requested implementation, manager, executable or service.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(flatten)]
    pub role: ProviderRole,
}

#[derive(Debug, Serialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum ProviderRole {
    Runtime,
    Packages {
        runtime: String,
        manifest: String,
        #[serde(flatten)]
        evidence: PackageMetadata,
    },
    Tool {
        source: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        runtime: Option<String>,
    },
    Service,
}

/// Reading a lock is evidence about its contents only. Installation,
/// freshness, provider availability and target compatibility are untested.
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "evidence", rename_all = "snake_case")]
pub enum PackageMetadata {
    Declared,
    ManifestRead,
    LockRead { lock: String },
}

/// Multiple managers may cooperate or write to separate directories. A
/// shared runtime warrants review before either can change the installation.
#[derive(Debug, Serialize)]
pub struct ManagerReview {
    pub runtime: String,
    pub packages: Vec<String>,
}

pub(super) fn inventory(report: &Report, docs: &Documents) -> (Vec<Provider>, Vec<ManagerReview>) {
    let manifests: BTreeMap<_, _> = report.manifests.iter().map(|m| (&m.path, m)).collect();
    let mut owners = BTreeMap::<&str, Vec<&str>>::new();
    let mut providers = Vec::new();
    for item in &report.declarations {
        let Some(name) = item.provider.as_ref() else {
            continue;
        };
        let edge = |relation| {
            item.references
                .iter()
                .find(|r| r.relation == relation)
                .map(|r| r.name.as_str())
        };
        let role = match item.kind.as_str() {
            "runtime" => ProviderRole::Runtime,
            "service" => ProviderRole::Service,
            "tool" => ProviderRole::Tool {
                source: docs.tool_source(&item.name),
                runtime: edge("runtime").map(str::to_owned),
            },
            "packages" => {
                let runtime = edge("into").expect("validated package runtime");
                owners.entry(runtime).or_default().push(&item.name);
                let file = item
                    .files
                    .iter()
                    .find(|f| f.role == "from")
                    .expect("validated package manifest");
                let manifest = manifests.get(&file.path).filter(|_| file.present);
                // Other managers can share this manifest. Attribute the lock
                // only to its native manager, even if explicitly named.
                let lock = manifest.and_then(|m| m.lock.as_ref()).filter(|_| {
                    native_lock(&file.path).is_some_and(|(manager, _)| manager == name)
                });
                let evidence = if let Some(path) = lock {
                    PackageMetadata::LockRead { lock: path.clone() }
                } else if manifest.is_some() {
                    PackageMetadata::ManifestRead
                } else {
                    PackageMetadata::Declared
                };
                ProviderRole::Packages {
                    runtime: runtime.into(),
                    manifest: file.path.clone(),
                    evidence,
                }
            }
            _ => continue,
        };
        providers.push(Provider {
            component: item.name.clone(),
            name: name.clone(),
            version: item.version.clone(),
            role,
        });
    }
    // Present runtimes before the managers and tools that refer to them.
    // This is a reading order, independent of any future installation order.
    providers.sort_by_key(|item| match item.role {
        ProviderRole::Runtime => 0,
        ProviderRole::Packages { .. } => 1,
        ProviderRole::Tool { .. } => 2,
        ProviderRole::Service => 3,
    });
    // Declarations are already ordered by ID. Compare each owner with the
    // first once, avoiding a pairwise scan for a large shared environment.
    let reviews = owners
        .into_iter()
        .filter_map(|(runtime, ids)| {
            let (first, rest) = ids.split_first()?;
            rest.iter()
                .any(|id| !docs.same_manager(first, id))
                .then(|| ManagerReview {
                    runtime: runtime.into(),
                    packages: ids.into_iter().map(str::to_owned).collect(),
                })
        })
        .collect();
    (providers, reviews)
}
