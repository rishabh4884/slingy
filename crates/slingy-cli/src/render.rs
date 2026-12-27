use super::options::Command;
use slingy_core::inspection::adoption::{
    Adoption, DefinitionAction, IndexReview, MarkerKind, StoragePreview, StorageSource,
    StorageStatus,
};
use slingy_core::inspection::doctor::{Diagnosis, PlatformMatch};
use slingy_core::inspection::plan::{
    Basis, CapabilityKind, PackageMetadata, Plan, ProviderRole, Readiness, Requirement, Stage,
};
use slingy_core::inspection::{Comparison, Declaration, Entry, PackageMatch, PythonFile, Report};
use slingy_core::native::{Counts, LinkStatus, LockLink, SourceKind};
use std::collections::BTreeSet;
use std::io::{self, Write};

pub fn report(
    report: &Report,
    command: Command,
    plan: Option<&Plan>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<()> {
    let action = match command {
        Command::Inspect => "Inspect",
        Command::Init => "Init preview",
        Command::Validate => "Validate",
        Command::Plan => "Plan",
        Command::Doctor => "Doctor",
        Command::Bag
        | Command::Draft
        | Command::Show
        | Command::History
        | Command::Run
        | Command::Restore => {
            unreachable!("separate local report")
        }
    };
    writeln!(out, "Slingy   {action}   ·   read-only")?;
    if let Some(project) = &report.project {
        writeln!(out, "\n{project}")?;
    }
    if !report.definitions.is_empty() {
        writeln!(out, "  Definitions    {}", report.definitions.join(", "))?;
    } else if command == Command::Inspect && report.is_valid() {
        writeln!(out, "  No .slingy definition in this directory")?;
    }
    if let Some(git) = report.git_marker {
        let marker = match git {
            Entry::File => "file",
            Entry::Directory => "directory",
        };
        writeln!(out, "  Git marker     .git ({marker})")?;
    }
    for (path, value) in &report.python_versions {
        writeln!(out, "  Python hint    {path}   {value}")?;
    }
    if let Some(plan) = plan {
        summary(out, plan)?;
    }
    for decl in &report.declarations {
        declaration(out, decl)?;
    }
    let mut notes = BTreeSet::new();
    for manifest in &report.manifests {
        let meta = &manifest.metadata;
        write!(out, "\n{}", manifest.path)?;
        if let Some(name) = &meta.name {
            write!(out, "   {name}")?;
        }
        if let Some(runtime) = &meta.runtime {
            write!(out, "   {runtime}")?;
        }
        writeln!(out)?;
        match &manifest.lock {
            Some(path) => writeln!(out, "  Lock           {path}")?,
            None => writeln!(out, "  Lock           No readable supported lock")?,
        }
        if let Some(version) = &meta.lock_python_requirement {
            writeln!(out, "  Lock requires  Python {version}")?;
        }
        let mut group = "";
        for dep in &meta.dependencies {
            if group != dep.group {
                group = &dep.group;
                writeln!(out, "  {group}")?;
            }
            write!(out, "    {}", dep.name)?;
            if let Some(requirement) = &dep.requirement {
                write!(out, "  {requirement}")?;
            }
            if dep.local_source {
                write!(out, "    local source · location withheld")?;
            }
            if !dep.locked.is_empty() {
                write!(out, "    lock matches  {}", dep.locked.join(", "))?;
            } else if manifest.lock.is_some() {
                write!(out, "    no name match in lock")?;
            }
            writeln!(out)?;
        }
        if !meta.lock_links.is_empty() {
            writeln!(out, "  Dependencies in the lock   ·   possible paths")?;
            for link in &meta.lock_links {
                lock_link(out, link)?;
            }
        }
        if !meta.lock_sources.is_empty() {
            writeln!(out, "  Package sources   ·   locations withheld")?;
            for source in &meta.lock_sources {
                let kind = match source.kind {
                    SourceKind::RemoteIndex => "remote index",
                    SourceKind::LocalIndex => "local index",
                    SourceKind::RemoteArchive => "remote archive",
                    SourceKind::RemoteGit => "remote Git repository",
                    SourceKind::LocalFile => "local file",
                    SourceKind::LocalDirectory => "local directory",
                    SourceKind::Editable => "editable package",
                    SourceKind::Virtual => "virtual project",
                    SourceKind::Unknown => "unknown source",
                };
                write!(out, "    {}", source.name)?;
                if let Some(version) = &source.version {
                    write!(out, " {version}")?;
                }
                writeln!(out, " #{}   {kind}", source.row)?;
            }
        }
        if !meta.releases.is_empty() {
            writeln!(
                out,
                "  Files listed in the lock   ·   target selection pending"
            )?;
            for release in &meta.releases {
                writeln!(
                    out,
                    "    {}   {}   #{}",
                    release.name, release.version, release.row
                )?;
                artifacts(out, "wheel", &release.artifacts.wheels)?;
                artifacts(out, "source archive", &release.artifacts.source)?;
            }
        }
        notes.extend(&meta.notes);
    }
    if !report.python.is_empty() {
        writeln!(out, "\nPython imports and tools   ·   source only")?;
        for file in &report.python {
            python(out, file)?;
        }
    }
    if !notes.is_empty() {
        writeln!(out, "\nCoverage")?;
        for note in notes {
            writeln!(out, "  {note}")?;
        }
    }
    if report.manifests.is_empty()
        && report.definitions.is_empty()
        && report.python.is_empty()
        && report.is_valid()
    {
        writeln!(out, "  No pyproject.toml or Cargo.toml found at this root")?;
    }

    let status = if !report.is_valid() {
        "Static checks failed"
    } else if let Some(plan) = plan {
        match plan.readiness {
            Readiness::Blocked => "Task blocked",
            Readiness::ReviewRequired => "Review required",
        }
    } else if !report.diagnostics.is_empty() {
        "Static checks completed with gaps"
    } else if command == Command::Validate {
        "Static checks passed"
    } else {
        "Inspection complete"
    };
    writeln!(
        out,
        "\n{status}. No project code ran. Runtime behaviour is unverified."
    )?;
    out.flush()?;
    diagnostics(report, err)
}

fn diagnostics(report: &Report, err: &mut dyn Write) -> io::Result<()> {
    for diagnostic in &report.diagnostics {
        let at = &diagnostic.origin;
        writeln!(
            err,
            "{}:{}:{}  {} [{}]  {}",
            at.file, at.line, at.column, diagnostic.severity, diagnostic.code, diagnostic.message
        )?;
    }
    if report.diagnostics_omitted > 0 {
        writeln!(
            err,
            "{} additional diagnostics omitted",
            report.diagnostics_omitted
        )?;
    }
    Ok(())
}

pub fn adoption(
    review: &Adoption,
    storage: Option<StoragePreview>,
    git_overrides: &[&str],
    report: &Report,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<()> {
    writeln!(out, "Slingy   Init preview   ·   read-only")?;
    writeln!(
        out,
        "\n  Main          The selected folder would become Main and stay in place."
    )?;
    let git = match review.scope.git {
        Some(MarkerKind::Directory) => {
            ".git directory here. Checkout boundaries remain unverified."
        }
        Some(MarkerKind::File) => ".git file here. Its destination was left unread.",
        Some(MarkerKind::Unavailable) => {
            "Cannot classify .git safely. Check the marker before proceeding."
        }
        None => "No .git marker in the selected folder.",
    };
    writeln!(out, "  Git           {git}")?;
    if !git_overrides.is_empty() {
        writeln!(out, "\nSetup blocked   ·   Git settings")?;
        for name in git_overrides {
            let reason = match *name {
                "GIT_INDEX_FILE" => "Git may stage changes in a different file.",
                "GIT_DIR" | "GIT_WORK_TREE" | "GIT_COMMON_DIR" => {
                    "Git may use a different checkout."
                }
                "GIT_CONFIG_COUNT" | "GIT_CONFIG_PARAMETERS" => "Extra Git settings need review.",
                _ => "Git may resolve the current revision differently.",
            };
            writeln!(out, "  {name}   {reason}")?;
        }
        writeln!(
            out,
            "  Check which checkout and staging file you intend to use, then repeat the preview.\n"
        )?;
    }
    for (name, marker) in [
        (".git", review.scope.enclosing_git),
        (".slingy", review.scope.enclosing_definition),
    ] {
        if let Some(marker) = marker {
            let description = match marker.kind {
                MarkerKind::File => "file",
                MarkerKind::Directory => "directory",
                MarkerKind::Unavailable => "status unknown",
            };
            let s = if marker.levels_up == 1 { "" } else { "s" };
            writeln!(
                out,
                "  Parent        {name} ({description}) {} level{s} up.",
                marker.levels_up
            )?;
        }
    }
    if review.scope.enclosing_git.is_some() || review.scope.enclosing_definition.is_some() {
        writeln!(
            out,
            "                Check which folder should be Main. Parent files were left unread."
        )?;
    }
    let definition = match review.definition_action {
        DefinitionAction::Preserve => "Keep the existing .slingy definition and its modules.",
        DefinitionAction::Missing => "No .slingy in this folder.",
        DefinitionAction::ReviewScope => {
            "Defer adding .slingy until the project boundary is clear."
        }
        DefinitionAction::ResolveErrors => {
            "Resolve the inspection errors before planning definition changes."
        }
    };
    writeln!(out, "  Definition    {definition}")?;
    if let Some(bindings) = &review.bindings {
        writeln!(
            out,
            "  Files         Definitions  {}   Manifests  {}",
            report.definitions.len(),
            report.manifests.len()
        )?;
        writeln!(
            out,
            "  Declared      Private inputs  {}   Secrets  {}",
            bindings.private_inputs, bindings.secrets
        )?;
        if bindings.private_inputs + bindings.secrets > 0 {
            writeln!(
                out,
                "                Collaborators need their own access. No bindings were resolved."
            )?;
        }
        if !bindings.local_packages.is_empty() {
            writeln!(out, "\nLocal package sources   ·   locations withheld")?;
            for group in &bindings.local_packages {
                let shown = group.names.len().min(5);
                write!(
                    out,
                    "  {}   {}",
                    group.manifest,
                    group.names[..shown].join(", ")
                )?;
                if group.names.len() > shown {
                    write!(out, "   +{} more", group.names.len() - shown)?;
                }
                writeln!(out)?;
            }
            writeln!(
                out,
                "  Check whether a clean checkout includes these sources."
            )?;
            writeln!(
                out,
                "  Collaborators may need separate access to anything missing."
            )?;
        }
    } else {
        writeln!(
            out,
            "  Bindings      Incomplete review. See the diagnostics."
        )?;
    }
    if let Some(draft) = &review.draft {
        writeln!(
            out,
            "\nProposed {}   ·   runtime and packages only\n",
            draft.path
        )?;
        write!(out, "{}", draft.text)?;
        writeln!(
            out,
            "\nReview the runtime and lock together. Tasks and checks remain undefined."
        )?;
    } else if let Some(reason) = review.draft_reason {
        writeln!(out, "\n  No draft      {reason}")?;
    } else if let Some(reason) = review.existing_reason {
        writeln!(out, "\n  Setup paused  {reason}")?;
    }
    if review.setup.is_some() || review.existing.is_some() {
        if git_overrides.is_empty() {
            writeln!(out, "\nIf approved   ·   setup only")?;
        } else {
            writeln!(out, "\nProposed setup   ·   blocked by Git settings")?;
        }
        if let Some(setup) = &review.setup {
            if setup.git_index == IndexReview::CheckAfterApproval {
                writeln!(
                    out,
                    "  Git           Check the Git index and last commit. Leave Git unchanged."
                )?;
                writeln!(
                    out,
                    "                This may read packed refs and pack indexes."
                )?;
            }
            writeln!(
                out,
                "  Private       Keep the registry and draft staging area outside the project."
            )?;
        } else {
            writeln!(
                out,
                "  Git           Leave Git unchanged. The index and objects stay unread."
            )?;
            writeln!(
                out,
                "  Private       A new registration needs a registry entry and an empty project folder outside the checkout."
            )?;
        }
        if let Some(storage) = storage {
            storage_folder(out, storage)?;
        }
        if let Some(setup) = &review.setup {
            writeln!(
                out,
                "  Project       Create {} ({} bytes) only if the name is still free.",
                setup.definition.create, setup.definition.bytes
            )?;
        } else if let Some(existing) = &review.existing {
            writeln!(
                out,
                "  Project       Keep all files in \"{}\" unchanged.",
                existing.project.as_bytes().escape_ascii()
            )?;
        }
        writeln!(
            out,
            "  Result        Register this folder as Main. The environment stays unverified."
        )?;
        writeln!(
            out,
            "                No network access, package installs or project code execution."
        )?;
    }
    writeln!(out, "\nPreview only. No files changed.")?;
    out.flush()?;
    diagnostics(report, err)
}

fn storage_folder(out: &mut dyn Write, storage: StoragePreview) -> io::Result<()> {
    let source = match storage.source {
        StorageSource::MacosApplicationSupport => "~/Library/Application Support/Slingy/state",
        StorageSource::XdgStateHome => "$XDG_STATE_HOME/slingy",
        StorageSource::LinuxHome => "$HOME/.local/state/slingy",
    };
    let note = match storage.status {
        StorageStatus::NeedsCreation => "Would need to create the private folders.",
        StorageStatus::Existing => "Folders exist. Database and ownership history unchecked.",
        StorageStatus::Overlap => "Overlaps this project. Choose separate storage.",
        StorageStatus::Unsafe => "Check ownership, permissions, links and project markers.",
        StorageStatus::Incomplete => "Registry folder missing. Review existing state first.",
        StorageStatus::DifferentVolume => "Setup needs storage on the same volume as this project.",
        StorageStatus::PathLimit => "Choose a shorter location for private state.",
        StorageStatus::Unavailable => "Could not inspect this location. Check the user settings.",
        StorageStatus::Changed => "The selected paths changed. Repeat the preview.",
    };
    writeln!(out, "  State folder  {source}\n                {note}")
}

fn lock_link(out: &mut dyn Write, link: &LockLink) -> io::Result<()> {
    write!(out, "    {}", link.from.name)?;
    if let Some(version) = &link.from.version {
        write!(out, " {version}")?;
    }
    write!(out, " #{} → {}", link.from.row, link.name)?;
    if let Some(version) = &link.version {
        write!(out, " {version}")?;
    }
    if let Some(row) = link.row {
        write!(out, " #{row}")?;
    }
    match link.status {
        LinkStatus::Ambiguous => write!(out, "   multiple matches")?,
        LinkStatus::Missing => write!(out, "   no match")?,
        LinkStatus::Candidate => {}
    }
    for (present, label) in [
        (link.marker, "conditional"),
        (link.extra, "extras"),
        (link.source, "source unchecked"),
    ] {
        if present {
            write!(out, "   {label}")?;
        }
    }
    writeln!(out)
}

fn byte_range(out: &mut dyn Write, min: u64, max: u64) -> io::Result<()> {
    write!(out, "{min}")?;
    if min != max {
        write!(out, "–{max}")?;
    }
    if min == 1 && max == 1 {
        write!(out, " byte")
    } else {
        write!(out, " bytes")
    }
}

fn artifacts(out: &mut dyn Write, kind: &str, records: &Counts) -> io::Result<()> {
    let count = records.files;
    if count == 0 {
        return Ok(());
    }
    let plural = if count == 1 { "" } else { "s" };
    write!(
        out,
        "      {count} {kind}{plural}   SHA-256 listed for {}/{count}",
        records.with_sha256
    )?;
    if let (Some(min), Some(max)) = (records.min_bytes, records.max_bytes) {
        write!(out, "   ")?;
        byte_range(out, min, max)?;
        write!(out, " per file")?;
    }
    if records.with_size < count {
        write!(out, "   {} without a size", count - records.with_size)?;
    }
    writeln!(out)
}

// Keep exact bytes in JSON. The text subtotal uses a common unit for both
// ends of a large range so they are easy to compare at a glance.
fn subtotal(out: &mut dyn Write, min: u64, max: u64) -> io::Result<()> {
    let (unit, divisor) = if min >= 1 << 30 {
        ("GiB", 1 << 30)
    } else if min >= 1 << 20 {
        ("MiB", 1 << 20)
    } else {
        return byte_range(out, min, max);
    };
    let scale = |n: u64| format!("{:.1}", n as f64 / f64::from(divisor));
    let (low, high) = (scale(min), scale(max));
    if low == high {
        write!(out, "≈ {low} {unit}")
    } else {
        write!(out, "≈ {low}–{high} {unit}")
    }
}

fn wheel_sizes(out: &mut dyn Write, plan: &Plan) -> io::Result<()> {
    writeln!(
        out,
        "\nWheel sizes   ·   one candidate per sized lock entry"
    )?;
    for item in &plan.wheel_estimates {
        write!(out, "  @{} into @{}   ", item.packages, item.runtime)?;
        match (item.min_bytes, item.max_bytes) {
            (Some(min), Some(max)) => subtotal(out, min, max)?,
            _ if item.overflow => write!(out, "subtotal exceeds the reporting limit")?,
            _ => write!(out, "size unknown")?,
        }
        writeln!(
            out,
            "   {}/{} reviewed entries counted",
            item.sized_releases, item.reviewed_releases
        )?;
        if item.missing_size + item.no_candidate > 0 {
            writeln!(
                out,
                "    Excluded entries   missing size {}   no candidate {}",
                item.missing_size, item.no_candidate
            )?;
        }
        if item.unresolved_files > 0 {
            writeln!(
                out,
                "    Unresolved files excluded   {}",
                item.unresolved_files
            )?;
        }
    }
    writeln!(
        out,
        "  Actual downloads depend on package selection, sources and cached files."
    )
}

fn wheel_pins(out: &mut dyn Write, plan: &Plan) -> io::Result<()> {
    if plan.wheel_pins.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "\nWheel pins   ·   positive size and SHA-256 in the lock"
    )?;
    if plan.wheel_review_limited {
        writeln!(
            out,
            "  Partial review. Some releases exceeded the screening limit."
        )?;
    }
    for item in &plan.wheel_pins {
        let suffix = if item.pinned_files == 1 { "" } else { "s" };
        write!(
            out,
            "  @{} into @{}   {} pinned candidate{suffix}",
            item.packages, item.runtime, item.pinned_files
        )?;
        if item.unresolved_files > 0 {
            write!(out, "   {} unresolved", item.unresolved_files)?;
        }
        writeln!(
            out,
            "\n    Reviewed entries   {} with one pin   {} with several pins   {} with none",
            item.one_pinned, item.multiple_pinned, item.none_pinned
        )?;
        if item.missing_digest + item.missing_size + item.empty_files > 0 {
            writeln!(
                out,
                "    Candidate gaps   missing SHA-256 {}   missing size {}   zero bytes {}",
                item.missing_digest, item.missing_size, item.empty_files
            )?;
        }
    }
    writeln!(
        out,
        "  File contents and local availability remain unchecked."
    )
}

fn providers(out: &mut dyn Write, plan: &Plan) -> io::Result<()> {
    writeln!(out, "\nPreparation   ·   providers unverified")?;
    for item in &plan.providers {
        let role = match item.role {
            ProviderRole::Runtime => "Runtime",
            ProviderRole::Packages { .. } => "Manager",
            ProviderRole::Tool { .. } => "Tool",
            ProviderRole::Service => "Service",
        };
        write!(out, "  {role:<8}  @{}   {}", item.component, item.name)?;
        if let Some(version) = &item.version {
            write!(out, " {version}")?;
        }
        match &item.role {
            ProviderRole::Packages {
                runtime,
                evidence,
                manifest,
            } => {
                write!(out, " into @{runtime}   ")?;
                match evidence {
                    PackageMetadata::Declared => write!(out, "{manifest} declared only")?,
                    PackageMetadata::ManifestRead => write!(out, "read {manifest}")?,
                    PackageMetadata::LockRead { lock } => {
                        write!(out, "read {manifest} and {lock}")?;
                    }
                }
            }
            ProviderRole::Tool { source, runtime } => {
                write!(out, "   source {source}")?;
                if let Some(id) = runtime {
                    write!(out, "   runtime @{id}")?;
                }
            }
            _ => {}
        }
        writeln!(out)?;
    }
    for review in &plan.manager_reviews {
        writeln!(
            out,
            "  Review @{}   Different managers for @{}. Check for overlapping writes.",
            review.runtime,
            review.packages.join(", @")
        )?;
    }
    Ok(())
}

fn summary(out: &mut dyn Write, plan: &Plan) -> io::Result<()> {
    write!(out, "\nTask @{}", plan.task)?;
    if let Some(case) = &plan.case {
        write!(out, "   input @{case}")?;
    }
    if let Some(target) = &plan.target {
        write!(out, "   target @{target}")?;
    }
    writeln!(out)?;
    for item in &plan.blockers {
        write!(out, "  Blocked   @{}", item.component)?;
        if let Some(path) = &item.path {
            write!(out, "   {path}")?;
        }
        writeln!(out, "   {}", item.reason)?;
    }
    providers(out, plan)?;
    if !plan.capabilities.is_empty() {
        writeln!(out, "\nCapabilities   ·   unverified")?;
        for item in &plan.capabilities {
            let requirement = match item.requirement {
                Requirement::Required => "Required",
                Requirement::Preferred => "Preferred",
            };
            let kind = match item.kind {
                CapabilityKind::Hardware => "hardware",
                CapabilityKind::Tool => "tool",
            };
            writeln!(
                out,
                "  {requirement:<9}   {kind:<8}   @{}   {}",
                item.component, item.capability
            )?;
        }
    }
    for check in &plan.python_runtimes {
        let status = match check.result {
            Comparison::Conflict => "conflicting requirements",
            Comparison::Overlap if check.constraints.len() == 1 => "one numeric requirement",
            Comparison::Overlap => "numeric ranges overlap",
            Comparison::Unresolved => "comparison incomplete",
        };
        writeln!(out, "\nPython @{}   {status}", check.runtime)?;
        for item in &check.constraints {
            writeln!(
                out,
                "  @{}   {}   {}",
                item.component, item.file, item.requirement
            )?;
        }
        for path in &check.mismatches {
            writeln!(
                out,
                "  {path} suggests a version outside these requirements"
            )?;
        }
    }
    if !plan.wheel_reviews.is_empty() {
        wheel_sizes(out, plan)?;
        wheel_pins(out, plan)?;
        writeln!(out, "\nWheel candidates   ·   compatibility unverified")?;
        for item in &plan.wheel_reviews {
            writeln!(
                out,
                "  @{} into @{}   {} {} #{}",
                item.packages, item.runtime, item.name, item.version, item.row
            )?;
            if item.total == 0 {
                writeln!(
                    out,
                    "    Only a source archive is listed. Review build requirements."
                )?;
                continue;
            }
            writeln!(
                out,
                "    {} of {} possible   {} platform mismatch   {} Python mismatch   {} unresolved",
                item.candidates.len(),
                item.total,
                item.platform_mismatch,
                item.python_mismatch,
                item.unresolved
            )?;
            for file in item.candidates.iter().take(5) {
                write!(out, "    Wheel #{}   ", file.wheel)?;
                match file.bytes {
                    Some(size) => write!(out, "{size} bytes")?,
                    None => write!(out, "size unknown")?,
                }
                let hash = if file.sha256 {
                    "SHA-256 listed"
                } else {
                    "no valid SHA-256 listed"
                };
                writeln!(out, "   {hash}")?;
            }
            if item.candidates.len() > 5 {
                writeln!(
                    out,
                    "    {} more candidates in --json",
                    item.candidates.len() - 5
                )?;
            }
        }
        writeln!(
            out,
            "  Interpreter build, system libraries and minimum OS versions still need review."
        )?;
    }
    if !plan.verification.is_empty() {
        writeln!(out, "\nVerification   ·   no checks run")?;
        for check in &plan.verification {
            writeln!(
                out,
                "  @{}   {}   {}   timeout {}",
                check.check(),
                check.kind(),
                check.assertions().join(", "),
                check.timeout_label()
            )?;
        }
    }
    writeln!(out, "\nAccess review   ·   no permissions granted")?;
    let mut stage = None;
    for access in &plan.access {
        if stage != Some(access.stage) {
            stage = Some(access.stage);
            let name = match access.stage {
                Stage::Prepare => "Prepare the environment",
                Stage::Run => "Run the task",
                Stage::Verify => "Check the result",
            };
            writeln!(out, "\n  {name}")?;
        }
        let basis = match access.basis {
            Basis::Possible => "Possible",
            Basis::Requested => "Requested",
            Basis::Unknown => "Unknown",
        };
        writeln!(
            out,
            "    {basis:<10}  {}   @{}",
            access.effect,
            access.owners.join(", @")
        )?;
        if access.basis != Basis::Unknown {
            writeln!(out, "                If declined   {}", access.if_declined)?;
        }
    }
    writeln!(out, "\nStill to check")?;
    for item in &plan.review {
        if !matches!(item.kind, "target" | "tool" | "settings" | "runtime")
            && !(item.kind == "check" && plan.checks.is_empty())
        {
            continue;
        }
        write!(out, "  {}", item.detail)?;
        if !item.components.is_empty() {
            write!(out, "   @{}", item.components.join(", @"))?;
        }
        writeln!(out)?;
    }
    writeln!(out, "\nSelected requirements")
}

fn python(out: &mut dyn Write, file: &PythonFile) -> io::Result<()> {
    write!(out, "  {}", file.path)?;
    if !file.entry_point {
        write!(out, "   local module")?;
    }
    if !file.tasks.is_empty() {
        write!(out, "   @{}", file.tasks.join(", @"))?;
    }
    if let Some(path) = &file.manifest {
        write!(out, "   {path}")?;
    } else if !file.packages.is_empty() {
        write!(out, "   no linked package manifest")?;
    }
    writeln!(out)?;
    if !file.initializers.is_empty() {
        writeln!(
            out,
            "    Package initializers   {}",
            file.initializers.join(", ")
        )?;
    }
    if file.imports.is_empty() {
        writeln!(out, "    No imports detected")?;
    }
    let mut shown = BTreeSet::new();
    for import in &file.imports {
        write!(out, "    {}:{}   ", import.line, import.column)?;
        match (&import.module, &import.member) {
            (Some(module), Some(member)) => write!(out, "from {module} import {member}")?,
            (Some(module), None) => write!(out, "import {module}")?,
            (None, _) => write!(out, "Dynamic import")?,
        }
        if let Some(alias) = &import.alias {
            write!(out, " as {alias}")?;
        }
        if import.conditional {
            write!(out, "   conditional")?;
        }
        if import.deferred {
            write!(out, "   inside a function")?;
        }
        if !import.local.is_empty() {
            write!(out, "   local candidates   {}", import.local.join(", "))?;
        }
        writeln!(out)?;
        let Some(name) = import.module.as_deref().and_then(|m| m.split('.').next()) else {
            continue;
        };
        let Some(package) = file.packages.get(name) else {
            continue;
        };
        if file.manifest.is_none() || !shown.insert(name) {
            continue;
        }
        let label = match package.kind {
            PackageMatch::PossibleShadow => "possible shadow",
            PackageMatch::LockOnly => "lock only",
            PackageMatch::NoNameMatch => "no package name match",
            _ if package.project_name => "project name",
            PackageMatch::DeclaredName => "declared name",
            PackageMatch::Local => continue,
        };
        write!(out, "      {name}   {label}")?;
        if !package.locked.is_empty() {
            write!(out, "   lock matches  {}", package.locked.join(", "))?;
        }
        writeln!(out)?;
        for dep in &package.declarations {
            write!(out, "        {}   {}", dep.group, dep.name)?;
            if let Some(requirement) = &dep.requirement {
                write!(out, "  {requirement}")?;
            }
            writeln!(out)?;
        }
    }
    let mut linked = BTreeSet::new();
    for call in &file.tools {
        write!(out, "    {}:{}   external tool", call.line, call.column)?;
        if let Some(name) = &call.executable {
            write!(out, "   {name}")?;
        } else if let Some(reason) = call.reason {
            write!(out, "   unresolved   {reason}")?;
        }
        if call.conditional {
            write!(out, "   conditional")?;
        }
        if call.deferred {
            write!(out, "   inside a function")?;
        }
        writeln!(out)?;
        if let Some(name) = &call.executable
            && linked.insert(name)
            && let Some(links) = file.tool_links.get(name)
        {
            for link in links {
                write!(out, "      @{}   ", link.task)?;
                match link.declarations.as_slice() {
                    [] => writeln!(out, "no matching tool declared")?,
                    [id] => writeln!(out, "declares @{id}")?,
                    names => writeln!(out, "multiple matches   @{}", names.join(", @"))?,
                }
            }
        }
    }
    Ok(())
}

fn declaration(out: &mut dyn Write, item: &Declaration) -> io::Result<()> {
    let at = &item.origin;
    write!(out, "\n{} @{}", item.kind, item.name)?;
    for detail in [
        &item.provider,
        &item.version,
        &item.capability,
        &item.target,
        &item.abi,
        &item.storage,
        &item.check,
        &item.timeout,
    ]
    .into_iter()
    .flatten()
    {
        write!(out, "   {detail}")?;
    }
    writeln!(out, "    {}:{}", at.file, at.line)?;
    if item.private {
        writeln!(out, "  Private binding required. Access unchecked.")?;
    }
    if !item.referenced_by_tasks.is_empty() {
        writeln!(
            out,
            "  Referenced by  @{}",
            item.referenced_by_tasks.join(", @")
        )?;
    }
    for file in &item.files {
        let status = if file.present {
            "present"
        } else {
            "unavailable"
        };
        writeln!(out, "  {:<13}  {} ({status})", file.role, file.path)?;
    }
    let mut edges: Vec<_> = item.references.iter().collect();
    edges.sort_by_key(|edge| (edge.line, edge.column));
    let mut i = 0;
    while i < edges.len() {
        let relation = &edges[i].relation;
        write!(out, "  {relation:<13}  @{}", edges[i].name)?;
        i += 1;
        let separator = if relation == "reading" { " or " } else { ", " };
        while i < edges.len() && edges[i].relation == *relation {
            write!(out, "{separator}@{}", edges[i].name)?;
            i += 1;
        }
        writeln!(out)?;
    }
    Ok(())
}

pub fn doctor(diagnosis: &Diagnosis, plan: &Plan, out: &mut dyn Write) -> io::Result<()> {
    write!(out, "Slingy   Doctor   ·   @{}", plan.task)?;
    if let Some(case) = &plan.case {
        write!(out, "   input @{case}")?;
    }
    writeln!(
        out,
        "\n  Local view   {}/{}",
        diagnosis.machine.os, diagnosis.machine.arch
    )?;
    if let Some(target) = &diagnosis.target {
        let relation = match diagnosis.platform_match {
            PlatformMatch::Different => "different platform",
            PlatformMatch::SameFamily => "same OS and architecture family",
            PlatformMatch::Unknown => "comparison incomplete",
        };
        writeln!(out, "  Target       {target}   ·   {relation}")?;
    }
    if !plan.blockers.is_empty() {
        let suffix = if plan.blockers.len() == 1 { "" } else { "s" };
        writeln!(
            out,
            "  Task blocked   ·   {} unmet requirement{suffix}",
            plan.blockers.len()
        )?;
    }
    for issue in &diagnosis.findings {
        writeln!(out, "\n  @{}   [{}]", issue.component, issue.code)?;
        writeln!(out, "    {}", issue.detail)?;
        writeln!(out, "    {}", issue.next)?;
    }
    if diagnosis.omitted > 0 {
        writeln!(
            out,
            "\n  {} additional findings omitted. See slingy plan for details.",
            diagnosis.omitted
        )?;
    }
    wheel_pins(out, plan)?;
    writeln!(
        out,
        "\nInspection only. No project code ran. Runtime behaviour is unverified."
    )
}
