//! Integration tests for stopping `silva run` with a signal (#99, #157): the
//! run's container is removed and the run reports itself as cancelled.
//!
//! Requirements:
//! - Docker must be running
//! - ubuntu:latest image should be available (will be pulled if not)
#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

mod common;
use common::{docker_available, silva_bin};

fn container_count() -> usize {
    let output = Command::new("docker")
        .args(["ps", "-aq"])
        .output()
        .expect("Failed to run docker ps");
    String::from_utf8_lossy(&output.stdout).lines().count()
}

/// Polls `check` until it holds or `limit` runs out.
fn wait_until(limit: Duration, check: impl Fn() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < limit {
        if check() {
            return true;
        }
        sleep(Duration::from_millis(200));
    }
    check()
}

/// Waits for the child to exit, killing it if it outlives `limit`.
fn wait_child(child: &mut Child, limit: Duration) -> Option<i32> {
    let started = Instant::now();
    while started.elapsed() < limit {
        if let Some(status) = child.try_wait().expect("try_wait failed") {
            return status.code();
        }
        sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// Starts the sleeping fixture, sends `signal` once its container is up, and
/// returns (exit code, combined output, containers left over).
fn stop_run_with(signal: &str, json: bool) -> (Option<i32>, String, usize) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workflow-signal");
    let out_dir = tempfile::tempdir().expect("tempdir");
    let log = out_dir.path().join("out.log");
    let file = fs::File::create(&log).expect("log file");

    let before = container_count();
    let mut cmd = Command::new(silva_bin());
    cmd.arg("run").arg(&fixture);
    if json {
        cmd.arg("--json");
    }
    let mut child = cmd
        .stdout(Stdio::from(file.try_clone().unwrap()))
        .stderr(Stdio::from(file))
        .spawn()
        .expect("Failed to run silva binary");

    // Generous: the first run may pull the image.
    let started = wait_until(Duration::from_secs(120), || container_count() > before);
    if !started {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "the job's container never appeared:\n{}",
            fs::read_to_string(&log).unwrap_or_default()
        );
    }
    // Let the job's script start inside the container.
    sleep(Duration::from_secs(2));

    let sent = Command::new("kill")
        .args([&format!("-{signal}"), &child.id().to_string()])
        .status()
        .expect("Failed to run kill");
    assert!(sent.success(), "kill -{signal} failed");

    // Well under the job's 60 s: the run must stop, not finish.
    let code = wait_child(&mut child, Duration::from_secs(40));
    let output = fs::read_to_string(&log).unwrap_or_default();
    (code, output, container_count().saturating_sub(before))
}

#[test]
fn sigterm_removes_the_container_and_reports_cancelled() {
    if !docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let (code, output, leftover) = stop_run_with("TERM", true);

    assert_eq!(code, Some(1), "exit code; output:\n{output}");
    assert_eq!(leftover, 0, "container left running; output:\n{output}");
    let last = output
        .lines()
        .rev()
        .find(|l| l.starts_with('{'))
        .unwrap_or_default();
    let event: serde_json::Value = serde_json::from_str(last)
        .unwrap_or_else(|e| panic!("last line is not JSON ({e}):\n{output}"));
    assert_eq!(event["event"], "workflow", "output:\n{output}");
    assert_eq!(event["status"], "cancelled", "output:\n{output}");
    assert!(event["outputDir"].is_string(), "output:\n{output}");
}

#[test]
fn sigint_removes_the_container_and_reports_cancelled() {
    if !docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let (code, output, leftover) = stop_run_with("INT", false);

    assert_eq!(code, Some(1), "exit code; output:\n{output}");
    assert_eq!(leftover, 0, "container left running; output:\n{output}");
    assert!(output.contains("Workflow cancelled"), "output:\n{output}");
    assert!(output.contains("Working folder:"), "output:\n{output}");
}
