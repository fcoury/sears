//! Run Cargo directly. Test results never determine the process status by
//! parsing human output. Cargo's exit status is authoritative.
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use anyhow::{Context, Result};
use cargo_metadata::{Artifact, Message};
use serde::Serialize;

use crate::plan::Plan;
use crate::workspace::Kind;

#[derive(Serialize, Default)]
pub struct Run {
    pub cargo: Vec<String>,
    pub exit_code: i32,
    pub elapsed_ms: u64,
    pub build_ms: Option<u64>,
    pub built: usize,
    pub fresh: usize,
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    pub filtered: usize,
    pub first_failure_ms: Option<u64>,
    pub failures: Vec<String>,
    pub failed_targets: Vec<String>,
    pub artifacts: Vec<Observed>,
    pub widened: bool,
    #[serde(skip)]
    suite_size: Option<usize>,
}

#[derive(Serialize)]
pub struct Observed {
    pub id: String,
    pub features: Vec<String>,
    pub test: bool,
    pub executable: Option<String>,
    pub fresh: bool,
    pub inputs: BTreeSet<String>,
}

fn millis(since: Instant) -> u64 {
    since.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
}

fn input_path(root: &Path, path: &Path) -> Option<String> {
    let path = if path.is_absolute() {
        path.strip_prefix(root).ok()?
    } else {
        path
    };
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => result.push(part),
            Component::CurDir => {}
            Component::ParentDir if result.pop() => {}
            _ => return None,
        }
    }
    (!result.starts_with("target")).then(|| result.to_string_lossy().replace('\\', "/"))
}

fn dep_inputs(root: &Path, artifact: &Artifact) -> BTreeSet<String> {
    // rustc writes additional phony rules for each prerequisite. They avoid
    // splitting a list of escaped Makefile paths on whitespace.
    let mut files = BTreeSet::new();
    for output in &artifact.filenames {
        let Some(stem) = output.file_stem() else {
            continue;
        };
        for name in [stem, stem.strip_prefix("lib").unwrap_or(stem)] {
            let depfile = output.with_file_name(format!("{name}.d"));
            let Ok(text) = fs::read_to_string(depfile) else {
                continue;
            };
            for line in text.lines().filter(|s| !s.starts_with('#')) {
                let Some(path) = line.strip_suffix(':') else {
                    continue;
                };
                let unescaped = path.replace("\\ ", " ");
                if let Some(path) = input_path(root, Path::new(&unescaped)) {
                    files.insert(path);
                }
            }
            break;
        }
    }
    files
}

impl Run {
    fn artifact(&mut self, root: &Path, artifact: Artifact, plan: &Plan) {
        if artifact.fresh {
            self.fresh += 1;
        } else {
            self.built += 1;
        }
        let Ok(path) = artifact.target.src_path.as_std_path().strip_prefix(root) else {
            return;
        };
        let source = path.to_string_lossy().replace('\\', "/");
        let kind = Kind::of(&artifact.target);
        let Some(t) = plan
            .targets
            .iter()
            .find(|t| t.source == source && t.name == artifact.target.name && t.kind == kind)
        else {
            return;
        };
        self.artifacts.push(Observed {
            id: t.id.clone(),
            inputs: dep_inputs(root, &artifact),
            features: artifact.features,
            executable: artifact.executable.map(|p| p.to_string()),
            test: artifact.profile.test,
            fresh: artifact.fresh,
        });
    }

    fn text(&mut self, line: &str, start: Instant) {
        if self.suite_size.is_none()
            && let Some(rest) = line.strip_prefix("running ")
            && let Some((count, "test" | "tests")) = rest.split_once(' ')
        {
            self.suite_size = count.parse().ok();
        }
        if let Some(summary) = line.strip_prefix("test result: ") {
            let (mut passed, mut failed, mut ignored, mut measured, mut filtered) =
                (0usize, 0usize, 0usize, 0usize, 0usize);
            for part in summary.split([';', '.']) {
                let mut words = part.split_whitespace();
                let Some(n) = words.next().and_then(|v| v.parse::<usize>().ok()) else {
                    continue;
                };
                match words.next() {
                    Some("passed") => passed = n,
                    Some("failed") => failed = n,
                    Some("ignored") => ignored = n,
                    Some("measured") => measured = n,
                    Some("filtered") => filtered = n,
                    _ => (),
                }
            }
            // Some suites re-exec their own binary for individual tests. Count
            // the outer harness once, not every subprocess summary it emits.
            let count = passed
                .saturating_add(failed)
                .saturating_add(ignored)
                .saturating_add(measured);
            if self.suite_size == Some(count) {
                self.suite_size = None;
                self.passed = self.passed.saturating_add(passed);
                self.failed = self.failed.saturating_add(failed);
                self.ignored = self.ignored.saturating_add(ignored);
                self.filtered = self.filtered.saturating_add(filtered);
            }
        }
        if let Some(name) = line
            .strip_prefix("test ")
            .and_then(|s| s.strip_suffix(" ... FAILED"))
        {
            self.first_failure_ms.get_or_insert_with(|| millis(start));
            self.failures.push(name.to_string());
        }
    }
}

