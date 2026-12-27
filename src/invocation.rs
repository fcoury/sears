//! Parse only options whose selection semantics we understand. The original
//! argument vector is always retained for full runs and fallback.
use anyhow::{Result, bail, ensure};
use glob::Pattern;

use crate::workspace::{Kind, Package, Target};

#[derive(Default)]
pub struct Scope {
    workspace: bool,
    packages: Vec<Pattern>,
    exclusions: Vec<Pattern>,
    all_targets: bool,
    tests: bool,
    kinds: Vec<Kind>,
    names: Vec<(Kind, Pattern)>,
    pub all_features: bool,
    pub features: bool,
    pub common: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    Run,
    Build,
}

pub fn invocation(mut args: Vec<String>) -> Result<Vec<String>> {
    if args.first().is_some_and(|a| a == "cargo") {
        args.remove(0);
    }
    if args.is_empty() {
        args.push("test".into());
    }
    ensure!(args[0] == "test", "expected a Cargo test command after --");
    Ok(args)
}

impl Scope {
    pub fn parse(args: &[String]) -> Result<Self> {
        let mut s = Scope::default();
        let mut it = args.iter().skip(1);
        while let Some(raw) = it.next() {
            let (flag, inline) = raw
                .split_once('=')
                .map_or((raw.as_str(), None), |(k, v)| (k, Some(v)));
            let mut value = || -> Result<&str> {
                let v = inline
                    .or_else(|| it.next().map(String::as_str))
                    .ok_or_else(|| anyhow::anyhow!("missing value for {flag}"))?;
                ensure!(
                    !v.is_empty() && !v.starts_with('-'),
                    "unsupported {flag} value"
                );
                Ok(v)
            };
            match flag {
                "--workspace" | "--all" if inline.is_none() => s.workspace = true,
                "-p" | "--package" => s.packages.push(Pattern::new(value()?)?),
                "--exclude" => s.exclusions.push(Pattern::new(value()?)?),
                "--all-targets" if inline.is_none() => s.all_targets = true,
                "--tests" if inline.is_none() => s.tests = true,
                "--lib" if inline.is_none() => s.kinds.push(Kind::Lib),
                "--bins" if inline.is_none() => s.kinds.push(Kind::Bin),
                "--examples" if inline.is_none() => s.kinds.push(Kind::Example),
                // --benches includes bench-enabled library and binary targets.
                // Cargo metadata does not expose this flag. Use the full command.
                "--test" | "--bin" | "--example" | "--bench" => {
                    let kind = match flag {
                        "--test" => Kind::Test,
                        "--bin" => Kind::Bin,
                        "--bench" => Kind::Bench,
                        _ => Kind::Example,
                    };
                    s.names.push((kind, Pattern::new(value()?)?));
                }
                "-F" | "--features" | "--target" | "--jobs" | "-j" | "--profile" | "--color" => {
                    s.features |= matches!(flag, "-F" | "--features");
                    s.common.push(flag.to_owned());
                    s.common.push(value()?.to_owned());
                }
                "--locked"
                | "--offline"
                | "--frozen"
                | "--all-features"
                | "--no-default-features"
                | "-v"
                | "-vv"
                | "--verbose"
                | "-q"
                | "--quiet"
                | "--release"
                | "-r"
                | "--no-fail-fast"
                    if inline.is_none() =>
                {
                    s.all_features |= flag == "--all-features";
                    s.common.push(raw.clone());
                }
                _ => bail!("unmodeled Cargo argument {raw:?}"),
            }
        }
        ensure!(
            s.exclusions.is_empty() || s.workspace,
            "--exclude requires --workspace"
        );
        ensure!(
            !s.workspace || s.packages.is_empty(),
            "mixed workspace and package selectors"
        );
        Ok(s)
    }

    pub fn validate(&self, packages: &[&Package]) -> Result<()> {
        for pat in self.packages.iter().chain(&self.exclusions) {
            ensure!(
                packages.iter().any(|p| pat.matches(&p.name)),
                "unknown package pattern {pat}"
            );
        }
        self.validate_target_names(packages)
    }

    pub fn validate_target_names(&self, packages: &[&Package]) -> Result<()> {
        for (kind, pat) in &self.names {
            ensure!(
                packages
                    .iter()
                    .filter(|p| self.includes(p))
                    .flat_map(|p| &p.targets)
                    .any(|t| *kind == t.kind && pat.matches(&t.name)),
                "no matching target for {pat} in the selected packages"
            );
        }
        Ok(())
    }

    pub fn includes(&self, pkg: &Package) -> bool {
        if self.workspace {
            !self.exclusions.iter().any(|p| p.matches(&pkg.name))
        } else if self.packages.is_empty() {
            pkg.default_member
        } else {
            self.packages.iter().any(|p| p.matches(&pkg.name))
        }
    }

    pub fn default_targets(&self) -> bool {
        !self.all_targets && !self.tests && self.names.is_empty() && self.kinds.is_empty()
    }

    pub fn role(&self, t: &Target) -> Option<Role> {
        if self.default_targets() {
            if t.test || (t.doctest && t.kind == Kind::Lib) {
                return Some(Role::Run);
            }
            return (t.kind == Kind::Example).then_some(Role::Build);
        }
        (self.all_targets
            || (self.tests && t.test)
            || self.kinds.contains(&t.kind)
            || self
                .names
                .iter()
                .any(|(kind, name)| *kind == t.kind && name.matches(&t.name)))
        .then_some(Role::Run)
    }

    pub fn package_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.workspace {
            args.push("--workspace".into());
        }
        for pat in &self.packages {
            args.extend(["-p".into(), pat.to_string()]);
        }
        for pat in &self.exclusions {
            args.extend(["--exclude".into(), pat.to_string()]);
        }
        args
    }

    pub fn targets(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.all_targets {
            args.push("--all-targets".into());
        }
        if self.tests {
            args.push("--tests".into());
        }
        for kind in &self.kinds {
            args.push(
                match kind {
                    Kind::Lib => "--lib",
                    Kind::Bin => "--bins",
                    Kind::Example => "--examples",
                    Kind::Bench => "--benches",
                    Kind::Test => "--tests",
                }
                .into(),
            );
        }
        for (kind, pattern) in &self.names {
            args.extend([format!("--{kind}"), pattern.to_string()]);
        }
        args
    }
}
