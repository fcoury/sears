use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

use anyhow::Result;
use serde::Serialize;

use crate::execute::Run;
use crate::plan::Plan;

fn print_json(value: &impl Serialize) -> Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, value)?;
    writeln!(stdout)?;
    Ok(())
}

fn command(args: &[String]) -> String {
    format!("cargo {}", shell_words::join(args))
}

pub fn plan(plan: &Plan, json: bool, verbose: bool) -> Result<()> {
    if json {
        return print_json(plan);
    }
    summary(plan, verbose);
    println!("Advisory only. No tests were run.");
    Ok(())
}

pub fn summary(plan: &Plan, verbose: bool) {
    let changes = &plan.changes;
    println!(
        "Sears  {} → {}{}  ·  {} changed paths",
        changes.base.get(..8).unwrap_or(&changes.base),
        changes.head.get(..8).unwrap_or(&changes.head),
        if changes.working_tree {
            " + local edits"
        } else {
            ""
        },
        changes.paths.len()
    );
    if let Some(reason) = &plan.fallback {
        println!("Full suite — {reason}");
    } else {
        let total = plan.targets.iter().filter(|d| !d.build_only).count();
        let run = plan.targets.iter().filter(|d| d.run).count();
        println!(
            "Proposed  {run}/{total} test targets  ·  {} build targets",
            plan.targets.iter().filter(|d| d.build).count()
        );
    }
    let mut groups = BTreeMap::new();
    for t in &plan.targets {
        let decision = if t.run {
            "run"
        } else if t.build {
            "build"
        } else {
            "defer"
        };
        let mut reason = t.reason.clone();
        if let Some(input) = &t.input {
            reason.push_str(&format!("  {input}"));
        }
        if t.via.len() > 1 {
            reason.push_str(&format!("  ({})", t.via.join(" → ")));
        }
        if verbose {
            println!("  {decision:5}  {:36} {reason}", t.id);
        } else {
            *groups
                .entry((decision, t.package.as_str(), reason))
                .or_insert(0) += 1;
        }
    }
    for ((decision, package, reason), count) in groups {
        println!("  {decision:5}  {package} × {count}  {reason}");
    }
    if !plan.required_bins.is_empty() {
        println!(
            "Keep outputs  {}",
            plan.required_bins
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if plan.focus != [plan.cargo.clone()] {
        for argv in &plan.focus {
            println!("Focus  {}", command(argv));
        }
    }
    for step in &plan.quick {
        let display = command(&step.cargo);
        if !verbose
            && display.len() > 160
            && let Some(i) = step.cargo.iter().position(|a| a == "--")
        {
            let count = step.cargo[i + 1..]
                .iter()
                .filter(|a| !a.starts_with('-'))
                .count();
            println!(
                "Quick  {} · {count} filters · use -v for the full command",
                command(&step.cargo[..i])
            );
        } else {
            println!("Quick  {display}");
        }
    }
    println!("Full   {}", command(&plan.cargo));
}

#[derive(Serialize)]
pub struct Execution<'a> {
    schema_version: u8,
    mode: &'static str,
    plan: &'a Plan,
    pub runs: Vec<Run>,
    exit_code: i32,
    partial: bool,
    missed_targets: Vec<String>,
    quick_missed_targets: Vec<String>,
    quick_missed_tests: Vec<String>,
    unverified_targets: BTreeSet<&'a str>,
    unobserved_bins: BTreeSet<&'a str>,
    quick: bool,
    comparison: &'static str,
}

impl<'a> Execution<'a> {
    pub fn new(plan: &'a Plan, audit: bool, quick: bool) -> Self {
        Self {
            schema_version: 1,
            mode: if audit { "audit" } else { "focus" },
            plan,
            runs: vec![],
            exit_code: 0,
            partial: !audit,
            missed_targets: vec![],
            quick_missed_targets: vec![],
            quick_missed_tests: vec![],
            unverified_targets: BTreeSet::new(),
            unobserved_bins: BTreeSet::new(),
            quick,
            comparison: "not_audited",
        }
    }

    pub fn finish(mut self, json: bool) -> Result<i32> {
        for run in &self.runs {
            if run.exit_code != 0 {
                self.exit_code = run.exit_code;
            }
            if run.cargo == self.plan.cargo {
                self.partial = false;
            }
        }
        if self.partial {
            for t in self.plan.targets.iter().filter(|t| !t.build_only) {
                let covered = if self.quick {
                    self.plan.quick.iter().any(|step| {
                        step.target == t.id
                            && !step.cargo.iter().any(|arg| arg == "--")
                            && !t.doctests
                    })
                } else {
                    self.plan.focused_packages.contains(&t.package)
                };
                if !covered || self.exit_code != 0 {
                    self.unverified_targets.insert(&t.id);
                }
            }
        }
        if self.mode == "audit" {
            let run = &self.runs[0];
            for bin in &self.plan.required_bins {
                if !run
                    .artifacts
                    .iter()
                    .any(|a| &a.id == bin && !a.test && a.executable.is_some())
                {
                    self.unobserved_bins.insert(bin);
                }
            }
            for id in &run.failed_targets {
                let Some(target) = self.plan.targets.iter().find(|t| &t.id == id) else {
                    continue;
                };
                if !target.run {
                    self.missed_targets.push(id.clone());
                }
                if self.plan.quick.is_empty() {
                    continue;
                }
                let mut steps = self
                    .plan
                    .quick
                    .iter()
                    .filter(|step| step.applies_to(target))
                    .peekable();
                if steps.peek().is_none() {
                    self.quick_missed_targets.push(id.clone());
                } else if run.failed_targets.len() == 1 {
                    // libtest's text stream doesn't pair individual names with
                    // Cargo targets when multiple harnesses fail.
                    for test in &run.failures {
                        if !steps.clone().any(|step| step.matches(test)) {
                            self.quick_missed_tests.push(test.clone());
                        }
                    }
                }
            }
            self.comparison = if self.plan.fallback.is_some() {
                "full_fallback"
            } else if self.exit_code == 0 {
                "no_failure_observed"
            } else if !self.missed_targets.is_empty() {
                "missed_failure"
            } else if run.failed_targets.is_empty() {
                "unattributed_failure"
            } else {
                "observed_failure_selected"
            };
        }
        if json {
            print_json(&self)?;
        } else {
            for r in &self.runs {
                println!(
                    "{} passed · {} failed · {} filtered · {:.2}s",
                    r.passed,
                    r.failed,
                    r.filtered,
                    r.elapsed_ms as f64 / 1000.0
                );
                if let Some(build) = r.build_ms {
                    println!(
                        "Build  {:.2}s · {} compiled · {} fresh",
                        build as f64 / 1000.0,
                        r.built,
                        r.fresh
                    );
                }
            }
            if self.partial {
                println!(
                    "PARTIAL — {} targets are unverified or filtered. Run sears audit for the full suite.",
                    self.unverified_targets.len()
                );
            }
            if self.mode == "audit" {
                let selected = self.plan.targets.iter().filter(|t| t.run).count();
                let total = self.plan.targets.iter().filter(|t| !t.build_only).count();
                if let Some(reason) = &self.plan.fallback {
                    println!("Full fallback — {reason}");
                } else {
                    println!(
                        "Audit  {selected}/{total} targets proposed · {}",
                        self.comparison.replace('_', " ")
                    );
                }
                for bin in self.unobserved_bins {
                    println!("  Required binary not observed  {bin}");
                }
                for target in self.quick_missed_targets {
                    println!("  Quick plan missed failing target  {target}");
                }
                for test in self.quick_missed_tests {
                    println!("  Quick filters missed failing test  {test}");
                }
                for target in self.missed_targets {
                    println!("  MISSED  {target}");
                }
            }
            if self.exit_code != 0 {
                println!("Cargo failed with exit code {}", self.exit_code);
            }
        }
        Ok(self.exit_code)
    }
}

#[derive(Serialize)]
pub struct Replay {
    schema_version: u8,
    commits: Vec<Sample>,
    full_fallbacks: usize,
    narrowed: usize,
    quick: usize,
}

#[derive(Serialize)]
struct Sample {
    base: String,
    head: String,
    changed_paths: usize,
    rust_change: bool,
    source_packages: Vec<String>,
    edited_tests: usize,
    total: usize,
    selected: usize,
    fallback: Option<String>,
    quick: bool,
}

impl Replay {
    pub fn new() -> Self {
        Self {
            schema_version: 1,
            commits: vec![],
            full_fallbacks: 0,
            narrowed: 0,
            quick: 0,
        }
    }
    pub fn push(&mut self, plan: Plan) {
        let selected = plan.targets.iter().filter(|t| t.run).count();
        let total = plan.targets.iter().filter(|t| !t.build_only).count();
        let quick = !plan.quick.is_empty();
        self.full_fallbacks += usize::from(plan.fallback.is_some());
        self.narrowed += usize::from(selected < total);
        self.quick += usize::from(quick);
        self.commits.push(Sample {
            base: plan.changes.base,
            head: plan.changes.head,
            changed_paths: plan.changes.paths.len(),
            rust_change: plan.changes.paths.iter().any(|p| p.ends_with(".rs")),
            source_packages: plan
                .targets
                .iter()
                .filter_map(|t| t.via.first().cloned())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect(),
            edited_tests: plan.edited_tests.values().map(|names| names.len()).sum(),
            total,
            selected,
            fallback: plan.fallback,
            quick,
        });
    }

    pub fn print(&self, json: bool, verbose: bool) -> Result<()> {
        if json {
            return print_json(self);
        }
        if verbose {
            for c in &self.commits {
                println!(
                    "{}  {}/{}  {}",
                    &c.head[..8],
                    c.selected,
                    c.total,
                    c.fallback
                        .as_deref()
                        .unwrap_or(if c.quick { "quick candidate" } else { "" })
                );
            }
        }
        println!(
            "{} revisions · {} narrowed · {} full fallbacks · {} quick candidates",
            self.commits.len(),
            self.narrowed,
            self.full_fallbacks,
            self.quick
        );
        println!("Estimated target counts only. No tests were run.");
        Ok(())
    }
}
