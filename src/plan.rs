use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use anyhow::{Result, bail, ensure};
use glob::Pattern;
use serde::Serialize;

use crate::baseline::Baseline;
use crate::git::{ChangeSet, Repo};
use crate::invocation::{Role, Scope};
use crate::policy::Policy;
use crate::rust_tests::{self, Names, module_hint};
use crate::workspace::{Kind, Workspace};

#[derive(Debug, Serialize)]
pub struct Plan {
    pub schema_version: u8,
    pub changes: ChangeSet,
    /// The original Cargo arguments, with no shell interpretation.
    pub cargo: Vec<String>,
    pub fallback: Option<String>,
    pub targets: Vec<Decision>,
    pub required_bins: BTreeSet<String>,
    pub focus: Vec<Vec<String>>,
    pub quick: Vec<Step>,
    pub focused_packages: BTreeSet<String>,
    pub edited_tests: Names,
    pub covered_tests: Names,
}

#[derive(Debug, Serialize)]
pub struct Step {
    pub target: String,
    pub cargo: Vec<String>,
    pub shared_lib_filter: bool,
}

impl Step {
    pub fn applies_to(&self, target: &Decision) -> bool {
        self.target == target.id || (self.shared_lib_filter && target.kind == Kind::Lib)
    }

    pub fn matches(&self, test: &str) -> bool {
        let Some(i) = self.cargo.iter().position(|arg| arg == "--") else {
            return true;
        };
        let filters = &self.cargo[i + 1..];
        if filters.first().is_some_and(|arg| arg == "--exact") {
            filters[1..].iter().any(|name| name == test)
        } else {
            filters.iter().any(|name| test.contains(name))
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Decision {
    pub id: String,
    pub package: String,
    pub kind: Kind,
    pub name: String,
    pub source: String,
    pub build: bool,
    pub run: bool,
    pub build_only: bool,
    pub custom_harness: bool,
    pub always_run: bool,
    pub doctests: bool,
    pub reason: String,
    pub input: Option<String>,
    pub via: Vec<String>,
}

#[derive(Clone, Debug)]
struct Impact {
    input: String,
    via: Vec<String>,
}

#[derive(Default)]
struct Impacts {
    packages: BTreeMap<String, Impact>,
    tests: BTreeMap<String, String>,
    runtime: BTreeMap<String, String>,
    compiler_inputs: BTreeMap<String, String>,
    shared_inputs: BTreeSet<String>,
    hints: BTreeMap<String, BTreeSet<String>>,
}

impl Impacts {
    fn analyze(
        ws: &Workspace,
        policy: &Policy,
        changes: &ChangeSet,
        prefix: &str,
        baseline: &Baseline,
    ) -> Result<Self> {
        let mut result = Self::default();
        ensure!(!changes.paths.is_empty(), "empty diff");
        for file in &changes.paths {
            let Some(path) = file.strip_prefix(prefix) else {
                bail!("change outside workspace: {file}");
            };
            let filename = path.rsplit('/').next().unwrap_or(path);
            if matches!(
                filename,
                "Cargo.toml"
                    | "Cargo.lock"
                    | "build.rs"
                    | "rust-toolchain"
                    | "rust-toolchain.toml"
                    | "sears.toml"
            ) || path.split('/').any(|p| p == ".cargo")
            {
                bail!("build or policy input changed: {file}");
            }
            let owner = ws.owner(path);
            if let Some(targets) = baseline.inputs.get(path) {
                for id in targets {
                    if let Some((name, _)) = id.split_once(':')
                        && ws.packages.contains_key(name)
                    {
                        result
                            .packages
                            .entry(name.into())
                            .or_insert_with(|| Impact {
                                input: file.clone(),
                                via: vec![name.to_owned()],
                            });
                        result.compiler_inputs.insert(id.clone(), file.clone());
                        // Cross-package includes can bypass the dependency graph.
                        // Keep the consuming harness intact even in quick mode.
                        if owner.as_ref().is_none_or(|(pkg, _)| pkg.name != name) {
                            result.shared_inputs.insert(id.clone());
                        }
                    }
                }
            }
            let mut declared = false;
            for rule in &policy.runtime {
                if rule.if_present && !ws.has_target(&rule.target) {
                    continue;
                }
                for pattern in &rule.inputs {
                    if Pattern::new(pattern)?.matches(path) {
                        result.runtime.insert(rule.target.clone(), file.clone());
                        declared = true;
                    }
                }
            }
            let Some((pkg, local)) = owner else {
                if declared {
                    continue;
                }
                bail!("unowned input: {file}");
            };
            if pkg.build_script.as_deref() == Some(path) || pkg.proc_macro {
                bail!("build script or procedural macro input: {file}");
            }
            // Shaders, schemas and other assets under src/ are often included by rustc.
            let source = local.starts_with("src/");
            let target = pkg.targets.iter().find(|t| t.src == path);
            if source || target.is_some_and(|t| matches!(t.kind, Kind::Bin | Kind::Lib)) {
                result
                    .packages
                    .entry(pkg.name.clone())
                    .or_insert_with(|| Impact {
                        input: file.clone(),
                        via: vec![pkg.name.clone()],
                    });
                if let Some(hint) = module_hint(&local) {
                    result
                        .hints
                        .entry(pkg.name.clone())
                        .or_default()
                        .insert(hint);
                }
            } else if local.starts_with("tests/")
                || local.starts_with("benches/")
                || local.starts_with("examples/")
                || target.is_some()
            {
                // Tests may import helpers or even other test roots. A bare
                // filename is never enough to prove one test is isolated.
                result
                    .tests
                    .entry(pkg.name.clone())
                    .or_insert_with(|| file.clone());
            } else if !declared {
                bail!("unknown input: {file}");
            }
        }
        let mut queue: VecDeque<_> = result.packages.keys().cloned().collect();
        while let Some(package) = queue.pop_front() {
            for dependent in ws.reverse.get(&package).into_iter().flatten() {
                if result.packages.contains_key(dependent) {
                    continue;
                }
                let mut reason = result.packages[&package].clone();
                reason.via.push(dependent.clone());
                result.packages.insert(dependent.clone(), reason);
                queue.push_back(dependent.clone());
            }
        }
        for rule in &policy.runtime {
            for binary in &rule.binaries {
                let package = binary.split(':').next().unwrap_or_default();
                if let Some(impact) = result.packages.get(package) {
                    result
                        .runtime
                        .insert(rule.target.clone(), impact.input.clone());
                }
            }
        }
        Ok(result)
    }
}

impl Plan {
    pub fn new(changes: ChangeSet, cargo: &[String], policy: &Policy) -> Self {
        Self {
            schema_version: 1,
            changes,
            cargo: cargo.to_owned(),
            targets: vec![],
            required_bins: policy.required_bins.clone(),
            fallback: None,
            focus: vec![],
            quick: vec![],
            focused_packages: BTreeSet::new(),
            edited_tests: Names::new(),
            covered_tests: Names::new(),
        }
    }

    pub fn widen(&mut self, reason: String) {
        for decision in &mut self.targets {
            decision.build = true;
            decision.run = !decision.build_only;
            decision.reason = "full fallback".into();
            decision.input = None;
            decision.via.clear();
        }
        self.fallback = Some(reason);
        self.focus = vec![self.cargo.clone()];
        self.focused_packages = self.targets.iter().map(|d| d.package.clone()).collect();
        self.quick.clear();
    }

    pub fn analyze(
        &mut self,
        ws: &Workspace,
        policy: &Policy,
        repo: &Repo,
        baseline: &Baseline,
        coverage: Option<&Path>,
    ) -> Result<()> {
        let scope = Scope::parse(&self.cargo)?;
        scope.validate(&ws.packages.values().collect::<Vec<_>>())?;
        policy.validate(ws)?;
        let facts = Impacts::analyze(ws, policy, &self.changes, &repo.prefix, baseline);
        let empty = Impacts::default();
        let evidence = facts.as_ref().unwrap_or(&empty);
        for pkg in ws.packages.values().filter(|p| scope.includes(p)) {
            for t in &pkg.targets {
                let Some(role) = scope.role(t) else { continue };
                let id = t.id(&pkg.name);
                let impact = evidence.packages.get(&pkg.name);
                let mut input = None;
                let mut via = Vec::new();
                let mut selected = true;
                let reason = if t.custom {
                    "custom test harness"
                } else if policy.always_run.contains(&id) {
                    "always run by policy"
                } else if let Some(change) = evidence.runtime.get(&id) {
                    input = Some(change.clone());
                    "runtime input"
                } else if let Some(change) = evidence.compiler_inputs.get(&id) {
                    input = Some(change.clone());
                    "compiler input"
                } else if let Some(impact) = impact {
                    via = impact.via.clone();
                    input = Some(impact.input.clone());
                    if via.len() == 1 {
                        "package source"
                    } else {
                        "reverse dependency"
                    }
                } else if let Some(file) = evidence.tests.get(&pkg.name) {
                    input = Some(file.clone());
                    "package test or shared helper"
                } else {
                    selected = false;
                    "no known changed input"
                };
                let build_only = role == Role::Build;
                let required = policy.required_bins.contains(&id);
                self.targets.push(Decision {
                    id: id.clone(),
                    package: pkg.name.clone(),
                    kind: t.kind,
                    name: t.name.clone(),
                    source: t.src.clone(),
                    custom_harness: t.custom,
                    always_run: t.custom
                        || policy.always_run.contains(&id)
                        || evidence.runtime.contains_key(&id)
                        || evidence.shared_inputs.contains(&id),
                    doctests: scope.default_targets() && t.doctest && t.kind == Kind::Lib,
                    build: required || selected,
                    run: selected && !build_only,
                    build_only,
                    reason: if required && !selected {
                        "required output".into()
                    } else {
                        reason.into()
                    },
                    input,
                    via,
                });
            }
        }
        let evidence = facts?;
        ensure!(!self.targets.is_empty(), "no matching Cargo targets");
        ensure!(
            !scope.features,
            "explicit feature set requires unchanged Cargo selection"
        );
        ensure!(
            scope.all_features
                || !ws
                    .packages
                    .values()
                    .filter(|p| scope.includes(p))
                    .flat_map(|p| &p.targets)
                    .any(|t| t.conditional && scope.role(t).is_some()),
            "a target requires conditional features"
        );
        if let Some(path) = coverage {
            self.covered_tests = crate::coverage::read(path, &self.changes, &self.targets)?;
            for target in &mut self.targets {
                if self.covered_tests.contains_key(&target.id) && !target.run {
                    target.build = true;
                    target.run = true;
                    target.reason = "coverage report".into();
                }
            }
        }
        self.focused_packages = self
            .targets
            .iter()
            .filter(|d| d.build)
            .map(|d| d.package.clone())
            .collect();
        ensure!(
            self.targets.iter().any(|d| d.run),
            "no runnable impact in this Cargo scope"
        );
        if self
            .targets
            .iter()
            .all(|d| self.focused_packages.contains(&d.package))
        {
            self.focus = vec![self.cargo.clone()];
        } else {
            // A named selector may only exist in a package we would otherwise
            // drop. Such a narrowed Cargo command would fail before running.
            scope.validate_target_names(
                &ws.packages
                    .values()
                    .filter(|p| self.focused_packages.contains(&p.name))
                    .collect::<Vec<_>>(),
            )?;
            let mut argv = vec![String::from("test")];
            argv.extend(scope.common.iter().cloned());
            for pkg in &self.focused_packages {
                argv.extend(["-p".into(), pkg.to_owned()]);
            }
            argv.extend(scope.targets());
            self.focus = vec![argv];
        }
        self.edited_tests = rust_tests::edited(repo, &self.changes, ws);
        self.edited_tests
            .retain(|id, _| self.targets.iter().any(|d| &d.id == id && d.run));
        self.quick = self.quick_commands(&scope, &evidence, ws);
        Ok(())
    }

    /// Module names are a prioritization hint only. Run custom and required
    /// harnesses intact. Never forward a libtest filter to a custom harness.
    fn quick_commands(&self, scope: &Scope, impacts: &Impacts, ws: &Workspace) -> Vec<Step> {
        let mut requested = self.edited_tests.clone();
        for (id, names) in &self.covered_tests {
            requested
                .entry(id.clone())
                .or_default()
                .extend(names.iter().cloned());
        }
        let mut suites = Vec::new();
        let mut pinned = Vec::new();
        let eligible: Vec<_> = ws
            .packages
            .values()
            .filter(|p| scope.includes(p))
            .flat_map(|p| {
                p.targets
                    .iter()
                    .map(move |target| (p.name.as_str(), target))
            })
            .collect();
        for d in self.targets.iter().filter(|d| d.run) {
            let mut command = vec![String::from("test")];
            command.extend(scope.common.iter().cloned());
            // Preserve package selection for unique targets. Reducing the package
            // set can change feature unification and cause a second cold build.
            let unique = eligible.iter().all(|(pkg, other)| {
                *pkg == d.package
                    || other.kind != d.kind
                    || (d.kind != Kind::Lib && other.name != d.name)
            });
            // Ordinary libraries can share a filter. Don't pass libtest flags
            // to another package's harness or activate test=false libraries.
            let shared_lib = d.kind == Kind::Lib
                && !d.always_run
                && eligible
                    .iter()
                    .all(|(_, t)| t.kind != Kind::Lib || (!t.custom && t.test));
            let step = |cargo| Step {
                target: d.id.clone(),
                cargo,
                shared_lib_filter: shared_lib && !unique,
            };
            if unique || shared_lib {
                command.extend(scope.package_args());
            } else {
                command.extend(["-p".into(), d.package.clone()]);
            }
            command.push(format!("--{}", d.kind));
            if d.kind != Kind::Lib {
                command.push(d.name.clone());
            }
            if d.always_run {
                pinned.push(step(command));
            } else if let Some(names) = requested.get(&d.id) {
                if names.iter().map(String::len).sum::<usize>() < 12_000 {
                    command.extend(["--".into(), "--exact".into()]);
                    command.extend(names.iter().cloned());
                }
                suites.push(step(command));
            } else if !requested.is_empty() {
                continue;
            } else if d.kind == Kind::Lib {
                if let Some(hints) = impacts.hints.get(&d.package) {
                    command.push("--".into());
                    command.extend(hints.iter().cloned());
                    suites.push(step(command));
                }
            } else if d.kind == Kind::Test
                && self
                    .changes
                    .paths
                    .iter()
                    .any(|file| Path::new(file).ends_with(&d.source))
            {
                suites.push(step(command));
            }
        }
        if !suites.is_empty() {
            suites.extend(pinned);
        }
        suites
    }
}
