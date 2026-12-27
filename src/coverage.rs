//! Optional adapter for the cargo-affected v1 full report. This is a source
//! of test names for quick feedback. Never run commands from an artifact.
use std::collections::BTreeSet;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::git::ChangeSet;
use crate::plan::Decision;
use crate::rust_tests::Names;
use crate::workspace::Kind;

#[derive(Deserialize)]
struct Report {
    schema_version: u8,
    cache: Cache,
    selection: Selection,
}

#[derive(Deserialize)]
struct Cache {
    status: String,
    collect_shas: Vec<Anchor>,
}

#[derive(Deserialize)]
struct Anchor {
    sha: String,
}

#[derive(Deserialize)]
struct Selection {
    changed_files: Vec<Changed>,
    selected_tests: Vec<Test>,
}

#[derive(Deserialize)]
struct Changed {
    path: String,
}

#[derive(Deserialize)]
struct Test {
    binary_id: String,
    test_name: String,
}

fn binary_id(target: &Decision) -> String {
    match target.kind {
        Kind::Lib => target.package.clone(),
        Kind::Test => format!("{}::{}", target.package, target.name),
        other => format!("{}::{other}/{}", target.package, target.name),
    }
}

pub fn read(path: &Path, changes: &ChangeSet, targets: &[Decision]) -> Result<Names> {
    let file =
        File::open(path).with_context(|| format!("opening coverage report {}", path.display()))?;
    let report: Report = serde_json::from_reader(BufReader::new(file))
        .context("expected cargo affected status --report-detail full output")?;
    ensure!(
        report.schema_version == 1
            && matches!(
                report.cache.status.as_str(),
                "hit-exact" | "hit-with-divergence"
            ),
        "no usable coverage in report"
    );
    ensure!(
        report.cache.collect_shas.len() == 1 && report.cache.collect_shas[0].sha == changes.base,
        "coverage must be anchored at the base revision"
    );
    let files: BTreeSet<_> = report
        .selection
        .changed_files
        .into_iter()
        .map(|f| f.path)
        .collect();
    ensure!(
        files == changes.paths,
        "coverage paths differ from the requested diff"
    );
    let mut names = Names::new();
    for test in report.selection.selected_tests {
        let name = test.test_name;
        ensure!(
            !name.starts_with('-') && !name.is_empty() && !name.chars().any(char::is_control),
            "invalid coverage test name"
        );
        let target = targets
            .iter()
            .find(|d| binary_id(d) == test.binary_id && !d.build_only)
            .with_context(|| format!("coverage binary outside test scope: {}", test.binary_id))?;
        names.entry(target.id.clone()).or_default().insert(name);
    }
    Ok(names)
}
