# Red pilot

**Use quick mode to check an edit locally. Keep the full suite for CI.** Most Red changes touch one large editor crate. A whole-package selection still runs nearly all its tests.

## Workload

I used a separate local clone of [codersauce/red](https://github.com/codersauce/red). The history sample ends at [7d8321b7](https://github.com/codersauce/red/commit/7d8321b763e06a82b591b3d0c7156a776cdcd203). The configured registry did not provide `detty` for that revision, so I ran the timing experiment on [PR #569](https://github.com/codersauce/red/pull/569), commit `663159a30a989f032296070b73777dd1892f2a2c`. That revision changes how pasting handles indentation and adds one regression test.

The test scope follows [Red's main workspace test step](https://github.com/codersauce/red/blob/663159a30a989f032296070b73777dd1892f2a2c/.github/workflows/ci.yml#L148). I used macOS on Apple Silicon, Rust 1.99.1, six Cargo jobs, offline dependencies, and no debug info. These are local timings. They exclude runner startup, cache transfer, other jobs and time to merge.

## History replay

From a Red clone with the sample commits, run the installed binary.

```fish
sears replay --head 7d8321b7 --limit 180 --json -- \
  test --locked --workspace --exclude 'husk*' --all-targets --all-features
```

| Result | Count |
| --- | ---: |
| First-parent revisions from November 4 to December 26, 2026 | 180 |
| Revisions with at least one Rust source change | 143 |
| Rust revisions where fewer targets were selected | 48 |
| Rust revisions that kept the entire command | 95 |
| Rust revisions with directly edited test candidates | 47 |

Of the 95 fallbacks, 83 encountered an unclassified input and 12 encountered a build or policy change first. The unrestricted baseline across the Rust revisions had 5,859 test targets summed over revisions. The planner retained 5,437. That is a 7.2% drop by count. Targets differ greatly in cost. The replay did not execute those historical tests.

## Known failures

I used the exact candidate merge SHA recorded by each GitHub job and compared it to its first parent. Use `sears plan --head MERGE_SHA` with the scope above to repeat an individual check when that object is available.

| Failed test job | Merge revision | Why Sears kept all tests |
| --- | --- | --- |
| [#617 on Windows](https://github.com/codersauce/red/actions/runs/51842111804/job/160275149069) | `f748a0d260339821c2e8a50df58530928f1cc9b6` | Unknown documentation input |
| [#592 on Windows](https://github.com/codersauce/red/actions/runs/51742368647/job/159956351922) | `52ab48c066503439f5133d59938a956fd9cc0409` | Unknown documentation input |
| [#577 on Linux](https://github.com/codersauce/red/actions/runs/51618547228/job/159548456409) | `a309974f9c4408e8f691968fb5983eecc48b36d2` | Unknown documentation input |
| [#568 on Windows](https://github.com/codersauce/red/actions/runs/51454169834/job/159003034082) | `df32482b4fb3e6cd73c89c4ae624897794b84657` | Changed lockfile |
| [#568 on Windows, earlier attempt](https://github.com/codersauce/red/actions/runs/51449142059/job/158986059627) | `876efe9a685e22996efd500c2a455ae29eb81cb4` | Changed lockfile |

These cases exercise fallback. None demonstrates the accuracy of a narrowed run. A seeded case in [the integration suite](../tests/cli.rs) shows why that distinction matters. An undeclared cross-package `include_str!` defeats the package graph. Full audit detects the missed failure. Loading a clean base audit with `--baseline` adds the missing compiler edge and catches the failure in both focused modes.

## Live run

Use the Red commit above and run from its workspace root. Set the debug profile for these commands only. The sample does not use a policy or coverage report.

```fish
set -l scope test --locked --offline --workspace --exclude 'husk*' --all-targets --all-features -j 6
env CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_DEBUG=0 sears audit --json -- $scope
env CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_DEBUG=0 sears focus --json -- $scope
env CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_DEBUG=0 sears focus --quick --json -- $scope
```

### Warm target directory

I prebuilt the workspace and ran each mode three times, rotating the order. The table reports end-to-end elapsed seconds, including Sears and Cargo startup. All nine commands passed. This is one change on a shared development machine.

| Mode | First | Second | Third | Median | Passed libtest cases per run |
| --- | ---: | ---: | ---: | ---: | ---: |
| Full audit | 43.007 | 46.701 | 57.696 | 46.701 | 4,838 |
| Package focus | 47.251 | 45.274 | 48.186 | 47.251 | 4,802 |
| Quick focus | 4.657 | 5.085 | 4.660 | 4.660 | 1 |

Package selection left out 36 passing cases and showed no speedup. Quick mode gave feedback about ten times sooner on this example, with far less coverage. The quick run executed `rust_paste_leaves_the_cursor_on_the_line_it_reindents` and the unfiltered `rpc_connection` custom harness. That harness does not emit a libtest count.

Dropping the workspace flags in an early prototype made Cargo recompile dependencies and took 81 seconds just to prepare the editing test. Preserving the original package selection with `--test editing` used the exact executable from the full run and took 0.58 seconds to prepare it.

### Clean builds without the compiler cache

For one additional pair, I set `RUSTC_WRAPPER=''` separately for each command and used a different, empty `CARGO_TARGET_DIR` each time. Cargo had the locked dependency sources available offline. Both commands passed.

| Mode | Wall time | Scope |
| --- | ---: | --- |
| Full audit | 221.037 s | 4,838 passing cases and 5 ignored |
| Quick focus | 111.718 s | 1 passing case plus the RPC harness |

The full audit spent 147.4 seconds building. Quick focus spent about 101 seconds preparing the editing test and another 3.23 seconds preparing the RPC harness. With no warm binaries, even a single selected test can require most of the editor to compile. A single pair cannot establish a typical CI speedup.

### Fresh target directories with the system compiler cache

I repeated each mode with a separate empty `CARGO_TARGET_DIR`. The machine's existing `kache` compiler wrapper remained active. The quick run passed in 56.806 seconds and package focus passed in 89.207 seconds. The first full audit failed after 95.277 seconds. It kept Cargo's exit status 101 and identified `red:lib:red` as a selected failing target.

Red's [Git dashboard test](https://github.com/codersauce/red/blob/663159a30a989f032296070b73777dd1892f2a2c/src/plugin/runtime.rs#L17994) could not read a temporary file. It passed in isolation and then in a fresh full run, with no code changes. The repeat took 94.181 seconds. Compilation went from 69.522 to 15.208 seconds between those full runs, so these observations are not a controlled build comparison.

The quick plan would have left out the failing library. The audit now reports that distinction in `quick_missed_targets`. A separate regression test exercises the case where a filter misses a failure within a selected target.

## Comparison tools

- [cargo-litmus](https://github.com/Ellipsis-Labs/cargo-litmus) 0.3.1 with cargo-ferris-wheel 1.1.5 widened to seven workspaces on this Red checkout. Its index required the auxiliary Rune lab's missing local checkout. On a simple arithmetic fixture, it selected the package.
- [cargo-affected](https://github.com/max-sixty/cargo-affected) 0.4.1 collected LLVM coverage for four tests in two seconds on the arithmetic fixture. Changing addition selected the matching unit and integration tests and left out both multiplication tests. Sears read that report and ran the two selected tests. I did not collect coverage for all of Red.

The pilot does not establish the planned 15% reduction in CI time with equivalent verification. Sears does not reuse previous passing results to satisfy a required check.
