use super::metrics::count;
use super::trial::Passed;
use super::{LOCK_LIMIT, LocalMain, PythonWorker, Review, Selection};
use crate::init::visible;
use serde_json::json;
use std::io::{self, Write};

impl Review<'_> {
    pub(super) fn preview(&self, out: &mut dyn Write) -> io::Result<()> {
        if self.options.json {
            let restore = self.options.checkpoint;
            let result = json!({
                "schema": 1,
                "action": if restore.is_some() { "restore" } else { "run" },
                "outcome": "ok", "preview": true, "changed": false, "verified": false,
                "task": self.plan.task, "case": self.plan.case, "target": self.plan.target,
                "restore": restore.map(|number| format!("H{number}")),
                "fresh": self.options.fresh, "has_input": self.job.input.is_some(),
                "checks": self.plan.verification, "timeout_ms": self.timeout.as_millis(),
                "wheels": self.job.wheels.len(), "locked_bytes": self.locked_bytes,
            });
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
            let source = if self.options.wheels.is_empty() {
                "retained"
            } else {
                "from local files"
            };
            writeln!(out, "  Packages  {} bytes, {source}", self.locked_bytes)?;
            for (index, wheel) in self.job.wheels.iter().enumerate() {
                let (review, file) = self
                    .plan
                    .select_wheel(wheel.key(), LOCK_LIMIT)
                    .map_err(|_| io::ErrorKind::InvalidData)?;
                writeln!(
                    out,
                    "            {}. {} {}   ·   {} bytes",
                    index + 1,
                    review.name.as_bytes().escape_ascii(),
                    review.version.as_bytes().escape_ascii(),
                    file.bytes.ok_or(io::ErrorKind::InvalidData)?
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
        if !self.review.job.import_modules.is_empty() {
            super::imports::display(out, &self.imports, &self.runtime)?;
        }
        Ok(())
    }
}
