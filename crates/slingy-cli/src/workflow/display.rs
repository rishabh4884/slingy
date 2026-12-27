use super::metrics::count;
use super::trial::Passed;
use super::{LOCK_LIMIT, LocalMain, PythonWorker, Review, Selection};
use crate::init::visible;
use serde_json::json;
use std::io::{self, Write};

impl Review<'_> {
    // Only selected wheels are numbered in the preview. An unrelated lock
    // entry must not shift the numbers the user supplies with --wheel.
    fn parents(&self, rows: &[usize]) -> io::Result<Vec<(usize, &str)>> {
        rows.iter()
            .map(|&row| {
                let index = self
                    .job
                    .wheels
                    .binary_search_by_key(&row, |w| w.row)
                    .map_err(|_| io::ErrorKind::InvalidData)?;
                let (parent, _) = self
                    .plan
                    .select_wheel(self.job.wheels[index].key(), LOCK_LIMIT)
                    .map_err(|_| io::ErrorKind::InvalidData)?;
                Ok((index + 1, parent.name.as_str()))
            })
            .collect()
    }

    pub(super) fn preview(&self, out: &mut dyn Write) -> io::Result<()> {
        if self.options.json {
            let restore = self.options.checkpoint;
            let mut reasons = Vec::new();
            for wheel in &self.job.wheels {
                let parents: Vec<_> = self
                    .parents(&wheel.required_by)?
                    .into_iter()
                    .map(|(index, _)| index)
                    .collect();
                reasons.push(json!({"direct": wheel.direct, "required_by": parents}));
            }
            let mut result = json!({
                "schema": 1,
                "action": if restore.is_some() { "restore" } else { "run" },
                "outcome": "ok", "preview": true, "changed": false, "verified": false,
                "task": self.plan.task, "case": self.plan.case, "target": self.plan.target,
                "restore": restore.map(|number| format!("H{number}")),
                "fresh": self.options.fresh, "has_input": self.job.input.is_some(),
                "checks": self.plan.verification, "timeout_ms": self.timeout.as_millis(),
                "wheels": self.job.wheels.len(), "locked_bytes": self.locked_bytes,
                "wheel_reasons": reasons,
            });
            if let Some(directory) = &self.wheel_directory {
                result["wheel_directory"] = json!({
                    "matched": directory.names().len(), "verified": false,
                });
            }
            serde_json::to_writer(&mut *out, &result)?;
            return writeln!(out);
        }
        writeln!(out, "Slingy   ·   Python preview\n")?;
        self.scope(out)?;
        writeln!(
            out,
            "\nRead only. Runtime, retained files and checks remain unverified."
        )?;
        if self.options.checkpoint.is_none() {
            writeln!(
                out,
                "If this checkout is new, review slingy init --preview before registration."
            )?;
        }
        Ok(())
    }

    fn scope(&self, out: &mut dyn Write) -> io::Result<()> {
        writeln!(
            out,
            "  Task      @{}   ·   CPython {}",
            self.plan.task,
            self.job.version.as_bytes().escape_ascii()
        )?;
        if let Some(case) = &self.plan.case {
            writeln!(out, "  Input     @{case}   ·   one sequential stream")?;
        }
        if let Some(target) = &self.plan.target {
            writeln!(out, "  Target    @{target}")?;
        }
        if let Some(number) = self.options.checkpoint {
            writeln!(
                out,
                "  Restore   H{number} with today's script, checks and input"
            )?;
            writeln!(
                out,
                "            Requires matching builds and runtime. No files are rolled back."
            )?;
        } else if self.options.fresh {
            writeln!(
                out,
                "  Prepare   New private environment, even if one is active"
            )?;
        } else {
            writeln!(
                out,
                "  Prepare   Recheck the active environment or create the first one"
            )?;
        }
        if self.job.wheels.is_empty() {
            writeln!(out, "  Packages  Standard library only")?;
        } else {
            let source = if self.wheel_directory.is_some() {
                "from the selected wheel directory"
            } else if self.options.wheels.is_empty() {
                "requires retained copies"
            } else {
                "from local files"
            };
            writeln!(out, "  Packages  {} bytes, {source}", self.locked_bytes)?;
            if self.wheel_directory.is_some() {
                writeln!(
                    out,
                    "            Filenames and sizes match. Archive contents remain unverified."
                )?;
            }
            for (index, wheel) in self.job.wheels.iter().enumerate() {
                let (review, file) = self
                    .plan
                    .select_wheel(wheel.key(), LOCK_LIMIT)
                    .map_err(|_| io::ErrorKind::InvalidData)?;
                write!(
                    out,
                    "            {}. {} {}   ·   {} bytes",
                    index + 1,
                    review.name.as_bytes().escape_ascii(),
                    review.version.as_bytes().escape_ascii(),
                    file.bytes.ok_or(io::ErrorKind::InvalidData)?
                )?;
                if wheel.direct {
                    write!(out, "   ·   direct")?;
                }
                for (i, (_, name)) in self.parents(&wheel.required_by)?.into_iter().enumerate() {
                    let prefix = if i == 0 { "   ·   required by " } else { ", " };
                    write!(out, "{prefix}{}", name.as_bytes().escape_ascii())?;
                }
                writeln!(out)?;
            }
            if self.wheel_directory.is_some() {
                writeln!(
                    out,
                    "            After approval, Slingy checks the bytes, SHA-256, build labels and requirements."
                )?;
            } else {
                writeln!(
                    out,
                    "            Wheel requirements are checked after approval, before the script runs."
                )?;
            }
        }
        if !self.job.import_modules.is_empty() {
            writeln!(
                out,
                "  Imports   New environments sample named modules before and after the script"
            )?;
            writeln!(
                out,
                "            An import failure can identify a module, line or wheel here."
            )?;
        }
        for check in &self.plan.verification {
            writeln!(
                out,
                "  Check     @{}   ·   {}   ·   {}",
                check.check(),
                check.stdout_metric().ok_or(io::ErrorKind::InvalidData)?,
                check.timeout_label()
            )?;
        }
        writeln!(
            out,
            "  Limit     {} ms for the script, 64 KiB stdout, 16 KiB stderr",
            self.timeout.as_millis()
        )
    }

    pub(super) fn describe(
        &self,
        out: &mut dyn Write,
        main: &LocalMain<'_>,
        selection: Selection,
        worker: &PythonWorker,
    ) -> io::Result<()> {
        writeln!(out, "Slingy   ·   Experimental offline Python run\n")?;
        writeln!(out, "  Project   \"{}\"", visible(&main.checkout_path()))?;
        writeln!(out, "  State     \"{}\"", visible(main.state_path()))?;
        if let Some(head) = selection.active {
            writeln!(out, "  Main      H{}", head.revision())?;
        }
        self.scope(out)?;
        writeln!(
            out,
            "  Script    \"{}\"",
            self.job.script.as_bytes().escape_ascii()
        )?;
        if let (Some(input), Some(name)) = (&self.job.input, &self.job.input_env) {
            writeln!(
                out,
                "  Read      \"{}\" via {name}=/dev/stdin",
                input.as_bytes().escape_ascii()
            )?;
        }
        for (i, path) in self.options.wheels.iter().enumerate() {
            writeln!(out, "  Wheel {}   \"{}\"", i + 1, visible(path))?;
        }
        if let (Some(path), Some(directory)) = (&self.options.wheel_dir, &self.wheel_directory) {
            writeln!(out, "  Library   \"{}\"", visible(path))?;
            for (i, name) in directory.names().enumerate() {
                writeln!(
                    out,
                    "  Wheel {}   \"{}\"",
                    i + 1,
                    name.as_bytes().escape_ascii()
                )?;
            }
        }
        for tool in worker.executables() {
            writeln!(out, "  Tool      \"{}\"", visible(tool))?;
        }
        writeln!(
            out,
            "\nOnly run code and wheels you trust. These restrictions are experimental."
        )?;
        writeln!(
            out,
            "Probe Python, read the script and selected input (up to 1 MiB each),"
        )?;
        writeln!(
            out,
            "then run once with no project writes or network access."
        )?;
        if !self.job.wheels.is_empty() {
            writeln!(
                out,
                "Verify and stage locked wheels. Supplied wheels can stay in private storage."
            )?;
            writeln!(
                out,
                "A new environment can add up to 128 MiB of unpacked files."
            )?;
        }
        writeln!(
            out,
            "Private preparation can recover the registry and leave inactive files."
        )?;
        writeln!(
            out,
            "Passing output appears here, escaped. Switching Main needs a separate decision."
        )
    }
}

