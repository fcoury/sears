# Sears · sea.rs

Sears helps Rust developers decide what to test after a Git change. It can explain which Cargo targets are affected, run a focused set locally, and check its predictions against a full test run.

For quick feedback, start with `sears focus --quick`. For a required CI check, use `sears audit` or your existing full Cargo command. **A focused pass leaves tests unverified.**

## Try it

Build from this directory with Rust 1.92 or newer and Git. Both entry points use the same code.

```fish
cargo build --release --locked
./target/release/sears plan -C /path/to/workspace --base main -- test --workspace
```

To put `sears` and `cargo-sears` on your Cargo bin path, run `cargo install --path . --locked`. From the root of a Rust workspace, try these commands.

```fish
cargo sears plan
sears plan --base origin/main --json -- test --workspace --all-features
sears focus --quick
sears focus -- test --workspace
sears audit -- test --workspace --locked
sears replay --head HEAD --limit 50 -- test --workspace
```

The arguments after the first `--` are a Cargo test invocation. Both `test …` and `cargo test …` are accepted. Omitting them means `cargo test`, including Cargo's default package selection. `-C` selects a workspace directory. Paths to policy and report files are relative to the directory you launched Sears from.

| Command | What it does |
| --- | --- |
| `plan` | Shows the proposed targets, triggering files, dependency paths and exact Cargo commands. Add `-v` for individual targets. No builds or test runs. |
| `focus` | Runs packages containing affected targets. Cargo may also run other targets in those packages. |
| `focus --quick` | Prioritizes directly edited tests and optional coverage matches. If there are none, tries module filters or changed integration suites. Keeps custom harnesses intact. |
| `audit` | Executes the full requested Cargo scope. Records compiler artifacts, timing and any failing targets the planner would have omitted. |
| `replay` | Estimates selections across first-parent history without changing the checkout. It reports target counts without timing the suites. |

## How it chooses tests

1. **Find the change.** With local edits, Sears compares the working tree to `HEAD`, including staged, unstaged and untracked files. On a clean checkout, it compares `HEAD` to its first parent. `--base` chooses an exact base. `--head` chooses an exact commit and excludes local edits. Execution with `--head` requires a clean checkout of that commit.
2. **Find the packages.** Sears reads local [Cargo metadata](https://doc.rust-lang.org/cargo/commands/cargo-metadata.html) offline. It follows reverse dependencies, including renamed, optional, development, platform and build edges. An inactive edge can add work. Changes to helpers under `tests/` affect the owning package.
3. **Find the tests.** For quick runs, Sears intersects changed lines with Rust syntax trees. It recognizes nested tests and attributes such as `#[tokio::test]`. It preserves workspace selection for unique integration targets and compatible library filters to avoid rebuilding dependencies with different features.
4. **Widen when uncertain.** Changes to manifests, lockfiles, build scripts, procedural macros, toolchain configuration, policy and unknown paths trigger the full command. So do empty diffs, stale requested baselines, unsupported selectors and missing metadata. Incomplete exact matches widen to a full run. A real test failure stops the run and preserves Cargo's exit code.

Sears understands common package and target flags, `--all-features`, `--no-default-features`, `--locked`, `--offline` and common build options. Explicit `--features` lists, arbitrary test filters, additional test harness arguments and unsupported selectors preserve the original invocation. `--quick` never sends a generated filter to a known custom harness.

The planner cannot prove independence. Feature unification can change with `-p`. Files included across packages, generated code, environment variables, child processes, services, shared state and paths resolved at runtime can all introduce dependencies. A module path is a hint. Macro expansion and conditional compilation can change test names. Focused runs are for local feedback.

## Give Sears more information

### Compiler inputs from a full run

On a clean base commit, save a successful audit. Keep the report outside tracked source, for example in an ignored `target/` directory. Use the same Cargo arguments after editing.

```fish
mkdir -p target
sears audit --json -- test --workspace --locked > target/base.json
# After editing files, while HEAD is still the base
sears plan --baseline target/base.json -- test --workspace --locked
```

For a branch, pass `--base` with the SHA recorded in the report. Sears reads [rustc dep-info](https://doc.rust-lang.org/cargo/reference/build-cache.html#dep-info-files) captured by the audit. This can reveal a cross-package `include_str!` that Cargo's package graph misses. Evidence only adds work. Sears never runs a binary named by a report or counts a previous pass as a current pass.

### Optional per-test coverage

Sears can consume [cargo-affected](https://github.com/max-sixty/cargo-affected) v1 JSON, tested with cargo-affected 0.4.1. This optional path needs cargo-nextest and matching LLVM tools. Collect on a clean base in a trusted workspace. Regenerate the report after every edit.

```fish
cargo affected collect
# After changing source, use the same features for collection and selection
cargo affected status --report-detail full --report-json target/coverage.json
sears focus --quick --coverage target/coverage.json
```

The report must have a cache hit, a single matching base SHA, matching changed paths and known target IDs. The report does not prove file contents are current. Sears combines its test names with edited tests only for quick feedback. It never uses a coverage gap to skip a required check.

### Runtime dependencies and build outputs

Pass `--config path/to/sears.toml` explicitly. [Red's example](examples/red.toml) declares two executables needed by downstream checks, a custom harness and subprocess dependencies. Target IDs use `package:kind:name`. Globs are workspace-relative.

```toml
required_bins = ["editor:bin:editor"]
always_run = ["editor:test:protocol"]

[[runtime]]
target = "editor:test:session"
binaries = ["editor:bin:editor"]
inputs = ["fixtures/sessions/**"]
```

For a runtime rule spanning several revisions, set `if_present = true` to allow the named target to be absent. Unknown target IDs otherwise cause full fallback. The policy can add work within the requested scope. It cannot make an arbitrary Cargo command produce a missing binary. Look at `unobserved_bins` in an audit. Keep the original build and downstream checks. Use a trusted policy when examining pull requests.

## CI and output

On a pull request, fetch the base history and check out the exact merge commit under test. Keep the job's existing OS, dependencies, features and runner. With a trusted Sears binary already on the path, the test step can run the following shell command.

```sh
sears audit --base "$BASE_SHA" --head "$GITHUB_SHA" --json -- test --locked --workspace > "$RUNNER_TEMP/sears.json"
```

`BASE_SHA` must be the PR's base SHA. Store the report even on failure. Only trust artifacts from protected runs. To disable Sears, restore the original `cargo test` line. No daemon, remote service or privileged recorder is required.

- **JSON** goes to stdout. Cargo logs go to stderr. Schema version 1 includes the exact Git changes, full Cargo arguments, target decisions and proposed commands. Focus reports identify filtered or unverified targets. Audit reports include workspace artifacts, compiler inputs when available, enabled features, build time and failure attribution.
- **Exit status** follows Cargo. Sears reports its own invocation errors with status 2. Check `partial` before interpreting a focused result. `comparison` evaluates the target plan. `quick_missed_targets` lists failing targets outside the proposed quick commands. For one failing target, `quick_missed_tests` also reports identifiable failures excluded by its filters. A passing audit cannot establish that every future omission will be safe.
- **Limits** include best-effort parsing of human libtest summaries. A custom harness can succeed without emitting a test count. Cargo's process status decides success. A cancelled or fail-fast run says nothing about the remaining tests.

See the [Red pilot](docs/red-pilot.md) for measurements and tradeoffs.

## Development

```fish
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets
```

The integration tests create throwaway Git workspaces and invoke Cargo offline. They cover dependency propagation, renamed files, custom harnesses, stale evidence, exact filters and real failures.
