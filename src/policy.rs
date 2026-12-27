//! Explicit declarations can only add work to the plan.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use glob::Pattern;
use serde::Deserialize;

use crate::workspace::{Kind, Workspace};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub always_run: BTreeSet<String>,
    pub required_bins: BTreeSet<String>,
    pub runtime: Vec<Runtime>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    pub target: String,
    #[serde(default)]
    pub if_present: bool,
    #[serde(default)]
    pub binaries: Vec<String>,
    #[serde(default)]
    pub inputs: Vec<String>,
}

impl Policy {
    pub fn read(path: Option<&Path>) -> Result<Self> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let source =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&source).with_context(|| format!("invalid policy {}", path.display()))
    }

    pub fn validate(&self, ws: &Workspace) -> Result<()> {
        let ids: BTreeMap<_, _> = ws
            .packages
            .values()
            .flat_map(|p| p.targets.iter().map(move |t| (t.id(&p.name), t.kind)))
            .collect();
        for id in self.always_run.iter().chain(
            self.runtime
                .iter()
                .filter(|r| !r.if_present)
                .map(|r| &r.target),
        ) {
            ensure!(ids.contains_key(id), "unknown target {id} in policy");
        }
        for id in self
            .required_bins
            .iter()
            .chain(self.runtime.iter().flat_map(|r| &r.binaries))
        {
            ensure!(
                ids.get(id) == Some(&Kind::Bin),
                "unknown binary {id} in policy"
            );
        }
        for input in self.runtime.iter().flat_map(|r| &r.inputs) {
            Pattern::new(input).context("invalid input glob")?;
        }
        Ok(())
    }
}
