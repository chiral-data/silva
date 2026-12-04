//! Helpers shared by the integration tests. Each test file is its own crate
//! and uses only some of them, hence `#[allow(dead_code)]`.

use std::path::PathBuf;
use std::process::Command;

/// The `silva` binary under test.
#[allow(dead_code)]
pub fn silva_bin() -> PathBuf {
    // Set by cargo for integration tests, so this doesn't depend on where
    // cargo puts the test executables, which Rust 1.100 changed.
    PathBuf::from(env!("CARGO_BIN_EXE_silva"))
}

/// Whether a Docker daemon is reachable; callers skip themselves when it isn't.
#[allow(dead_code)]
pub fn docker_available() -> bool {
    matches!(
        Command::new("docker").arg("info").output(),
        Ok(o) if o.status.success()
    )
}
