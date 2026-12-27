//! Sears — advisory test selection for Rust workspaces.
mod baseline;
mod coverage;
mod execute;
mod git;
mod invocation;
mod plan;
mod policy;
mod report;
mod rust_tests;
mod workspace;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Result, ensure};
use clap::{Args, Parser, Subcommand};

use baseline::Baseline;
use git::{ChangeSet, Repo};
use plan::Plan;
use policy::Policy;
use report::{Execution, Replay};
use workspace::{Inventory, Workspace};

#[derive(Parser)]
#[command(
    name = "sears",
    version,
    about = "Sears (sea.rs) — plan and audit change-aware Rust tests",
    after_help = "Examples\n  sears plan --base main -- test --workspace --all-features\n  cargo sears focus --quick\n  sears audit --json -- test --locked\n  sears replay --limit 50 -- test --workspace"
)]
struct Cli {
    #[command(subcommand)]
    command: Action,
    /// Directory containing the workspace Cargo.toml.
    #[arg(short = 'C', long, global = true, default_value = ".")]
    repo: PathBuf,
    /// Additive policy file, relative to the invoking directory.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Write one versioned JSON document to stdout.
    #[arg(long, global = true)]
    json: bool,
    /// Show each target's decision.
    #[arg(short, long, global = true)]
    verbose: bool,
}

#[derive(Subcommand)]
enum Action {
    /// Explain impact without compiling or running tests.
    Plan(Diff),
    /// Run the full Cargo suite and report any failures the plan would omit.
    Audit(Diff),
    /// Run a local, explicitly partial selection. Never a CI pass.
    Focus {
        /// Prioritize matching library modules and changed integration tests.
        #[arg(long)]
        quick: bool,
        #[command(flatten)]
        diff: Diff,
    },
    /// Estimate impact over first-parent history without checking out commits.
    Replay {
        /// Start at this commit.
        #[arg(long, default_value = "HEAD")]
        head: String,
        /// Maximum number of commits, including documentation changes.
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[command(flatten)]
        invocation: Invocation,
    },
}

#[derive(Args)]
struct Diff {
    #[command(flatten)]
    inputs: Inputs,
    /// Exact base commit. Defaults to HEAD for local edits, otherwise HEAD^.
    #[arg(long)]
    base: Option<String>,
    /// Exact candidate commit. Omit to include tracked and untracked edits.
    #[arg(long)]
    head: Option<String>,
    #[command(flatten)]
    invocation: Invocation,
}

#[derive(Args, Default)]
struct Inputs {
    /// Add compile dependencies from a successful full audit at the base SHA.
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// Prioritize tests from a full cargo-affected JSON report.
    #[arg(long)]
    coverage: Option<PathBuf>,
}

#[derive(Args)]
struct Invocation {
    /// Cargo invocation beginning with test. Defaults to cargo test.
    #[arg(last = true, value_name = "CARGO_ARGS")]
    args: Vec<String>,
}

fn make_plan(
    repo: &Repo,
    cache: &mut Inventory,
    changes: ChangeSet,
    live: bool,
    cargo: &[String],
    policy: &Policy,
    inputs: &Inputs,
) -> Plan {
    let mut plan = Plan::new(changes, cargo, policy);
    let evidence = match inputs
        .baseline
        .as_deref()
        .map(|p| Baseline::load(p, &plan.changes.base, cargo))
        .transpose()
    {
        Ok(e) => e.unwrap_or_default(),
        Err(e) => {
            plan.widen(format!("{e:#}"));
            return plan;
        }
    };
    let result = if live {
        Workspace::load(&repo.root)
            .and_then(|ws| plan.analyze(&ws, policy, repo, &evidence, inputs.coverage.as_deref()))
    } else {
        cache
            .revision(repo, &plan.changes.head)
            .and_then(|ws| plan.analyze(ws, policy, repo, &evidence, inputs.coverage.as_deref()))
    };
    if let Err(err) = result {
        plan.widen(format!("{err:#}"));
    }
    plan
}

fn start(cli: Cli) -> Result<i32> {
    let repo = Repo::open(&cli.repo)?;
    let policy = Policy::read(cli.config.as_deref())?;
    let mut inventory = Inventory::default();
    let audit = matches!(cli.command, Action::Audit(_));
    let (diff, execute, quick) = match cli.command {
        Action::Plan(diff) => (diff, false, false),
        Action::Audit(diff) => (diff, true, false),
        Action::Focus { diff, quick } => (diff, true, quick),
        Action::Replay {
            head,
            limit,
            invocation,
        } => {
            ensure!(limit > 0, "--limit must be positive");
            let cargo = invocation::invocation(invocation.args)?;
            let mut replay = Replay::new();
            for changes in repo.history(&head, limit)? {
                let plan = make_plan(
                    &repo,
                    &mut inventory,
                    changes,
                    false,
                    &cargo,
                    &policy,
                    &Inputs::default(),
                );
                replay.push(plan);
            }
            replay.print(cli.json, cli.verbose)?;
            return Ok(0);
        }
    };
    let cargo = invocation::invocation(diff.invocation.args)?;
    let changes = repo.changes(diff.base.as_deref(), diff.head.as_deref(), execute)?;
    let plan = make_plan(
        &repo,
        &mut inventory,
        changes,
        execute || diff.head.is_none(),
        &cargo,
        &policy,
        &diff.inputs,
    );
    if !execute {
        report::plan(&plan, cli.json, cli.verbose)?;
        return Ok(0);
    }
    if cli.verbose && !cli.json {
        report::summary(&plan, true);
    }
    let fast = quick && !plan.quick.is_empty();
    let mut execution = Execution::new(&plan, audit, fast);
    if audit {
        execution
            .runs
            .push(execute::run(&repo.root, &plan, &cargo, true)?);
    } else {
        let commands: Vec<_> = if fast {
            plan.quick.iter().map(|step| &step.cargo).collect()
        } else {
            plan.focus.iter().collect()
        };
        if let Some(reason) = &plan.fallback {
            eprintln!("Full fallback — {reason}");
        } else if commands.as_slice() == [&cargo] {
            eprintln!("The selection covers the original Cargo command.");
        } else {
            eprintln!("Local focus only. This does not verify the full suite.");
        }
        for args in commands {
            let run = execute::run(&repo.root, &plan, args, false)?;
            let failed = run.exit_code != 0;
            let incomplete = fast
                && args.iter().position(|a| a == "--").is_some_and(|i| {
                    let filters = &args[i + 1..];
                    let expected = if filters.first().is_some_and(|a| a == "--exact") {
                        filters.len() - 1
                    } else {
                        1
                    };
                    run.passed < expected
                });
            execution.runs.push(run);
            if failed {
                break;
            }
            if incomplete {
                eprintln!(
                    "Some requested tests did not run. Widening to the original Cargo command."
                );
                let mut full = execute::run(&repo.root, &plan, &cargo, false)?;
                full.widened = true;
                execution.runs.push(full);
                break;
            }
        }
    }
    execution.finish(cli.json)
}

/// Entry point shared by the standalone binary and Cargo subcommand.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    match start(Cli::parse_from(args)) {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(err) => {
            eprintln!("sears: {err:#}");
            ExitCode::from(2)
        }
    }
}
