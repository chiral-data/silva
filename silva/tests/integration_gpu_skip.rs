//! `silva run --skip-gpu-if-unavailable` (#150): on a host with no GPU runtime,
//! a `gpu = "required"` job and the jobs that depend on it are skipped and
//! reported, the rest run, and the run ends as completed with skips. Without
//! the flag the run is refused as before. Needs Docker; skipped on a host with
//! a GPU, where nothing would be skipped.

use std::path::PathBuf;
use std::process::Command;

mod common;
use common::{docker_available, silva_bin};

/// Docker but no NVIDIA runtime, as on CI's runners.
fn gpu_less_docker_host() -> bool {
    docker_available() && Command::new("nvidia-smi").output().is_err()
}

/// `silva run --json` on a fixture: (success, every event).
fn run_fixture(name: &str, extra: &[&str], env: &[(&str, &str)]) -> (bool, Vec<serde_json::Value>) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let output = Command::new(silva_bin())
        .args(["run", "--json", "--no-update"])
        .args(extra)
        .arg(&fixture)
        .envs(env.iter().copied())
        .output()
        .expect("Failed to run silva binary");
    let events: Vec<serde_json::Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    if let Some(dir) = events
        .iter()
        .rev()
        .find_map(|e| e["outputDir"].as_str().map(PathBuf::from))
    {
        let _ = std::fs::remove_dir_all(dir);
    }
    (output.status.success(), events)
}

fn run(extra: &[&str]) -> (bool, Vec<serde_json::Value>) {
    run_fixture("workflow-gpu-skip", extra, &[])
}

fn final_event(events: &[serde_json::Value]) -> &serde_json::Value {
    events
        .iter()
        .rev()
        .find(|e| e["event"] == "workflow")
        .expect("a final workflow event")
}

fn result<'a>(event: &'a serde_json::Value, job: &str) -> &'a serde_json::Value {
    event["results"]
        .as_array()
        .and_then(|results| results.iter().find(|r| r["job"] == job))
        .unwrap_or_else(|| panic!("no result for {job}: {event}"))
}

#[test]
fn without_the_flag_a_required_gpu_job_still_refuses_the_run() {
    if !gpu_less_docker_host() {
        eprintln!("[SKIP] needs Docker on a host without a GPU");
        return;
    }
    let (success, events) = run(&[]);
    assert!(!success);
    let text = serde_json::to_string(&events).unwrap();
    assert!(
        text.contains(
            "This host has no GPU runtime, but these jobs declare gpu = \\\"required\\\""
        ),
        "{text}"
    );
    assert_eq!(final_event(&events)["status"], "failed");
}

#[test]
fn with_the_flag_the_gpu_job_and_its_dependents_are_skipped_and_the_rest_run() {
    if !gpu_less_docker_host() {
        eprintln!("[SKIP] needs Docker on a host without a GPU");
        return;
    }
    let (success, events) = run(&["--skip-gpu-if-unavailable"]);
    let last = final_event(&events);
    assert!(success, "{last}");
    assert_eq!(last["status"], "completed_with_skips", "{last}");
    assert_eq!(result(last, "01-cpu")["result"], "passed");
    assert_eq!(result(last, "04-after-cpu")["result"], "passed");
    assert_eq!(result(last, "02-gpu")["result"], "skipped");
    assert_eq!(result(last, "02-gpu")["reasonCode"], "no-gpu");
    assert_eq!(result(last, "03-after-gpu")["result"], "skipped");
    assert_eq!(
        result(last, "03-after-gpu")["reasonCode"],
        "upstream-skipped"
    );
    // Each skip is also a `job` event a streaming caller sees.
    assert!(events.iter().any(|e| e["event"] == "job"
        && e["job"] == "02-gpu"
        && e["status"] == "skipped"
        && e["reasonCode"] == "no-gpu"));
}

#[test]
fn a_skipped_first_job_is_not_credited_with_the_app_image_build() {
    if !gpu_less_docker_host() {
        eprintln!("[SKIP] needs Docker on a host without a GPU");
        return;
    }
    // 01-gpu is the first job folder, and 02-app runs on an image built from
    // apps/ before any job: the build is 02-app's, not the skipped job's.
    let (success, events) =
        run_fixture("workflow-gpu-skip-app", &["--skip-gpu-if-unavailable"], &[]);
    let last = final_event(&events);
    assert!(success, "{last}");
    assert_eq!(last["status"], "completed_with_skips", "{last}");
    assert_eq!(result(last, "01-gpu")["result"], "skipped");
    assert_eq!(result(last, "01-gpu")["reasonCode"], "no-gpu");
    assert_eq!(result(last, "02-app")["result"], "passed");
    assert!(
        !events
            .iter()
            .any(|e| e["job"] == "01-gpu" && e["status"] == "building_image"),
        "the skipped job reported an image build"
    );
}

#[test]
fn the_skip_after_a_failure_reports_upstream_failed() {
    // No Docker at this address: the first job fails, so the run stops and
    // the rest are skipped because of it. Needs no Docker at all.
    let (success, events) = run_fixture(
        "workflow-gpu-skip",
        &[],
        &[("DOCKER_HOST", "unix:///nonexistent/silva-test.sock")],
    );
    assert!(!success);
    let last = final_event(&events);
    assert_eq!(last["status"], "failed", "{last}");
    for job in ["02-gpu", "03-after-gpu", "04-after-cpu"] {
        assert_eq!(result(last, job)["result"], "skipped", "{job}: {last}");
        assert_eq!(
            result(last, job)["reasonCode"],
            "upstream-failed",
            "{job}: {last}"
        );
    }
}
