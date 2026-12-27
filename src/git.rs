//! Git inputs. A revision is resolved once, before any other operation.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

#[derive(Serialize, Debug)]
pub struct ChangeSet {
    pub base: String,
    pub head: String,
    pub working_tree: bool,
    pub paths: BTreeSet<String>,
}

pub struct Repo {
    pub root: PathBuf,
    pub prefix: String,
}

impl Repo {
    pub fn open(path: &Path) -> Result<Self> {
        let root = dunce::canonicalize(path).context("cannot find workspace directory")?;
        let mut repo = Repo {
            root,
            prefix: String::new(),
        };
        repo.prefix = repo
            .git(&["rev-parse", "--show-prefix"])?
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        Ok(repo)
    }

    pub fn git(&self, args: &[&str]) -> Result<String> {
        let out = Command::new("git")
            .args(["--no-optional-locks", "--no-pager", "--literal-pathspecs"])
            .args(args)
            .current_dir(&self.root)
            .output()
            .context("starting git")?;
        ensure!(
            out.status.success(),
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        );
        String::from_utf8(out.stdout).context("Git returned non-UTF-8 data")
    }

    pub fn resolve(&self, rev: &str) -> Result<String> {
        let sha = self
            .git(&[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{rev}^{{commit}}"),
            ])
            .with_context(|| {
                format!("cannot resolve {rev:?}, check the revision and checkout depth")
            })?;
        Ok(sha.trim().to_owned())
    }

    fn diff(&self, base: &str, head: Option<&str>) -> Result<BTreeSet<String>> {
        // Disable rename detection so a move always includes the old and new owners.
        let mut args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-relative",
            "--ignore-submodules=none",
            "--name-only",
            "-z",
            base,
        ];
        args.extend(head);
        args.push("--");
        let files = self.git(&args)?;
        let mut paths: BTreeSet<_> = files.split_terminator('\0').map(String::from).collect();
        if head.is_none() {
            let top = if self.prefix.is_empty() {
                ".".to_string()
            } else {
                "../".repeat(Path::new(&self.prefix).components().count())
            };
            let new = self.git(&[
                "ls-files",
                "--full-name",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
                &top,
            ])?;
            paths.extend(new.split_terminator('\0').map(String::from));
        }
        Ok(paths)
    }

    pub fn changes(
        &self,
        base: Option<&str>,
        head: Option<&str>,
        execute: bool,
    ) -> Result<ChangeSet> {
        let sha = match self.resolve(head.unwrap_or("HEAD")) {
            Ok(sha) => sha,
            Err(_)
                if head.is_none()
                    && base.is_none()
                    && self.git(&["symbolic-ref", "-q", "HEAD"]).is_ok() =>
            {
                // Fresh cargo new projects have no Git object to compare with.
                let paths = self.git(&[
                    "ls-files",
                    "--cached",
                    "--others",
                    "--exclude-standard",
                    "--full-name",
                    "-z",
                ])?;
                return Ok(ChangeSet {
                    base: "unborn".into(),
                    head: "unborn".into(),
                    working_tree: true,
                    paths: paths.split_terminator('\0').map(str::to_owned).collect(),
                });
            }
            Err(err) => return Err(err),
        };
        let dirty = if head.is_none() || execute {
            !self.diff(&self.resolve("HEAD")?, None)?.is_empty()
        } else {
            false
        };
        if execute && head.is_some() && (sha != self.resolve("HEAD")? || dirty) {
            bail!("execution requires a clean checkout of --head; omit --head to test local edits");
        }
        let working_tree = head.is_none() && dirty;
        let base = match base {
            Some(rev) => self.resolve(rev)?,
            None if working_tree => sha.clone(),
            None => {
                // Initial commits and shallow heads have no local parent. Their
                // empty comparison intentionally chooses the full invocation.
                let parents = self.git(&["rev-list", "--max-count=1", "--parents", &sha])?;
                parents.split_whitespace().nth(1).unwrap_or(&sha).to_owned()
            }
        };
        let paths = self.diff(&base, (!working_tree).then_some(sha.as_str()))?;
        Ok(ChangeSet {
            base,
            head: sha,
            working_tree,
            paths,
        })
    }

    pub fn history(&self, head: &str, limit: usize) -> Result<Vec<ChangeSet>> {
        let head = self.resolve(head)?;
        let log = self.git(&[
            "rev-list",
            "--first-parent",
            "--parents",
            &format!("--max-count={limit}"),
            &head,
        ])?;
        log.lines()
            .filter_map(|line| {
                let mut ids = line.split_whitespace();
                let head = ids.next()?;
                let base = ids.next()?;
                Some(self.diff(base, Some(head)).map(|paths| ChangeSet {
                    base: base.to_owned(),
                    head: head.to_owned(),
                    working_tree: false,
                    paths,
                }))
            })
            .collect()
    }

    // Cargo discovers implicit targets by name. Recreate their paths and the real
    // manifests only. No checkout, hooks, symlinks, or historical build scripts.
    pub fn layout(&self, rev: &str) -> Result<Layout> {
        let raw = self.git(&["ls-tree", "-rz", "--full-tree", rev])?;
        let mut layout = Layout::default();
        for row in raw.split_terminator('\0') {
            let (entry, path) = row.split_once('\t').context("invalid Git tree entry")?;
            let file = Path::new(path);
            let manifest = file.file_name().is_some_and(|name| name == "Cargo.toml");
            if !manifest && !path.ends_with(".rs") {
                continue;
            }
            ensure!(
                file.components().all(|c| matches!(c, Component::Normal(_))),
                "unsafe tree path"
            );
            ensure!(entry.starts_with("100"), "non-regular Cargo input {path}");
            if manifest {
                let id = entry
                    .split_whitespace()
                    .last()
                    .context("missing Git object ID")?;
                layout.manifests.push((path.to_owned(), id.to_owned()));
            } else {
                layout.sources.push(path.to_owned());
            }
        }
        Ok(layout)
    }
}

#[derive(Default, Eq, PartialEq)]
pub struct Layout {
    manifests: Vec<(String, String)>,
    sources: Vec<String>,
}

impl Layout {
    pub fn materialize(
        &self,
        repo: &Repo,
        dest: &Path,
        manifests: &mut BTreeMap<String, String>,
    ) -> Result<()> {
        for (path, oid) in &self.manifests {
            let contents = match manifests.entry(oid.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(repo.git(&["cat-file", "blob", oid])?)
                }
            };
            write_file(dest, path, contents)?;
        }
        for path in &self.sources {
            write_file(dest, path, "")?;
        }
        Ok(())
    }
}

fn write_file(dir: &Path, path: &str, contents: &str) -> Result<()> {
    let file = dir.join(path);
    fs::create_dir_all(file.parent().context("invalid path in Git tree")?)?;
    fs::write(&file, contents).with_context(|| format!("materializing {path}"))?;
    Ok(())
}
