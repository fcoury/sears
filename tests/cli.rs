use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::{TempDir, tempdir};

const BIN: &str = env!("CARGO_BIN_EXE_sears");

struct Project(TempDir);

impl Project {
    fn new() -> Self {
        let p = Self(tempdir().unwrap());
        p.git(&["init", "-q", "-b", "main"]);
        p.write(".gitignore", "/target\n");
        p.write(
            "Cargo.toml",
            r#"[workspace]
members=["core_lib","app","user","spare"]
resolver="2"
"#,
        );
        for name in ["core_lib", "app", "user", "spare"] {
            let deps = match name {
                "app" => "[dependencies]\nrenamed = { package='core_lib',path='../core_lib' }",
                "user" => "[dev-dependencies]\napp={path='../app'}",
                _ => "",
            };
            p.write(
                &format!("{name}/Cargo.toml"),
                &format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n{deps}\n"),
            );
            p.write(
                &format!("{name}/src/lib.rs"),
                "#[test]\nfn simple() { assert_eq!(2+2,4); }\n",
            );
        }
        p.write("app/src/main.rs", "fn main() {}\n");
        p.write("app/tests/start.rs","#[test]\nfn launches_app() { assert!(std::path::Path::new(env!(\"CARGO_BIN_EXE_app\")).exists()); }\n");
        p.write(
            "core_lib/src/lib.rs",
            "mod add;\n#[test]\nfn untouched() {}\n",
        );
        p.write(
            "core_lib/src/add.rs",
            "#[test]\nfn math() { assert_eq!(1+2,3); }\n#[test]\nfn other() {}\n",
        );
        p.cmd("cargo")
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap()
            .check();
        p.commit("initial workspace");
        p
    }

    fn root(&self) -> &Path {
        self.0.path()
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn cmd(&self, cmd: &str) -> Command {
        let mut c = Command::new(cmd);
        c.current_dir(self.root())
            .env_remove("NO_COLOR")
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TARGET_DIR", self.root().join("target"))
            .env("CARGO_TERM_COLOR", "never")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        c
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self
            .cmd("git")
            .args([
                "-c",
                "user.name=Sears test",
                "-c",
                "user.email=sears@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        out.check();
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", message]);
    }

    fn edit(&self) {
        self.write(
            "core_lib/src/add.rs",
            "#[test]\nfn math() { assert_eq!(3+2,5); }\n#[test]\nfn other() {}\n",
        );
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(BIN).arg("--json").args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        out.check();
        out.json()
    }
}

trait Checked {
    fn check(&self);
    fn json(&self) -> Value;
}
impl Checked for Output {
    fn check(&self) {
        assert!(
            self.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&self.stderr),
            String::from_utf8_lossy(&self.stdout)
        );
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.stdout).unwrap_or_else(|err| {
            panic!(
                "{err}\n{}\n{}",
                String::from_utf8_lossy(&self.stdout),
                String::from_utf8_lossy(&self.stderr)
            )
        })
    }
}

fn target<'a>(plan: &'a Value, id: &str) -> &'a Value {
    plan["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap_or_else(|| panic!("target {id} missing in {plan}"))
}

#[test]
fn predicts_transitive_and_renamed_local_dependencies_without_building() {
    let p = Project::new();
    p.edit();
    let plan = p.ok(&["plan"]);
    assert_eq!(plan["schema_version"], 1);
    assert_eq!(plan["changes"]["working_tree"], true);
    assert_eq!(
        target(&plan, "user:lib:user")["via"],
        serde_json::json!(["core_lib", "app", "user"])
    );
    assert_eq!(target(&plan, "app:test:start")["run"], true);
    assert_eq!(target(&plan, "spare:lib:spare")["run"], false);
    assert_eq!(
        plan["edited_tests"]["core_lib:lib:core_lib"],
        serde_json::json!(["add::math"])
    );
    assert_eq!(plan, p.ok(&["plan"]));
    assert!(!p.root().join("target").exists());
}