fn failed_target(plan: &Plan, line: &str) -> Option<String> {
    let (_, suffix) = line.split_once("to rerun pass ")?;
    let args = shell_words::split(suffix.trim_matches('\x60')).ok()?;
    let package = args
        .windows(2)
        .find(|a| a[0] == "-p")
        .map(|a| a[1].as_str());
    let mut matching = plan.targets.iter().filter(|d| {
        if package.is_some_and(|p| p != d.package) {
            return false;
        }
        let flag = format!("--{}", d.kind);
        if d.kind == Kind::Lib {
            args.iter().any(|a| a == "--lib" || a == "--doc")
        } else {
            args.windows(2).any(|a| a[0] == flag && a[1] == d.name)
        }
    });
    let id = matching.next()?.id.clone();
    matching.next().is_none().then_some(id)
}

pub fn run(root: &Path, plan: &Plan, args: &[String], audit: bool) -> Result<Run> {
    let mut argv = args.to_owned();
    let observe = audit && crate::invocation::Scope::parse(args).is_ok();
    if observe {
        argv.insert(1, "--message-format=json-render-diagnostics".to_owned());
    }
    eprintln!("$ cargo {}", shell_words::join(&argv));
    let start = Instant::now();
    let mut child = Command::new("cargo")
        .args(&argv)
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting cargo test")?;
    let stderr = child.stderr.take().context("missing Cargo stderr")?;
    let stdout = child.stdout.take().context("missing Cargo stdout")?;
    let mut run = Run {
        cargo: argv,
        ..Run::default()
    };
    // Drain both pipes concurrently. Keep JSON stdout exclusively for Sears.
    let (errors, output) = std::thread::scope(|scope| {
        let errors = scope.spawn(move || -> io::Result<Vec<String>> {
            let mut failures = Vec::new();
            for line in BufReader::new(stderr).split(b'\n') {
                let line = line?;
                if let Some(id) = failed_target(plan, &String::from_utf8_lossy(&line)) {
                    failures.push(id);
                }
                let _ = writeln!(io::stderr().lock(), "{}", String::from_utf8_lossy(&line));
            }
            Ok(failures)
        });
        let output = (|| -> io::Result<()> {
            for line in BufReader::new(stdout).split(b'\n') {
                let line = line?;
                if observe
                    && run.build_ms.is_none()
                    && line.starts_with(b"{")
                    && let Ok(msg) = serde_json::from_slice::<Message>(&line)
                {
                    match msg {
                        Message::CompilerArtifact(a) => run.artifact(root, a, plan),
                        Message::BuildFinished(_) => run.build_ms = Some(millis(start)),
                        Message::CompilerMessage(m) => eprintln!("{}", m.message),
                        _ => (),
                    }
                    continue;
                }
                let text = String::from_utf8_lossy(&line);
                run.text(&text, start);
                let _ = writeln!(io::stderr().lock(), "{text}");
            }
            Ok(())
        })();
        (errors.join(), output)
    });
    let status = child.wait()?;
    run.elapsed_ms = millis(start);
    run.exit_code = status.code().unwrap_or(1);
    run.failed_targets = errors.map_err(|_| anyhow::anyhow!("reading Cargo diagnostics"))??;
    output?;
    run.artifacts
        .sort_by(|a, b| (&a.id, a.test).cmp(&(&b.id, b.test)));
    Ok(run)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn does_not_double_count_a_suite_that_spawns_itself() {
        let mut run = Run::default();
        let start = Instant::now();
        for line in [
            "running 98 tests",
            "running 1 test",
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 97 filtered out; finished in 0.13s",
            "test result: ok. 96 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out; finished in 0.82s",
        ] {
            run.text(line, start);
        }
        assert_eq!((run.passed, run.ignored, run.filtered), (96, 2, 0));
    }

    #[test]
    fn compile_inputs_are_workspace_relative_and_stay_inside_it() {
        let root = Path::new("/repo");
        assert_eq!(
            input_path(root, Path::new("app/src/../../shared/file name.txt")).as_deref(),
            Some("shared/file name.txt")
        );
        assert_eq!(input_path(root, Path::new("../outside.rs")), None);
        assert_eq!(input_path(root, Path::new("target/debug/output.rs")), None);
    }
}
