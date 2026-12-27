//! Offline Cargo inventory. Include optional, development, build and
//! target-specific path edges even when Cargo might deactivate some of them.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use cargo_metadata::{MetadataCommand, Target as CargoTarget};
use serde::Serialize;

use crate::git::{Layout, Repo};

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Lib,
    Bin,
    Test,
    Example,
    Bench,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Lib => "lib",
            Self::Bin => "bin",
            Self::Test => "test",
            Self::Example => "example",
            Self::Bench => "bench",
        })
    }
}

impl Kind {
    pub fn of(t: &CargoTarget) -> Self {
        if t.is_bin() {
            Self::Bin
        } else if t.is_test() {
            Self::Test
        } else if t.is_example() {
            Self::Example
        } else if t.is_bench() {
            Self::Bench
        } else {
            Self::Lib
        }
    }
}

#[derive(Debug)]
pub struct Target {
    pub kind: Kind,
    pub name: String,
    pub src: String,
    pub test: bool,
    pub custom: bool,
    pub conditional: bool,
    pub doctest: bool,
}

impl Target {
    pub fn id(&self, package: &str) -> String {
        format!("{package}:{}:{}", self.kind, self.name)
    }
}

#[derive(Debug)]
pub struct Package {
    pub name: String,
    pub root: String,
    pub default_member: bool,
    pub targets: Vec<Target>,
    pub build_script: Option<String>,
    pub proc_macro: bool,
}

#[derive(Debug, Default)]
pub struct Workspace {
    pub packages: BTreeMap<String, Package>,
    pub reverse: BTreeMap<String, BTreeSet<String>>,
}

fn relative(path: &Path, root: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)
        .with_context(|| format!("{} is outside workspace", path.display()))?
        .to_str()
        .context("non-UTF-8 Cargo path")?
        .replace('\\', "/"))
}

fn custom_harness(manifest: &toml::Table, kind: Kind, target_name: &str) -> bool {
    let Some(section) = manifest.get(&kind.to_string()) else {
        return false;
    };
    let entries = section
        .as_array()
        .map_or(std::slice::from_ref(section), |v| v.as_slice());
    entries.iter().any(|entry| {
        entry
            .get("name")
            .and_then(toml::Value::as_str)
            .is_none_or(|name| name == target_name)
            && entry.get("harness").and_then(toml::Value::as_bool) == Some(false)
    })
}

impl Workspace {
    pub fn load(root: &Path) -> Result<Self> {
        let meta = MetadataCommand::new()
            .current_dir(root)
            .manifest_path(root.join("Cargo.toml"))
            .no_deps()
            .other_options(vec!["--offline".into()])
            .exec()
            .context("reading Cargo workspace metadata")?;
        ensure!(
            meta.workspace_root.as_std_path() == root,
            "start in the Cargo workspace root ({})",
            meta.workspace_root
        );
        let mut ws = Workspace::default();
        for pkg in &meta.packages {
            let name = pkg.name.to_string();
            let path = pkg.manifest_path.as_std_path();
            let manifest: toml::Table = toml::from_str(&fs::read_to_string(path)?)?;
            let mut package = Package {
                name: name.clone(),
                root: relative(path.parent().context("manifest has no parent")?, root)?,
                default_member: meta.workspace_default_members.contains(&pkg.id),
                targets: vec![],
                build_script: None,
                proc_macro: false,
            };
            for t in &pkg.targets {
                let src = relative(t.src_path.as_std_path(), root)?;
                if t.is_custom_build() {
                    package.build_script = Some(src);
                    continue;
                }
                package.proc_macro |= t.is_proc_macro();
                let kind = Kind::of(t);
                package.targets.push(Target {
                    name: t.name.clone(),
                    kind,
                    src,
                    test: t.test,
                    doctest: t.doctest,
                    custom: custom_harness(&manifest, kind, &t.name),
                    conditional: !t.required_features.is_empty(),
                });
            }
            package
                .targets
                .sort_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));
            ensure!(
                ws.packages.insert(name, package).is_none(),
                "ambiguous workspace package"
            );
        }
        for pkg in &meta.packages {
            for dep in &pkg.dependencies {
                // The package name (not the local rename) also covers in-workspace
                // patches. A spurious edge only widens the advisory selection.
                if ws.packages.contains_key(&dep.name) {
                    ws.reverse
                        .entry(dep.name.clone())
                        .or_default()
                        .insert(pkg.name.to_string());
                }
            }
        }
        Ok(ws)
    }

    pub fn has_target(&self, id: &str) -> bool {
        let Some((name, _)) = id.split_once(':') else {
            return false;
        };
        self.packages
            .get(name)
            .is_some_and(|p| p.targets.iter().any(|t| t.id(name) == id))
    }

    pub fn owner(&self, path: &str) -> Option<(&Package, String)> {
        self.packages
            .values()
            .filter_map(|p| {
                let tail = Path::new(path).strip_prefix(&p.root).ok()?.to_str()?;
                Some((p, tail.to_owned()))
            })
            .max_by_key(|(p, _)| p.root.len())
    }
}

/// Identical layouts share one Cargo invocation during a history replay.
#[derive(Default)]
pub struct Inventory {
    cached: Option<(Layout, Workspace)>,
    manifests: BTreeMap<String, String>,
}

impl Inventory {
    pub fn revision(&mut self, repo: &Repo, sha: &str) -> Result<&Workspace> {
        let layout = repo.layout(sha)?;
        if self.cached.as_ref().is_none_or(|(old, _)| *old != layout) {
            let tmp = tempfile::tempdir()?;
            layout.materialize(repo, tmp.path(), &mut self.manifests)?;
            let ws = Workspace::load(&dunce::canonicalize(tmp.path().join(&repo.prefix))?)?;
            self.cached = Some((layout, ws));
        }
        Ok(&self
            .cached
            .as_ref()
            .context("missing workspace snapshot")?
            .1)
    }
}