#[test]
fn uses_cargo_scope_and_keeps_excluded_dependencies_in_the_graph() {
    let p = Project::new();
    p.edit();
    let plan = p.ok(&[
        "plan",
        "--",
        "cargo",
        "test",
        "--workspace",
        "--exclude",
        "core*",
        "--lib",
        "--locked",
        "--all-features",
    ]);
    assert_eq!(plan["targets"].as_array().unwrap().len(), 3);
    assert_eq!(target(&plan, "app:lib:app")["run"], true);
    assert_eq!(
        plan["focus"][0],
        serde_json::json!([
            "test",
            "--locked",
            "--all-features",
            "-p",
            "app",
            "-p",
            "user",
            "--lib"
        ])
    );
    let plan = p.ok(&["plan", "--", "test", "-p", "app", "--test", "start"]);
    assert_eq!(plan["targets"].as_array().unwrap().len(), 1);
    assert_eq!(target(&plan, "app:test:start")["run"], true);
}

#[test]
fn handles_moves_deletions_untracked_paths_and_historical_layouts() {
    let p = Project::new();
    p.git(&["mv", "app/tests/start.rs", "spare/src/new.rs"]);
    p.commit("move test");
    p.write("spare/src/new file.rs", "// new\n");
    let diff = p.ok(&["plan", "--base", "HEAD^"]);
    assert_eq!(
        diff["changes"]["paths"],
        serde_json::json!([
            "app/tests/start.rs",
            "spare/src/new file.rs",
            "spare/src/new.rs"
        ])
    );
    assert_eq!(target(&diff, "app:lib:app")["run"], true);
    assert_eq!(target(&diff, "spare:lib:spare")["run"], true);
    let old = p.ok(&["plan", "--head", "HEAD^", "--base", "HEAD"]);
    assert!(target(&old, "app:test:start").is_object());
    let bad = p.run(&["focus", "--head", "HEAD^", "--base", "HEAD"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("clean checkout"));
    let replay = p.ok(&["replay", "--limit", "2"]);
    assert_eq!(replay["commits"].as_array().unwrap().len(), 1);
    assert!(p.root().join("spare/src/new file.rs").exists());
}

#[test]
fn guarded_inputs_and_unsupported_arguments_widen_the_whole_invocation() {
    let p = Project::new();
    p.edit();
    let plan = p.ok(&["plan", "--", "test", "--workspace", "--", "--ignored"]);
    assert!(plan["fallback"].as_str().unwrap().contains("unmodeled"));
    assert_eq!(plan["focus"][0], plan["cargo"]);
    p.write("unscoped input.txt", "unknown");
    let plan = p.ok(&["plan"]);
    assert!(
        plan["fallback"]
            .as_str()
            .unwrap()
            .contains("unscoped input.txt")
    );
    assert!(
        plan["targets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["run"] == true)
    );
    p.write("Cargo.lock", "# invalidated\n");
    assert!(
        p.ok(&["plan"])["fallback"]
            .as_str()
            .unwrap()
            .contains("Cargo.lock")
    );
    assert!(!p.run(&["plan", "--", "publish"]).status.success());
}

#[test]
fn loads_runtime_inputs_and_keeps_custom_harnesses_unfiltered() {
    let p = Project::new();
    p.write("spare/Cargo.toml", "[package]\nname='spare'\nversion='0.1.0'\nedition='2021'\n[[test]]\nname='custom'\nharness=false\n");
    p.write(
        "spare/tests/custom.rs",
        "fn main() { assert_eq!(std::env::args().count(),1); }\n",
    );
    p.write(
        "policy.toml",
        r#"
required_bins=["app:bin:app"]
[[runtime]]
target="spare:lib:spare"
binaries=["app:bin:app"]
inputs=["data/**"]
"#,
    );
    p.commit("policy");
    p.write("data/fixture.txt", "changed");
    let plan = p.ok(&["plan", "--config", "policy.toml"]);
    assert_eq!(target(&plan, "spare:lib:spare")["reason"], "runtime input");
    assert_eq!(target(&plan, "app:bin:app")["build"], true);
    assert_eq!(target(&plan, "app:bin:app")["run"], false);
    p.commit("new data");
    p.edit();
    let report = p.ok(&["focus", "--quick", "--config", "policy.toml"]);
    assert_eq!(report["partial"], true);
    assert_eq!(
        target(&report["plan"], "spare:test:custom")["custom_harness"],
        true
    );
    assert_eq!(
        target(&report["plan"], "spare:lib:spare")["reason"],
        "runtime input"
    );
    let runs = report["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0]["passed"], 1);
    // Preserve workspace feature unification. All four libraries receive the
    // exact filter, and only the edited test runs.
    assert_eq!(runs[0]["filtered"], 5);
    assert_eq!(
        runs[0]["cargo"],
        serde_json::json!(["test", "--lib", "--", "--exact", "add::math"])
    );
    assert_eq!(
        runs[2]["cargo"],
        serde_json::json!(["test", "--test", "custom"])
    );
}

#[test]
fn full_audit_records_inputs_and_reports_a_real_missed_failure() {
    let p = Project::new();
    p.write(
        "spare/src/lib.rs",
        r#"#[test]
fn external_input() {
    assert!(include_str!("../../core_lib/src/add.rs").contains("1+2"));
}
"#,
    );
    p.commit("hidden compile input");
    let baseline = p.ok(&["audit"]);
    p.write("target/baseline.json", &baseline.to_string());
    p.edit();
    let widened = p.ok(&["plan", "--baseline", "target/baseline.json"]);
    assert!(widened["fallback"].is_null(), "{widened}");
    assert_eq!(
        target(&widened, "spare:lib:spare")["reason"],
        "compiler input"
    );
    assert_eq!(
        target(&widened, "spare:lib:spare")["input"],
        "core_lib/src/add.rs"
    );
    assert_eq!(
        p.run(&["focus", "--baseline", "target/baseline.json"])
            .status
            .code(),
        Some(101)
    );
    assert_eq!(
        p.run(&["focus", "--quick", "--baseline", "target/baseline.json"])
            .status
            .code(),
        Some(101)
    );
    let stale = p.ok(&[
        "plan",
        "--baseline",
        "target/baseline.json",
        "--base",
        "HEAD^",
    ]);
    assert!(stale["fallback"].as_str().unwrap().contains("clean base"));
    p.write("target/damaged.json", "{");
    let invalid = p.ok(&["plan", "--baseline", "target/damaged.json"]);
    assert_eq!(invalid["focus"][0], invalid["cargo"]);
    assert!(
        invalid["fallback"]
            .as_str()
            .unwrap()
            .contains("invalid baseline")
    );
    let fast = p.ok(&["focus"]);
    assert_eq!(fast["partial"], true);
    assert_eq!(fast["runs"][0]["passed"], 6);
    let out = p.run(&["audit"]);
    assert_eq!(out.status.code(), Some(101));
    let report = out.json();
    assert_eq!(report["comparison"], "missed_failure", "{report}");
    assert_eq!(
        report["missed_targets"],
        serde_json::json!(["spare:lib:spare"])
    );
    assert_eq!(report["runs"][0]["failed"], 1);
    assert!(report["runs"][0]["build_ms"].is_number());
    assert!(
        report["runs"][0]["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "spare:lib:spare"
                && a["inputs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v == "spare/src/lib.rs"))
    );
}

#[test]
fn no_matches_widens_and_cargo_failures_are_preserved() {
    let p = Project::new();
    p.write("spare/src/unreferenced.rs", "pub fn helper() {}\n");
    let report = p.ok(&["focus", "--quick"]);
    assert_eq!(report["partial"], false);
    assert_eq!(report["runs"][1]["widened"], true);
    p.write("spare/src/lib.rs", "this is not Rust");
    let output = p.run(&["audit"]);
    assert_eq!(output.status.code(), Some(101));
    assert_eq!(output.json()["comparison"], "unattributed_failure");
}

#[test]
fn cargo_plugin_matches_standalone() {
    let p = Project::new();
    p.edit();
    let out = p
        .cmd(env!("CARGO_BIN_EXE_cargo-sears"))
        .args(["sears", "plan", "--json"])
        .output()
        .unwrap();
    out.check();
    assert_eq!(out.json(), p.ok(&["plan"]));
}

#[test]
fn quick_run_preserves_workspace_features_and_exact_edited_test() {
    let p = Project::new();
    p.write(
        "app/tests/start.rs",
        r#"mod regression {
    #[test]
    fn uses_the_right_binary() { assert_eq!(1, 1); }
    #[test]
    fn ignored_by_focus() { panic!("not selected"); }
}
"#,
    );
    p.commit("tests");
    p.write(
        "app/tests/start.rs",
        r#"mod regression {
    #[test]
    fn uses_the_right_binary() { assert_eq!(2, 2); }
    #[test]
    fn ignored_by_focus() { panic!("not selected"); }
}
"#,
    );
    let report = p.ok(&[
        "focus",
        "--quick",
        "--",
        "test",
        "--workspace",
        "--exclude",
        "spa*",
        "--all-targets",
        "--all-features",
    ]);
    let command = &report["runs"][0]["cargo"];
    assert_eq!(
        command,
        &serde_json::json!([
            "test",
            "--all-features",
            "--workspace",
            "--exclude",
            "spa*",
            "--test",
            "start",
            "--",
            "--exact",
            "regression::uses_the_right_binary"
        ])
    );
    assert_eq!(report["runs"][0]["passed"], 1);
    assert_eq!(report["runs"][0]["filtered"], 1);
    assert!(
        report["unverified_targets"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("app:test:start"))
    );
    assert_eq!(report["quick"], true);
    assert_eq!(report["partial"], true);
}

#[test]
fn duplicate_integration_names_are_disambiguated_by_package() {
    let p = Project::new();
    p.write("spare/tests/start.rs", "#[test] fn independent() {}\n");
    p.commit("duplicate name");
    p.write("app/tests/start.rs", "#[test] fn changed() {}\n");
    let plan = p.ok(&["plan", "--", "test", "--workspace"]);
    assert_eq!(
        plan["quick"][0]["cargo"],
        serde_json::json!([
            "test", "-p", "app", "--test", "start", "--", "--exact", "changed"
        ])
    );
}

#[test]
fn falls_back_on_build_inputs_and_preserves_original_harness_flags() {
    let p = Project::new();
    let initial = p.ok(&["plan"]);
    assert_eq!(initial["fallback"], "empty diff");
    p.write("app/build.rs", "fn main() {}\n");
    let plan = p.ok(&["plan"]);
    assert!(plan["fallback"].as_str().unwrap().contains("build.rs"));
    let full = p.ok(&[
        "focus",
        "--quick",
        "--",
        "test",
        "--workspace",
        "--",
        "--ignored",
    ]);
    assert_eq!(full["partial"], false);
    assert_eq!(full["runs"].as_array().unwrap().len(), 1);
    assert_eq!(full["runs"][0]["cargo"], full["plan"]["cargo"]);
}

#[test]
fn coverage_report_only_supplies_valid_names_and_extends_the_selection() {
    let p = Project::new();
    p.edit();
    let mut report = serde_json::json!({
        "schema_version":1,
        "cache":{"status":"hit-exact","collect_shas":[{"sha":p.git(&["rev-parse","HEAD"])}]},
        "selection":{
            "changed_files":[{"path":"core_lib/src/add.rs"}],
            "selected_tests":[{"binary_id":"app::start","test_name":"launches_app"},
                              {"binary_id":"spare","test_name":"simple"}]
        }
    });
    let input = "target/coverage.json";
    p.write(input, &report.to_string());
    let plan = p.ok(&["plan", "--coverage", input]);
    assert_eq!(
        plan["covered_tests"]["app:test:start"],
        serde_json::json!(["launches_app"])
    );
    assert_eq!(
        plan["edited_tests"]["core_lib:lib:core_lib"],
        serde_json::json!(["add::math"])
    );
    assert_eq!(target(&plan, "spare:lib:spare")["run"], true);
    assert_eq!(plan["quick"].as_array().unwrap().len(), 3);
    report["selection"]["selected_tests"][0]["test_name"] = serde_json::json!("--list");
    p.write(input, &report.to_string());
    assert_eq!(
        p.ok(&["plan", "--coverage", input])["fallback"],
        "invalid coverage test name"
    );
    report["selection"]["changed_files"][0]["path"] = serde_json::json!("other.rs");
    p.write(input, &report.to_string());
    assert_eq!(
        p.ok(&["plan", "--coverage", input])["fallback"],
        "coverage paths differ from the requested diff"
    );
}

#[test]
fn nested_workspace_normalizes_paths_and_guards_outside_changes() {
    let p = Project::new();
    p.write(
        "nested/Cargo.toml",
        "[workspace]\n[package]\nname='nested'\nversion='0.1.0'\nedition='2021'\n",
    );
    p.write("nested/src/lib.rs", "#[test] fn before() {}\n");
    p.commit("nested workspace");
    p.write("nested/src/lib.rs", "#[test] fn changed() {}\n");
    p.commit("changed");
    let plan = p.ok(&["plan", "-C", "nested", "--head", "HEAD"]);
    assert_eq!(
        plan["changes"]["paths"],
        serde_json::json!(["nested/src/lib.rs"])
    );
    assert_eq!(
        plan["edited_tests"]["nested:lib:nested"],
        serde_json::json!(["changed"])
    );
    p.edit();
    let local = p.ok(&["plan", "-C", "nested"]);
    assert!(
        local["fallback"]
            .as_str()
            .unwrap()
            .contains("outside workspace")
    );
}

#[test]
fn changed_test_failure_stops_focus_without_retrying_a_broader_command() {
    let p = Project::new();
    p.write(
        "app/tests/start.rs",
        "#[test] fn broken() { panic!(\"seeded regression\"); }\n",
    );
    let out = p.run(&["focus", "--quick"]);
    assert_eq!(out.status.code(), Some(101));
    let report = out.json();
    assert_eq!(report["partial"], true);
    assert_eq!(report["runs"].as_array().unwrap().len(), 1);
    assert_eq!(report["runs"][0]["failures"], serde_json::json!(["broken"]));
    assert!(report["runs"][0]["first_failure_ms"].is_number());
    let audit = p.run(&["audit"]);
    assert_eq!(audit.status.code(), Some(101));
    assert_eq!(audit.json()["comparison"], "observed_failure_selected");
}

#[test]
fn optional_and_build_edges_are_kept_even_with_an_inactive_platform() {
    let p = Project::new();
    p.write(
        "spare/Cargo.toml",
        r#"
[package]
name="spare"
version="0.1.0"
edition="2021"
[target.'cfg(target_os = "none")'.build-dependencies]
helper = { package="app", path="../app", optional=true }
"#,
    );
    p.commit("optional build tool");
    p.edit();
    let report = p.ok(&["plan"]);
    assert_eq!(
        target(&report, "spare:lib:spare")["via"],
        serde_json::json!(["core_lib", "app", "spare"])
    );
}

#[test]
fn known_custom_library_never_receives_another_librarys_filter() {
    let p = Project::new();
    p.write(
        "spare/Cargo.toml",
        "[package]\nname='spare'\nversion='0.1.0'\nedition='2021'\n[lib]\nharness=false\n",
    );
    p.write(
        "spare/src/lib.rs",
        "fn main() { assert_eq!(std::env::args().count(),1); }\n",
    );
    p.commit("library harness");
    p.edit();
    let plan = p.ok(&["plan", "--", "test", "--workspace", "--all-features"]);
    assert_eq!(
        plan["quick"][0]["cargo"],
        serde_json::json!([
            "test",
            "--all-features",
            "-p",
            "core_lib",
            "--lib",
            "--",
            "--exact",
            "add::math"
        ])
    );
    assert_eq!(
        plan["quick"][1]["cargo"],
        serde_json::json!(["test", "--all-features", "-p", "spare", "--lib"])
    );
}

#[test]
fn runtime_rules_for_other_revisions_require_explicit_opt_in() {
    let p = Project::new();
    p.edit();
    let policy = "[[runtime]]\ntarget='app:test:future'\nbinaries=['app:bin:app']\n";
    p.write("target/config.toml", policy);
    let args = ["plan", "--config", "target/config.toml"];
    let strict = p.ok(&args);
    assert!(
        strict["fallback"]
            .as_str()
            .unwrap()
            .contains("unknown target")
    );
    p.write("target/config.toml", &format!("{policy}if_present=true\n"));
    assert!(p.ok(&args)["fallback"].is_null());
}

#[test]
fn procedural_macro_and_conditional_targets_widen_instead_of_guessing() {
    let p = Project::new();
    p.write(
        "spare/Cargo.toml",
        "[package]\nname='spare'\nversion='0.1.0'\nedition='2021'\n[lib]\nproc-macro=true\n",
    );
    p.write(
        "app/Cargo.toml",
        r#"
[package]
name="app"
version="0.1.0"
edition="2021"
[features]
extra=[]
[[test]]
name="start"
required-features=["extra"]
"#,
    );
    p.commit("conditional targets");
    p.edit();
    assert!(
        p.ok(&["plan"])["fallback"]
            .as_str()
            .unwrap()
            .contains("conditional features")
    );
    assert!(p.ok(&["plan", "--", "test", "--all-features"])["fallback"].is_null());
    p.write("spare/src/lib.rs", "extern crate proc_macro;\n");
    assert!(
        p.ok(&["plan", "--", "test", "--all-features"])["fallback"]
            .as_str()
            .unwrap()
            .contains("procedural macro")
    );
}

#[test]
fn cargo_outputs_distinguish_a_binary_from_its_test_harness() {
    let p = Project::new();
    p.edit();
    p.write("target/config.toml", "required_bins=['app:bin:app']\n");
    let full = p.ok(&["audit", "--config", "target/config.toml"]);
    assert_eq!(full["unobserved_bins"], serde_json::json!([]));
    let lib = p.ok(&[
        "audit",
        "--config",
        "target/config.toml",
        "--",
        "test",
        "--lib",
    ]);
    assert_eq!(lib["unobserved_bins"], serde_json::json!(["app:bin:app"]));
}

#[test]
fn unchanged_paths_do_not_certify_a_partial_or_dirty_baseline() {
    let p = Project::new();
    p.edit();
    let report = p.ok(&["audit"]);
    p.write("target/previous.json", &report.to_string());
    let plan = p.ok(&["plan", "--baseline", "target/previous.json"]);
    assert!(plan["fallback"].as_str().unwrap().contains("clean base"));
    let report = p.ok(&["focus", "--quick"]);
    p.write("target/previous.json", &report.to_string());
    let plan = p.ok(&["plan", "--baseline", "target/previous.json"]);
    assert!(
        plan["fallback"]
            .as_str()
            .unwrap()
            .contains("successful full")
    );
}

#[test]
fn a_named_selector_is_not_left_pointing_into_an_omitted_package() {
    let p = Project::new();
    p.write("spare/tests/second.rs", "#[test] fn other() {}\n");
    p.commit("test selection");
    p.write("app/tests/start.rs", "#[test] fn new_name() {}\n");
    let plan = p.ok(&[
        "plan",
        "--",
        "test",
        "--workspace",
        "--test",
        "start",
        "--test",
        "second",
    ]);
    assert_eq!(plan["focus"][0], plan["cargo"]);
    assert!(plan["fallback"].as_str().unwrap().contains("second"));
}

#[test]
fn audit_distinguishes_a_target_hit_from_a_quick_filter_miss() {
    let p = Project::new();
    p.write(
        "core_lib/src/lib.rs",
        "mod add;\n#[test]\nfn untouched() { panic!(\"unchanged\"); }\n",
    );
    p.commit("existing failure");
    p.edit();
    let out = p.run(&["audit"]);
    assert_eq!(out.status.code(), Some(101));
    let report = out.json();
    assert_eq!(report["comparison"], "observed_failure_selected");
    assert_eq!(report["quick_missed_targets"], serde_json::json!([]));
    assert_eq!(
        report["quick_missed_tests"],
        serde_json::json!(["untouched"])
    );
}

#[test]
fn audit_reports_a_failing_library_left_out_of_a_quick_integration_run() {
    let p = Project::new();
    p.write(
        "app/src/lib.rs",
        "#[test]\nfn existing() { panic!(\"intermittent failure\"); }\n",
    );
    p.commit("preexisting library failure");
    p.write("app/tests/start.rs", "#[test]\nfn new_regression() {}\n");
    let audit = p.run(&["audit"]);
    assert_eq!(audit.status.code(), Some(101));
    let report = audit.json();
    assert_eq!(report["comparison"], "observed_failure_selected");
    assert_eq!(
        report["quick_missed_targets"],
        serde_json::json!(["app:lib:app"])
    );
    assert_eq!(report["missed_targets"], serde_json::json!([]));
}
