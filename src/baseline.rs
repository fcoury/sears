//! Full audits supply positive compile edges only. We never infer that an
//! unseen file is irrelevant, or read an executable path out of a report.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
struct Audit {
    schema_version: u8,
    mode: String,
    plan: Previous,
    runs: Vec<Run>,
    exit_code: i32,
    partial: bool,
}

#[derive(Deserialize)]
struct Previous {
    cargo: Vec<String>,
    changes: Revision,
}

#[derive(Deserialize)]
struct Revision {
    head: String,
    working_tree: bool,
}

#[derive(Deserialize)]
struct Run {
    exit_code: i32,
    build_ms: Option<u64>,
    artifacts: Vec<Inputs>,
}

#[derive(Deserialize)]
struct Inputs {
    id: String,
    inputs: BTreeSet<String>,
}

#[derive(Default)]
pub struct Baseline {
    pub inputs: BTreeMap<String, BTreeSet<String>>,
}

impl Baseline {
    pub fn load(path: &Path, base: &str, cargo: &[String]) -> Result<Self> {
        let file =
            File::open(path).with_context(|| format!("opening baseline {}", path.display()))?;
        let audit: Audit =
            serde_json::from_reader(BufReader::new(file)).context("invalid baseline")?;
        ensure!(
            audit.schema_version == 1
                && audit.mode == "audit"
                && !audit.partial
                && audit.exit_code == 0
                && audit.runs.len() == 1
                && audit.runs[0].exit_code == 0
                && audit.runs[0].build_ms.is_some(),
            "baseline must be a successful full Sears audit"
        );
        ensure!(
            !audit.plan.changes.working_tree && audit.plan.changes.head == base,
            "baseline must describe the clean base revision"
        );
        ensure!(
            audit.plan.cargo == cargo,
            "baseline used a different Cargo invocation"
        );
        let mut evidence = Self::default();
        for run in audit.runs {
            for artifact in run.artifacts {
                for path in artifact.inputs {
                    evidence
                        .inputs
                        .entry(path)
                        .or_default()
                        .insert(artifact.id.clone());
                }
            }
        }
        ensure!(
            !evidence.inputs.is_empty(),
            "baseline contains no compiler inputs"
        );
        Ok(evidence)
    }
}