impl Passed<'_> {
    pub(super) fn show(&self, out: &mut dyn Write) -> io::Result<()> {
        let bytes = &self.output.stdout;
        let shown = bytes.len().min(4096);
        writeln!(
            out,
            "\n  Script output (escaped, {shown} of {} bytes)",
            bytes.len()
        )?;
        writeln!(out, "  \"{}\"", bytes[..shown].escape_ascii())?;
        writeln!(
            out,
            "\n  Passed    @{} on CPython {}",
            self.review.plan.task, self.output.version
        )?;
        for rule in &self.review.plan.verification {
            let subject = rule.stdout_metric().ok_or(io::ErrorKind::InvalidData)?;
            if subject == "stdout.number" {
                writeln!(
                    out,
                    "            @{}   ·   {subject} within range",
                    rule.check()
                )?;
                continue;
            }
            let value = count(bytes, subject).ok_or(io::ErrorKind::InvalidData)?;
            writeln!(
                out,
                "            @{}   ·   {subject} = {value}",
                rule.check()
            )?;
        }
        if !self.review.job.wheels.is_empty() {
            writeln!(out, "  Packages  Wheel requirements checked")?;
            if self.inactive_requirements > 0 {
                writeln!(
                    out,
                    "            No extras selected   ·   {} inactive",
                    self.inactive_requirements
                )?;
            }
        }
        if !self.review.job.import_modules.is_empty() {
            super::imports::display(out, &self.imports, &self.runtime)?;
        }
        Ok(())
    }
}
