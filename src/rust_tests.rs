//! Prioritize directly edited Rust tests. A syntax tree gives better names
//! than guessing from a filename, but macro expansion and `#[path]` can still
//! change them. These filters are strictly for the optional quick run.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::RangeInclusive;

use anyhow::Result;
use syn::{Item, spanned::Spanned};

use crate::git::{ChangeSet, Repo};
use crate::workspace::{Kind, Workspace};

pub type Names = BTreeMap<String, BTreeSet<String>>;

pub fn edited(repo: &Repo, changes: &ChangeSet, ws: &Workspace) -> Names {
    let mut result = Names::new();
    for file in &changes.paths {
        let Some(path) = file.strip_prefix(&repo.prefix) else {
            continue;
        };
        if !path.ends_with(".rs") {
            continue;
        }
        let Some((package, local)) = ws.owner(path) else {
            continue;
        };
        let direct = package.targets.iter().find(|t| t.src == path);
        let (target, prefix) = if let Some(target) = direct {
            (target, String::new())
        } else if let Some(module) = module_hint(&local) {
            let Some(lib) = package.targets.iter().find(|t| t.kind == Kind::Lib) else {
                continue;
            };
            (lib, module)
        } else {
            continue;
        };
        if target.custom {
            continue;
        }
        let Ok(names) = tests_in_diff(repo, changes, path, file, &prefix) else {
            continue;
        };
        if !names.is_empty() {
            result
                .entry(target.id(&package.name))
                .or_default()
                .extend(names);
        }
    }
    result
}

pub fn module_hint(path: &str) -> Option<String> {
    let stem = path.strip_prefix("src/")?.strip_suffix(".rs")?;
    let module = stem.strip_suffix("/mod").unwrap_or(stem);
    if matches!(module, "main" | "lib" | "mod")
        || module.starts_with("bin/")
        || !module
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '/')
    {
        return None;
    }
    Some(format!("{}::", module.replace('/', "::")))
}

fn tests_in_diff(
    repo: &Repo,
    changes: &ChangeSet,
    path: &str,
    file: &str,
    prefix: &str,
) -> Result<BTreeSet<String>> {
    let mut args = vec![
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-color",
        "-U0",
        &changes.base,
    ];
    if !changes.working_tree {
        args.push(&changes.head);
    }
    args.extend(["--", path]);
    let diff = repo.git(&args)?;
    let source = if changes.working_tree {
        let f = repo.root.join(path);
        if !f.symlink_metadata()?.is_file() {
            return Ok(BTreeSet::new());
        }
        fs::read_to_string(f)?
    } else {
        repo.git(&["cat-file", "blob", &format!("{}:{file}", changes.head)])?
    };
    // Untracked files have no diff headers. Their tests are all new.
    let ranges = if diff.is_empty() && changes.working_tree {
        std::iter::once(1..=usize::MAX).collect::<Vec<_>>()
    } else {
        diff.lines().filter_map(added_lines).collect()
    };
    let mut names = BTreeSet::new();
    if source.contains("test") && !ranges.is_empty() {
        collect(
            &syn::parse_file(&source)?.items,
            &ranges,
            prefix,
            &mut names,
        );
    }
    Ok(names)
}

fn added_lines(header: &str) -> Option<RangeInclusive<usize>> {
    let range = header
        .strip_prefix("@@ -")?
        .split_once(" +")?
        .1
        .split_whitespace()
        .next()?;
    let (first, count) = range.split_once(',').unwrap_or((range, "1"));
    let first = first.parse::<usize>().ok()?;
    let count = count.parse::<usize>().ok()?;
    // For a pure deletion, consider the adjacent surviving lines.
    Some(first..=first.checked_add(if count == 0 { 1 } else { count - 1 })?)
}

fn collect(
    items: &[Item],
    ranges: &[RangeInclusive<usize>],
    prefix: &str,
    names: &mut BTreeSet<String>,
) {
    for item in items {
        match item {
            Item::Mod(syn::ItemMod {
                ident,
                content: Some((_, children)),
                ..
            }) => {
                collect(children, ranges, &format!("{prefix}{ident}::"), names);
            }
            Item::Fn(f)
                if f.attrs
                    .iter()
                    .any(|a| a.path().segments.last().is_some_and(|s| s.ident == "test")) =>
            {
                let first = f
                    .attrs
                    .first()
                    .map_or(f.sig.ident.span(), |a| a.span())
                    .start()
                    .line;
                let last = f.block.brace_token.span.close().end().line;
                if ranges
                    .iter()
                    .any(|r| *r.start() <= last && first <= *r.end())
                {
                    names.insert(format!("{prefix}{}", f.sig.ident));
                }
            }
            _ => {}
        }
    }
}
