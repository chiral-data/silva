//! # Docker Integration Usage Guide
//!
//! This project now includes comprehensive Docker support via the Bollard library, allowing you to build images, run containers, and execute jobs with sequential script execution.
//!
//! ## Features
//!
//! ### Core Functionality
//! - **Image Building**: Build Docker images from Dockerfiles
//! - **Image Pulling**: Pull Docker images from registries
//! - **Container Management**: Create, start, and manage containers
//! - **Sequential Script Execution**: Run pre_run.sh → run.sh → post_run.sh in order
//! - **Log Streaming**: Real-time log capture with stdout/stderr separation
//! - **UI Integration**: Visual log viewer with scrolling and status display
//!
//! ### Job Configuration
//!
//! Jobs are configured via `@job.toml` file:
//!
//! ```toml
//! [container]
//! # Option 1: Use a Docker image from a registry
//! docker_image = "ubuntu:22.04"
//!
//! # Option 2: Build from a Dockerfile (uncomment to use)
//! # dockerfile = "./Dockerfile"
//!
//! [scripts]
//! # All fields are optional with defaults shown
//! pre = "pre_run.sh"    # default: "pre_run.sh"
//! run = "run.sh"        # default: "run.sh"
//! post = "post_run.sh"  # default: "post_run.sh"
//! ```
//!
//! ## Programmatic Usage
//!
//! ### UI Keyboard Shortcuts
//!
//! When using the terminal UI:
//!
//! - **`d`** - Toggle Docker logs popup
//! - **`↑`** - Scroll logs up
//! - **`↓`** - Scroll logs down
//! - **`b`** - Jump to bottom of logs
//! - **`q`** - Quit application
//!
//! ## Architecture
//!
//! ### Module Structure
//!
//! src/docker
//!  - mod.rs          # Module exports
//!  - error.rs        # Docker-specific errors
//!  - executor.rs     # Core Docker operations
//!  - logs.rs         # Log buffer management
//!  - state.rs        # Job state tracking
//!
//! ### Docker Executor
//!
//! The `DockerExecutor` handles:
//! - Docker client initialization
//! - Image building from Dockerfile
//! - Image pulling from registries
//! - Container lifecycle management
//! - Script execution with output capture
//!
//! ### Log Management
//!
//! Logs are stored in a circular buffer (default 10,000 lines) with:
//! - Timestamps for each line
//! - Source identification (stdout/stderr)
//! - Efficient rotation when buffer fills
//!
//! ### State Management
//!
//! Job execution tracks:
//! - Current status (Idle, Building, Running scripts, etc.)
//! - Start/end timestamps
//! - Container ID
//! - Error messages
//! - Log buffer
//!
//! ## Script Execution
//!
//! Scripts are executed sequentially inside the container:
//!
//! 1. **Pre-run script** (`pre_run.sh`) - Setup/preparation
//! 2. **Main script** (`run.sh`) - Primary computation
//! 3. **Post-run script** (`post_run.sh`) - Cleanup/finalization
//!
//! Execution stops immediately if any script fails (returns non-zero exit code).
//!
//! ## Error Handling
//!
//! The system provides detailed error types:
//! - `BollardError` - Docker API errors
//! - `ImageBuildFailed` - Image build failures
//! - `ImagePullFailed` - Image pull failures
//! - `ContainerCreateFailed` - Container creation errors
//! - `ScriptExecutionFailed` - Script execution failures with exit codes
//! - `LogStreamError` - Log streaming issues
//!
//! ## Testing
//!
//! Run tests with:
//! ```bash
//! cargo test docker
//! ```
//!
//! Current test coverage:
//! - Log buffer operations (push, rotate, tail)
//! - Job state transitions
//! - Status tracking
//! - Error handling
//!
//! ## Requirements
//!
//! - Docker daemon running locally
//! - Bollard 0.17+
//! - Tokio async runtime
//! - Scripts must be available in container (mount volume or include in image)
//!
//! ## Future Enhancements
//!
//! Potential improvements:
//! - Volume mounting for script injection
//! - Environment variable passing
//! - Network configuration
//! - Resource limits (CPU/memory)
//! - Multiple container orchestration
//! - Background job execution
//! - Job queue management

use bollard::Docker;
use bollard::container::{Config, LogOutput, RemoveContainerOptions};
use bollard::exec::{CreateExecOptions, StartExecResults};
use bollard::image::{BuildImageOptions, CreateImageOptions};

use super::context_hash::{APP_HASH_LABEL, hash_build_context};
use futures_util::stream::StreamExt;
use std::collections::HashMap;
use std::default::Default;
use std::path::Path;
use std::time::Duration;
use tokio::sync::mpsc;

use crate::components::workflow;
use crate::components::workflow::LocalApp;
use job_config::job::{GpuMode, JobMeta, Resources};
use job_config::workflow::WorkflowMeta;

use super::error::DockerError;
use super::job::JobStatus;
use super::logs::{LogBuffer, LogLine, LogSource};

/// Result of a Docker job execution.
#[derive(Debug)]
pub struct JobResult {
    pub container_id: Option<String>,
    pub status: JobStatus,
    pub logs: LogBuffer,
}

impl Default for JobResult {
    fn default() -> Self {
        Self {
            container_id: None,
            status: JobStatus::Idle,
            logs: LogBuffer::default(),
        }
    }
}

impl JobResult {
    /// Acquires resources from another JobResult, transferring ownership of container ID and logs.
    ///
    /// # Arguments
    ///
    /// * `source` - The source JobResult to acquire resources from (will be emptied)
    ///
    /// # Behavior
    ///
    /// - Takes the container_id from source if present
    /// - Appends all logs from source to self
    /// - Resets status to Idle
    pub fn acquire(&mut self, source: &mut JobResult) {
        if let Some(id) = source.container_id.take() {
            self.container_id = Some(id);
        }
        self.status = JobStatus::Idle;
        self.logs.append(&mut source.logs);
    }
}

/// Detected GPU runtime on the host.
#[derive(Debug, Clone, PartialEq)]
pub enum GpuRuntime {
    /// NVIDIA GPU available (via NVIDIA Container Toolkit runtime).
    Nvidia,
    /// AMD GPU available (via ROCm, /dev/kfd + /dev/dri).
    Rocm,
    /// No GPU runtime detected on the host.
    None,
}

/// How one exec of a script ended.
#[derive(Debug)]
enum ExecOutcome {
    Exited(i64),
    TimedOut,
    /// Never retried: the user asked the workflow to stop.
    Cancelled,
}

/// The wait after failed attempt `attempt` (1-based) of `run`: 10 s, doubling.
fn retry_backoff(attempt: u32) -> Duration {
    Duration::from_secs(10 << (attempt - 1).min(job_config::job::MAX_RETRY))
}

/// The reuse-cache key: the image alone when a job declares nothing, so such
/// jobs share a container as before; otherwise the image plus its resources.
fn registry_key(image: &str, resources: Option<&Resources>) -> String {
    let Some(resources) = resources else {
        return image.to_string();
    };
    let mut parts = Vec::new();
    if let Some(cpus) = resources.cpus {
        parts.push(format!("cpus={cpus}"));
    }
    if let Some(memory) = &resources.memory {
        parts.push(format!("memory={}", memory.bytes()));
    }
    match resources.gpu.unwrap_or_default() {
        GpuMode::Auto => {}
        gpu => parts.push(format!("gpu={gpu}")),
    }
    if parts.is_empty() {
        image.to_string()
    } else {
        format!("{image}#{}", parts.join(","))
    }
}

fn nano_cpus(cpus: f64) -> i64 {
    (cpus * 1e9).round() as i64
}

/// Whether Docker recorded the limits asked for. A dropped swap cap is only a
/// note: the memory limit itself still holds.
fn limits_took(
    requested: &Resources,
    host_config: &bollard::models::HostConfig,
) -> Result<Option<String>, String> {
    if let Some(cpus) = requested.cpus {
        let got = host_config.nano_cpus.unwrap_or(0);
        if got != nano_cpus(cpus) {
            return Err(format!(
                "cpus = {cpus} was not applied: Docker recorded NanoCpus {got}"
            ));
        }
    }
    if let Some(memory) = &requested.memory {
        let want = memory.bytes() as i64;
        let got = host_config.memory.unwrap_or(0);
        if got != want {
            return Err(format!(
                "memory = \"{memory}\" was not applied: Docker recorded Memory {got}"
            ));
        }
        if host_config.memory_swap.unwrap_or(0) != want {
            return Ok(Some(format!(
                "this host does not cap swap, so the container may swap beyond memory = \"{memory}\""
            )));
        }
    }
    Ok(None)
}

/// Docker executor for building images and running jobs.
pub struct DockerExecutor {
    client: Docker,
    tx: mpsc::Sender<(usize, JobStatus, LogLine)>,
    job_idx: usize,
    host_gpu: GpuRuntime,
}

/// Renders a bollard error, recovering the message its `Display` throws away.
///
/// `Error::DockerStreamError` is declared as `#[error("Docker stream error")]`,
/// so the string Docker actually sent -- for a failing build, the command and
/// its exit code -- never reaches the user through `to_string()`.
fn stream_error_message(err: &bollard::errors::Error) -> String {
    match err {
        bollard::errors::Error::DockerStreamError { error } => error.trim().to_string(),
        other => other.to_string(),
    }
}

/// A param value as its `PARAM_*` environment variable carries it.
pub(crate) fn env_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => "null".to_string(),
        v => v.to_string(),
    }
}

/// The parameter values a job runs with, by key, lowest layer first:
/// workflow defaults, `global_params.json`, the job's defaults, its `params.json`.
///
/// A param the job declares itself shadows the workflow's, so a global value
/// does not reach a job that redeclares it.
pub fn resolve_params(
    workflow_meta: &WorkflowMeta,
    global_values: &job_config::params::WorkflowParams,
    job_meta: &JobMeta,
    job_values: &job_config::params::JobParams,
) -> job_config::params::JobParams {
    use job_config::params::with_defaults;
    let mut merged = with_defaults(&workflow_meta.params, global_values);
    merged.extend(with_defaults(&job_meta.params, job_values));
    merged
}

impl DockerExecutor {
    /// Creates a new Docker executor.
    ///
    /// Connects to Docker using the default connection method (typically Unix socket or Windows named pipe).
    ///
    /// # Arguments
    ///
    /// * `tx` - Message channel sender for streaming job status and logs
    ///
    /// # Returns
    ///
    /// * `Ok(DockerExecutor)` - Successfully connected to Docker daemon
    /// * `Err(DockerError)` - Failed to connect to Docker (daemon may not be running)
    pub fn new(tx: mpsc::Sender<(usize, JobStatus, LogLine)>) -> Result<Self, DockerError> {
        let client = Docker::connect_with_defaults()?;
        Ok(Self {
            client,
            tx,
            job_idx: 0,
            host_gpu: GpuRuntime::None,
        })
    }

    /// Detects GPU runtime available on the host. Call once before running jobs.
    /// Checks for NVIDIA first (Docker runtime or nvidia-smi), then AMD/ROCm (amd-smi or rocm-smi).
    pub async fn detect_host_gpu(&mut self) {
        // Check for NVIDIA runtime via Docker daemon info
        if let Ok(info) = self.client.info().await
            && let Some(runtimes) = info.runtimes
            && runtimes.contains_key("nvidia")
        {
            self.host_gpu = GpuRuntime::Nvidia;
            return;
        }

        // Check for NVIDIA GPU via nvidia-smi
        if std::process::Command::new("nvidia-smi")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            self.host_gpu = GpuRuntime::Nvidia;
            return;
        }

        // Check for AMD/ROCm GPU via amd-smi or rocm-smi
        if std::process::Command::new("amd-smi")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            || std::process::Command::new("rocm-smi")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        {
            self.host_gpu = GpuRuntime::Rocm;
        }
    }

    /// Detects whether a Docker image is GPU-capable by inspecting its environment variables.
    /// Returns the GPU type the image was built for, or None.
    async fn detect_image_gpu(&self, image_name: &str) -> GpuRuntime {
        if let Ok(image_info) = self.client.inspect_image(image_name).await
            && let Some(config) = image_info.config
            && let Some(env_vars) = config.env
        {
            for env in &env_vars {
                if env.starts_with("NVIDIA_VISIBLE_DEVICES=") || env.starts_with("CUDA_VERSION=") {
                    return GpuRuntime::Nvidia;
                }
                if env.starts_with("ROCM_VERSION=") || env.starts_with("HSA_OVERRIDE_GFX_VERSION=")
                {
                    return GpuRuntime::Rocm;
                }
            }
        }
        GpuRuntime::None
    }

    /// Sets the current job index for message tagging.
    ///
    /// # Arguments
    ///
    /// * `new_job_idx` - The job index to use for subsequent messages sent via the channel
    ///
    /// # Usage
    ///
    /// This is useful when running multiple jobs with the same executor instance,
    /// allowing the receiver to distinguish which job each message belongs to.
    pub fn set_job_idx(&mut self, new_job_idx: usize) {
        self.job_idx = new_job_idx;
    }

    /// Sends a message via the channel with the current job index.
    ///
    /// # Arguments
    ///
    /// * `status` - The job status
    /// * `log_line` - The log line to send
    ///
    /// # Returns
    ///
    /// * `Ok(())` - Message sent successfully
    /// * `Err(DockerError)` - Channel send error
    async fn tx_send(&self, status: JobStatus, log_line: LogLine) -> Result<(), DockerError> {
        self.tx
            .send((self.job_idx, status, log_line))
            .await
            .map_err(|e| {
                DockerError::ChannelSendMessageError(format!(
                    "Message channel receiver dropped: {e}"
                ))
            })
    }

    /// Returns true when `image` is already present in the local Docker daemon.
    ///
    /// Used to keep the local app image build idempotent: an image that exists
    /// is not rebuilt. `pull_image` performs the same check for its own path.
    pub async fn image_exists_locally(&self, image: &str) -> bool {
        self.client.inspect_image(image).await.is_ok()
    }

    /// The build hash recorded on `image`: `None` when the image is absent,
    /// `Some(None)` when it exists without the label.
    async fn image_app_hash(&self, image: &str) -> Option<Option<String>> {
        let info = self.client.inspect_image(image).await.ok()?;
        Some(
            info.config
                .and_then(|c| c.labels)
                .and_then(|mut l| l.remove(APP_HASH_LABEL)),
        )
    }

    /// Builds the local app images a workflow ships in its `apps/` folder,
    /// skipping any whose recorded build hash matches the folder.
    ///
    /// These images exist in no registry, so a job referencing one cannot be
    /// satisfied by a pull — see `components::workflow::apps` for how they are
    /// discovered and which of them a given workflow needs.
    ///
    /// A workflow with no `apps/` folder yields an empty slice and this is a
    /// no-op.
    pub async fn ensure_local_app_images(&self, apps: &[LocalApp]) -> Result<(), DockerError> {
        if apps.is_empty() {
            return Ok(());
        }

        let log_line = LogLine::new(
            LogSource::Stdout,
            format!(
                "Workflow ships {} local app image(s): {}",
                apps.len(),
                apps.iter()
                    .map(|a| a.image.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        self.tx_send(JobStatus::BuildingImage, log_line).await?;

        for app in apps {
            let context = app.dockerfile.parent().ok_or_else(|| {
                DockerError::ImageBuildFailed("Invalid Dockerfile path".to_string())
            })?;
            let hash = hash_build_context(context).map_err(|e| {
                DockerError::ImageBuildFailed(format!(
                    "Cannot hash build context {}: {e}",
                    context.display()
                ))
            })?;

            let reason = match self.image_app_hash(&app.image).await {
                None => Some("image not present"),
                Some(None) => Some("image has no build hash, built by an older silva"),
                Some(Some(built)) if built != hash => Some("build folder changed"),
                Some(Some(_)) => None,
            };

            let Some(reason) = reason else {
                let log_line = LogLine::new(
                    LogSource::Stdout,
                    format!("Local app image up to date, skipping: {}", app.image),
                );
                self.tx_send(JobStatus::BuildingImage, log_line).await?;
                continue;
            };

            let log_line = LogLine::new(
                LogSource::Stdout,
                format!("Building local app image {} ({reason})", app.image),
            );
            self.tx_send(JobStatus::BuildingImage, log_line).await?;
            self.build_image(&app.image, &app.dockerfile, Some(&hash))
                .await?;
        }

        Ok(())
    }

    /// Builds a Docker image from a Dockerfile.
    ///
    /// # Arguments
    ///
    /// * `image_tag` - Full `name:tag` to apply to the built image
    /// * `dockerfile_path` - Path to the Dockerfile; its parent is the build context
    /// * `app_hash` - Build-context hash to record on the image as [`APP_HASH_LABEL`]
    ///
    /// # Returns
    ///
    /// * `Ok(String)` - The tag the image was built under
    /// * `Err(DockerError)` - Build error
    pub async fn build_image(
        &self,
        image_tag: &str,
        dockerfile_path: &Path,
        app_hash: Option<&str>,
    ) -> Result<String, DockerError> {
        // update job entry
        let log_line = LogLine::new(
            LogSource::Stdout,
            format!("Building image from: {dockerfile_path:?}"),
        );
        self.tx_send(JobStatus::BuildingImage, log_line).await?;

        // docker builds image
        let path = Path::new(dockerfile_path);
        let context_path = path
            .parent()
            .ok_or_else(|| DockerError::ImageBuildFailed("Invalid Dockerfile path".to_string()))?;

        // Create tar archive of the build context
        let tar_file = self.create_tar_archive(context_path)?;

        let build_options = BuildImageOptions {
            dockerfile: path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("Dockerfile"),
            t: image_tag,
            rm: true,
            labels: app_hash
                .map(|h| HashMap::from([(APP_HASH_LABEL, h)]))
                .unwrap_or_default(),
            ..Default::default()
        };

        let mut stream = self
            .client
            .build_image(build_options, None, Some(tar_file.into()));

        let mut image_id = String::new();
        while let Some(result) = stream.next().await {
            match result {
                Ok(output) => {
                    if let Some(error) = output.error {
                        let detail = output
                            .error_detail
                            .and_then(|d| d.message)
                            .map(|m| m.trim().to_string())
                            .filter(|m| !m.is_empty() && m != error.trim())
                            .map(|m| format!(" ({m})"))
                            .unwrap_or_default();
                        return Err(DockerError::ImageBuildFailed(format!(
                            "{}{detail}",
                            error.trim()
                        )));
                    }

                    if let Some(text) = output.stream {
                        // Docker sends build output in fragments that may carry
                        // several lines or just a newline. Stream the real
                        // content through so a failing build is diagnosable
                        // from the log alone.
                        for line in text.lines().filter(|l| !l.trim().is_empty()) {
                            let log_line =
                                LogLine::new(LogSource::Stdout, line.trim_end().to_string());
                            self.tx_send(JobStatus::BuildingImage, log_line).await?;
                        }

                        if text.contains("Successfully built") {
                            image_id = text
                                .split_whitespace()
                                .last()
                                .unwrap_or("")
                                .trim()
                                .to_string();
                        }
                    }
                }
                Err(e) => return Err(DockerError::ImageBuildFailed(stream_error_message(&e))),
            }
        }

        let log_line = LogLine::new(
            LogSource::Stdout,
            format!("Built {image_tag} with image id: {image_id}"),
        );
        self.tx_send(JobStatus::BuildingImage, log_line).await?;

        Ok(image_tag.to_string())
    }

    /// Pulls a Docker image from a registry.
    ///
    /// # Arguments
    ///
    /// * `image_url` - Docker image URL (e.g., "ubuntu:22.04")
    ///
    /// # Returns
    ///
    /// * `Ok(())` - Image pulled successfully
    /// * `Err(DockerError)` - Pull error
    pub async fn pull_image(&self, image_url: &str) -> Result<(), DockerError> {
        // Check if image exists locally first
        if self.client.inspect_image(image_url).await.is_ok() {
            let log_line = LogLine::new(
                LogSource::Stdout,
                format!("Image already exists locally: {image_url}"),
            );
            self.tx_send(JobStatus::PullingImage, log_line).await?;
            return Ok(());
        }

        // update job entry
        let log_line = LogLine::new(LogSource::Stdout, format!("Pulling image: {image_url}"));
        self.tx_send(JobStatus::PullingImage, log_line).await?;

        // docker pulls image
        let options = Some(CreateImageOptions {
            from_image: image_url,
            ..Default::default()
        });

        let mut stream = self.client.create_image(options, None, None);

        while let Some(result) = stream.next().await {
            match result {
                Ok(info) => {
                    // Build progress message from CreateImageInfo fields
                    let mut parts = Vec::new();

                    if let Some(id) = &info.id {
                        parts.push(id.clone());
                    }

                    if let Some(status) = &info.status {
                        parts.push(status.clone());
                    }

                    // Add progress percentage if available
                    if let Some(detail) = &info.progress_detail
                        && let (Some(current), Some(total)) = (detail.current, detail.total)
                        && total > 0
                    {
                        let percent = (current as f64 / total as f64 * 100.0) as u32;
                        parts.push(format!("{}%", percent));
                    }

                    // Send progress update if we have any info
                    if !parts.is_empty() {
                        let progress_msg = parts.join(": ");
                        let log_line = LogLine::new(LogSource::Stdout, progress_msg);
                        self.tx_send(JobStatus::PullingImage, log_line).await?;
                    }

                    // Check for errors in the response
                    if let Some(error) = &info.error {
                        return Err(DockerError::ImagePullFailed(error.clone()));
                    }
                }
                // stream_error_message rather than to_string: a mid-stream pull
                // failure arrives as Error::DockerStreamError, whose Display is
                // the literal "Docker stream error" and drops what Docker said.
                Err(e) => return Err(DockerError::ImagePullFailed(stream_error_message(&e))),
            }
        }

        Ok(())
    }

    /// Runs a job based on the provided configuration.
    ///
    /// # Arguments
    ///
    /// * `job_folder` - Path to the job folder (mounted as /workspace in container)
    /// * `config` - Job configuration specifying container image/Dockerfile and scripts
    /// * `workflow_params`, `job_params` - the raw contents of `global_params.json`
    ///   and `params.json` (empty when absent); declared defaults are filled in
    ///   here by `resolve_params`, not by the caller
    /// * `cli_env_vars` - `KEY=VALUE` strings from `-e/--env`, injected unprefixed
    ///   regardless of `workflow_meta.env_passthrough`
    /// * `cancel_rx` - Channel receiver for cancellation signals
    ///
    /// # Returns
    ///
    /// * `Ok(String)` - Container ID of the job container (for cleanup later)
    /// * `Err(DockerError)` - Fatal execution error
    ///
    /// # Behavior
    ///
    /// 1. Pulls/builds the Docker image specified in config
    /// 2. Creates and starts a container with job_folder mounted
    /// 3. Executes pre-run, run, and post-run scripts sequentially
    /// 4. Returns the container ID (container is NOT stopped/removed)
    /// 5. Can be interrupted via cancel_rx channel
    ///
    /// Job status and logs are streamed via the message channel throughout execution.
    ///
    /// **Note**: The container is left running. Call `cleanup_containers()` after all jobs complete.
    pub async fn run_job(
        &self,
        (workflow_meta, workflow_folder, workflow_params): (
            &WorkflowMeta,
            &Path,
            &job_config::params::WorkflowParams,
        ),
        (job, config, job_params): (
            &workflow::JobFolder,
            &JobMeta,
            &job_config::params::JobParams,
        ),
        cli_env_vars: &[String],
        container_registry: &mut std::collections::HashMap<String, String>,
        cancel_rx: &mut mpsc::Receiver<()>,
    ) -> Result<String, DockerError> {
        let work_dir = "/workspace";

        // Pull the Docker image
        let image_name = &config.container.image;
        self.pull_image(image_name).await?;

        let resources = config.resources.as_ref();
        let key = registry_key(image_name, resources);
        let mut container_id = Some(
            self.reuse_or_create_container(
                image_name,
                (&key, resources),
                workflow_folder,
                container_registry,
            )
            .await?,
        );

        let merged_params = resolve_params(workflow_meta, workflow_params, config, job_params);

        // Convert merged parameters to environment variables
        let mut env_vars: Vec<String> = Vec::new();
        for (param_name, param_value) in &merged_params {
            // Add with PARAM_ prefix to avoid conflicts
            env_vars.push(format!(
                "PARAM_{}={}",
                param_name.to_uppercase(),
                env_value(param_value)
            ));
        }

        // Forward selected host environment variables into the container exec environment.
        for key in workflow_meta.env_passthrough.as_deref().unwrap_or(&[]) {
            if let Ok(val) = std::env::var(key) {
                env_vars.push(format!("{key}={val}"));
            }
        }

        // Inject -e/--env CLI values unconditionally, unprefixed — independent of
        // (and taking precedence over) the env_passthrough allowlist above.
        for entry in cli_env_vars {
            env_vars.push(entry.clone());
        }

        if !cli_env_vars.is_empty() {
            let log_line = LogLine::new(
                LogSource::Stdout,
                format!("Setting {} CLI env var(s) via -e/--env", cli_env_vars.len()),
            );
            self.tx_send(JobStatus::CreatingContainer, log_line).await?;
        }

        if !env_vars.is_empty() {
            let log_line = LogLine::new(
                LogSource::Stdout,
                format!(
                    "Setting {} environment variable(s), {} of them PARAM_*",
                    env_vars.len(),
                    merged_params.len()
                ),
            );
            self.tx_send(JobStatus::CreatingContainer, log_line).await?;
        }

        // Execute scripts sequentially; only `run` is retried and timed.
        let scripts = vec![
            ("pre_run.sh", &config.scripts.pre),
            ("run.sh", &config.scripts.run),
            ("post_run.sh", &config.scripts.post),
        ];
        let job_workdir = format!("{}/{}", work_dir, job.name);
        let timeout_text = config
            .timeout
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();

        let mut all_scripts_succeeded = true;
        for (name, script) in scripts {
            if ["pre_run.sh", "post_run.sh"].contains(&name)
                && !workflow_folder.join(&job.name).join(script).exists()
            {
                let log_line = LogLine::new(
                    LogSource::Stdout,
                    format!("Script {script} not found ... skip"),
                );
                self.tx_send(JobStatus::Running, log_line).await?;
                continue;
            }

            let (attempts, time_limit) = if name == "run.sh" {
                (
                    config.retry.unwrap_or(0) + 1,
                    config.timeout.as_ref().map(|t| t.duration()),
                )
            } else {
                (1, None)
            };

            let mut attempt = 1;
            let outcome = loop {
                let container = match &container_id {
                    Some(id) => id.clone(),
                    None => {
                        let id = self
                            .reuse_or_create_container(
                                image_name,
                                (&key, resources),
                                workflow_folder,
                                container_registry,
                            )
                            .await?;
                        container_id = Some(id.clone());
                        id
                    }
                };

                let attempt_note = if attempts > 1 {
                    format!(" (attempt {attempt} of {attempts})")
                } else {
                    String::new()
                };
                let log_line = LogLine::new(
                    LogSource::Stdout,
                    format!("Executing script: {script}{attempt_note}"),
                );
                self.tx_send(JobStatus::Running, log_line).await?;

                let outcome = self
                    .exec_script(
                        &container,
                        &job_workdir,
                        script,
                        &env_vars,
                        time_limit,
                        cancel_rx,
                    )
                    .await;

                let failure = match &outcome {
                    Ok(ExecOutcome::Exited(code)) if *code != 0 => {
                        format!("exited with code {code}")
                    }
                    Ok(ExecOutcome::TimedOut) => {
                        // The script is still running inside it, so the container goes.
                        self.discard_container(&container).await;
                        container_registry.remove(&key);
                        container_id = None;
                        format!("timed out after {timeout_text}")
                    }
                    _ => break outcome,
                };
                if attempt == attempts {
                    break outcome;
                }

                let wait = retry_backoff(attempt);
                let log_line = LogLine::new(
                    LogSource::Stderr,
                    format!(
                        "Script {script} {failure} on attempt {attempt} of {attempts}; retrying in {}s",
                        wait.as_secs()
                    ),
                );
                self.tx_send(JobStatus::Running, log_line).await?;
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = cancel_rx.recv() => break Ok(ExecOutcome::Cancelled),
                }
                attempt += 1;
            };

            let after = if attempt > 1 {
                format!(" after {attempt} attempts")
            } else {
                String::new()
            };
            let failure = match outcome {
                Ok(ExecOutcome::Exited(0)) => {
                    let log_line = LogLine::new(
                        LogSource::Stdout,
                        format!("Script {script} completed successfully"),
                    );
                    self.tx_send(JobStatus::Completed, log_line).await?;
                    continue;
                }
                Ok(ExecOutcome::Exited(code)) => {
                    format!("Script {script} failed with exit code {code}{after}")
                }
                Ok(ExecOutcome::TimedOut) => {
                    format!("Script {script} timed out after {timeout_text}{after}")
                }
                Ok(ExecOutcome::Cancelled) => format!("Script {script} cancelled"),
                Err(e) => format!("Error: {e}"),
            };
            let log_line = LogLine::new(LogSource::Stderr, failure);
            self.tx_send(JobStatus::Failed, log_line).await?;
            all_scripts_succeeded = false;
            break;
        }

        // Collect output files if all scripts succeeded
        if all_scripts_succeeded
            && !config.outputs.is_empty()
            && let Some(container_id) = &container_id
        {
            let log_line =
                LogLine::new(LogSource::Stdout, "Collecting output files...".to_string());
            self.tx_send(JobStatus::Running, log_line).await?;

            match self
                .collect_output_files(container_id, &job_workdir, &config.outputs, cancel_rx)
                .await
            {
                Ok(file_count) => {
                    let log_line = LogLine::new(
                        LogSource::Stdout,
                        format!("Collected {file_count} output file(s) to outputs/ folder"),
                    );
                    self.tx_send(JobStatus::Completed, log_line).await?;
                }
                Err(e) => {
                    let log_line = LogLine::new(
                        LogSource::Stderr,
                        format!("Warning: Failed to collect output files: {e}"),
                    );
                    self.tx_send(JobStatus::Running, log_line).await?;
                }
            }
        }

        // Return container ID for cleanup later, or error if scripts failed
        // A live container is already registered, so cleanup finds it either way.
        match container_id {
            Some(container_id) if all_scripts_succeeded => {
                let log_line = LogLine::new(
                    LogSource::Stdout,
                    format!(
                        "Job completed, container {container_id} will be cleaned up after workflow finishes"
                    ),
                );
                self.tx_send(JobStatus::Completed, log_line).await?;
                Ok(container_id)
            }
            _ => Err(DockerError::ScriptExecutionFailed {
                script: "job scripts".to_string(),
                exit_code: 1,
            }),
        }
    }

    /// Returns the container registered under `key`, or creates, starts and registers one
    /// with the job's resources.
    async fn reuse_or_create_container(
        &self,
        image_name: &str,
        (key, resources): (&str, Option<&Resources>),
        workflow_folder: &Path,
        container_registry: &mut HashMap<String, String>,
    ) -> Result<String, DockerError> {
        let work_dir = "/workspace";

        // Check if we already have a container for this image and resources
        let container_id = if let Some(existing_id) = container_registry.get(key) {
            let log_line = LogLine::new(
                LogSource::Stdout,
                format!("Reusing existing container {existing_id} for image {image_name}"),
            );
            self.tx_send(JobStatus::Running, log_line).await?;
            existing_id.clone()
        } else {
            // Create new container
            let log_line = LogLine::new(
                LogSource::Stdout,
                format!("Creating container with image: {image_name}"),
            );
            self.tx_send(JobStatus::CreatingContainer, log_line).await?;

            // `auto` passes the GPU when the image needs one and the host has it.
            let gpu_mode = resources.and_then(|r| r.gpu).unwrap_or_default();
            let image_gpu = if gpu_mode == GpuMode::Auto {
                self.detect_image_gpu(image_name).await
            } else {
                GpuRuntime::None
            };
            let use_gpu = match gpu_mode {
                GpuMode::Auto => image_gpu != GpuRuntime::None && self.host_gpu != GpuRuntime::None,
                GpuMode::Required => true,
                GpuMode::None => false,
            };
            // The precheck refuses this before the first job; reaching it is a bug.
            if use_gpu && self.host_gpu == GpuRuntime::None {
                return Err(DockerError::ContainerCreateFailed(
                    "gpu = \"required\" but the host has no GPU runtime".to_string(),
                ));
            }

            let mut host_config = if use_gpu && self.host_gpu == GpuRuntime::Nvidia {
                let log_line = LogLine::new(
                    LogSource::Stdout,
                    if gpu_mode == GpuMode::Required {
                        "gpu = \"required\": NVIDIA runtime on host — enabling GPU passthrough"
                            .to_string()
                    } else {
                        "GPU auto-detected: NVIDIA runtime on host, CUDA image — enabling GPU passthrough".to_string()
                    },
                );
                self.tx_send(JobStatus::CreatingContainer, log_line).await?;

                bollard::models::HostConfig {
                    extra_hosts: Some(vec!["host.docker.internal:host-gateway".into()]),
                    device_requests: Some(vec![bollard::models::DeviceRequest {
                        driver: Some("".into()),
                        count: Some(-1),
                        device_ids: None,
                        capabilities: Some(vec![vec!["gpu".into()]]),
                        options: Some(HashMap::new()),
                    }]),
                    ..Default::default()
                }
            } else if use_gpu && self.host_gpu == GpuRuntime::Rocm {
                let log_line = LogLine::new(
                    LogSource::Stdout,
                    if gpu_mode == GpuMode::Required {
                        "gpu = \"required\": AMD/ROCm runtime on host — enabling GPU passthrough"
                            .to_string()
                    } else {
                        "GPU auto-detected: AMD/ROCm runtime on host, ROCm image — enabling GPU passthrough".to_string()
                    },
                );
                self.tx_send(JobStatus::CreatingContainer, log_line).await?;

                bollard::models::HostConfig {
                    extra_hosts: Some(vec!["host.docker.internal:host-gateway".into()]),
                    devices: Some(vec![
                        bollard::models::DeviceMapping {
                            path_on_host: Some("/dev/kfd".to_string()),
                            path_in_container: Some("/dev/kfd".to_string()),
                            cgroup_permissions: Some("rw".to_string()),
                        },
                        bollard::models::DeviceMapping {
                            path_on_host: Some("/dev/dri".to_string()),
                            path_in_container: Some("/dev/dri".to_string()),
                            cgroup_permissions: Some("rw".to_string()),
                        },
                    ]),
                    ..Default::default()
                }
            } else {
                if image_gpu != GpuRuntime::None {
                    let log_line = LogLine::new(
                        LogSource::Stdout,
                        format!(
                            "Image is GPU-capable ({image_gpu:?}) but host has no matching GPU runtime — running on CPU"
                        ),
                    );
                    self.tx_send(JobStatus::CreatingContainer, log_line).await?;
                }

                bollard::models::HostConfig {
                    extra_hosts: Some(vec!["host.docker.internal:host-gateway".into()]),
                    ..Default::default()
                }
            };
            let workflow_folder_str = workflow_folder.to_str().unwrap();
            let volume_binds = vec![
                format!("{workflow_folder_str}:{work_dir}"),
                "/tmp:/tmp".to_string(),
            ];
            host_config.binds = Some(volume_binds);

            // Swap equal to memory: no swap on top of the limit.
            if let Some(resources) = resources {
                host_config.nano_cpus = resources.cpus.map(nano_cpus);
                if let Some(memory) = &resources.memory {
                    host_config.memory = Some(memory.bytes() as i64);
                    host_config.memory_swap = Some(memory.bytes() as i64);
                }
            }

            // Run container as host user to avoid permission issues on bind mounts
            #[cfg(unix)]
            let user = {
                use std::os::unix::fs::MetadataExt;
                let meta = std::fs::metadata(workflow_folder).ok();
                meta.map(|m| format!("{}:{}", m.uid(), m.gid()))
            };
            #[cfg(not(unix))]
            let user: Option<String> = None;

            let container_config = Config {
                image: Some(image_name.to_string()),
                tty: Some(true),
                attach_stdout: Some(true),
                attach_stderr: Some(true),
                host_config: Some(host_config),
                working_dir: Some(work_dir.to_string()),
                user,
                // Keep container alive with a long-running command
                // This allows multiple execs without the container exiting
                cmd: Some(vec![
                    "tail".to_string(),
                    "-f".to_string(),
                    "/dev/null".to_string(),
                ]),
                ..Default::default()
            };

            let container = self
                .client
                .create_container::<String, String>(None, container_config)
                .await
                .map_err(|e| DockerError::ContainerCreateFailed(e.to_string()))?;
            let log_line = LogLine::new(
                LogSource::Stdout,
                format!(
                    "Container created: {}, binding {workflow_folder_str} to {work_dir}",
                    container.id
                ),
            );
            self.tx_send(JobStatus::CreatingContainer, log_line).await?;

            for warning in &container.warnings {
                let log_line =
                    LogLine::new(LogSource::Stderr, format!("Docker warning: {warning}"));
                self.tx_send(JobStatus::CreatingContainer, log_line).await?;
            }
            if let Some(resources) = resources {
                self.check_limits(&container.id, resources).await?;
            }

            // Start container
            self.client
                .start_container::<String>(&container.id, None)
                .await
                .map_err(|e| DockerError::ContainerStartFailed(e.to_string()))?;

            let log_line = LogLine::new(
                LogSource::Stdout,
                format!("Waiting for Container {} running ... ", container.id),
            );
            self.tx_send(JobStatus::CreatingContainer, log_line).await?;

            // Wait for container to be running (timeout: 30 seconds)
            self.wait_for_container_running(&container.id, 30).await?;

            let log_line = LogLine::new(
                LogSource::Stdout,
                format!("Now container {} is running ... ", container.id),
            );
            self.tx_send(
                JobStatus::ContainerRunning(container.id.to_string()),
                log_line,
            )
            .await?;

            let log_line =
                LogLine::new(LogSource::Stdout, "Container started and ready".to_string());
            self.tx_send(JobStatus::Running, log_line).await?;

            // Register the new container in the registry
            container_registry.insert(key.to_string(), container.id.clone());
            container.id
        };
        Ok(container_id)
    }

    /// Fails the job, and removes the new container, when Docker dropped a
    /// declared limit: a job must not run claiming a guarantee it does not have.
    async fn check_limits(
        &self,
        container_id: &str,
        resources: &Resources,
    ) -> Result<(), DockerError> {
        let inspected = self.client.inspect_container(container_id, None).await?;
        match limits_took(resources, &inspected.host_config.unwrap_or_default()) {
            Ok(None) => Ok(()),
            Ok(Some(note)) => {
                let log_line = LogLine::new(LogSource::Stderr, format!("Warning: {note}"));
                self.tx_send(JobStatus::CreatingContainer, log_line).await
            }
            Err(e) => {
                self.discard_container(container_id).await;
                let log_line = LogLine::new(LogSource::Stderr, e.clone());
                self.tx_send(JobStatus::Failed, log_line).await?;
                Err(DockerError::ContainerCreateFailed(e))
            }
        }
    }

    /// Whether the host has a GPU runtime silva can pass through.
    pub fn host_has_gpu(&self) -> bool {
        self.host_gpu != GpuRuntime::None
    }

    /// Force-removes a container: the only way to stop an exec Docker can't kill.
    async fn discard_container(&self, container_id: &str) {
        let options = RemoveContainerOptions {
            force: true,
            ..Default::default()
        };
        let log_line = match self
            .client
            .remove_container(container_id, Some(options))
            .await
        {
            Ok(_) => LogLine::new(
                LogSource::Stdout,
                format!("Removed container {container_id}"),
            ),
            Err(e) => LogLine::new(
                LogSource::Stderr,
                format!("Failed to remove container {container_id}: {e}"),
            ),
        };
        let _ = self.tx_send(JobStatus::Running, log_line).await;
    }

    /// Cleans up (stops and removes) multiple containers.
    ///
    /// # Arguments
    ///
    /// * `container_ids` - List of container IDs to clean up
    ///
    /// # Behavior
    ///
    /// - Stops each container
    /// - Removes each container with force option
    /// - Logs cleanup progress
    /// - Continues even if some containers fail to stop/remove
    pub async fn cleanup_containers(&self, container_ids: &[String]) {
        if container_ids.is_empty() {
            return;
        }

        let log_line = LogLine::new(
            LogSource::Stdout,
            format!("Cleaning up {} container(s)...", container_ids.len()),
        );
        let _ = self.tx_send(JobStatus::Completed, log_line).await;

        for container_id in container_ids {
            // Stop container
            match self.client.stop_container(container_id, None).await {
                Ok(_) => {
                    let log_line = LogLine::new(
                        LogSource::Stdout,
                        format!("Stopped container {container_id}"),
                    );
                    let _ = self.tx_send(JobStatus::Completed, log_line).await;
                }
                Err(e) => {
                    let log_line = LogLine::new(
                        LogSource::Stderr,
                        format!("Failed to stop container {container_id}: {e}"),
                    );
                    let _ = self.tx_send(JobStatus::Completed, log_line).await;
                }
            }

            // Remove container
            let remove_options = RemoveContainerOptions {
                force: true,
                ..Default::default()
            };
            match self
                .client
                .remove_container(container_id, Some(remove_options))
                .await
            {
                Ok(_) => {
                    let log_line = LogLine::new(
                        LogSource::Stdout,
                        format!("Removed container {container_id}"),
                    );
                    let _ = self.tx_send(JobStatus::Completed, log_line).await;
                }
                Err(e) => {
                    let log_line = LogLine::new(
                        LogSource::Stderr,
                        format!("Failed to remove container {container_id}: {e}"),
                    );
                    let _ = self.tx_send(JobStatus::Completed, log_line).await;
                }
            }
        }

        let log_line = LogLine::new(LogSource::Stdout, "All containers cleaned up".to_string());
        let _ = self.tx_send(JobStatus::Completed, log_line).await;
    }

    /// Executes a script inside a running container.
    async fn exec_script(
        &self,
        container_id: &str,
        job_work_dir: &str,
        script: &str,
        env_vars: &[String],
        time_limit: Option<Duration>,
        cancel_rx: &mut mpsc::Receiver<()>,
    ) -> Result<ExecOutcome, DockerError> {
        // Convert relative script path to absolute path for reliable execution
        let script_path = if let Some(stripped) = script.strip_prefix("./") {
            format!("{job_work_dir}/{stripped}")
        } else if script.starts_with('/') {
            // Already absolute
            script.to_string()
        } else {
            // Relative without "./" prefix
            format!("{job_work_dir}/{script}")
        };

        // Strip Windows CRLF line endings to ensure compatibility when scripts are created on Windows
        // but executed in Linux containers. Uses sed to remove \r characters before piping to bash.
        let script_cmd = format!("sed 's/\\r$//' '{script_path}' | /bin/bash -s");

        let exec_config = CreateExecOptions {
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            cmd: Some(vec!["/bin/bash", "-c", &script_cmd]),
            working_dir: Some(job_work_dir),
            env: if env_vars.is_empty() {
                None
            } else {
                Some(env_vars.iter().map(|s| s.as_str()).collect())
            },
            ..Default::default()
        };

        let exec = self.client.create_exec(container_id, exec_config).await?;
        let log_line = LogLine::new(
            LogSource::Stdout,
            format!(
                "Docker exec {} with container {container_id} created",
                exec.id
            ),
        );
        self.tx_send(JobStatus::Running, log_line).await?;

        let deadline = async {
            match time_limit {
                Some(limit) => tokio::time::sleep(limit).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(deadline);

        match self.client.start_exec(&exec.id, None).await? {
            StartExecResults::Attached { mut output, .. } => {
                loop {
                    tokio::select! {
                        result = output.next() => {
                            match result {
                                Some(Ok(LogOutput::StdOut { message })) => {
                                    let content = String::from_utf8_lossy(&message)
                                        .trim_end_matches("\n").to_string();
                                    let log_line = LogLine::new(LogSource::Stdout, content);
                                    self.tx_send(JobStatus::Running, log_line).await?;
                                }
                                Some(Ok(LogOutput::StdErr { message })) => {
                                    let content = String::from_utf8_lossy(&message)
                                        .trim_end_matches("\n").to_string();
                                    let log_line = LogLine::new(LogSource::Stderr, content);
                                    self.tx_send(JobStatus::Running, log_line).await?;
                                }
                                Some(Err(e)) => {
                                    return Err(DockerError::LogStreamError(e.to_string()));
                                }
                                None => {
                                    // stream ended
                                    break;
                                }
                                _ => {}
                            }
                        }
                        _ = cancel_rx.recv() => return Ok(ExecOutcome::Cancelled),
                        _ = &mut deadline => return Ok(ExecOutcome::TimedOut),
                    }
                }
            }
            StartExecResults::Detached => {
                return Err(DockerError::LogStreamError(
                    "Exec started in detached mode".to_string(),
                ));
            }
        }

        // Get exit code
        let inspect = self.client.inspect_exec(&exec.id).await?;
        let exit_code = inspect.exit_code.unwrap_or(1);

        Ok(ExecOutcome::Exited(exit_code))
    }

    /// Collects output files from the container based on glob patterns.
    ///
    /// Creates an outputs/ directory in the job folder and copies matching files.
    /// Since the job folder is bind-mounted, files will automatically appear on the host.
    ///
    /// # Arguments
    ///
    /// * `container_id` - The running container ID
    /// * `job_work_dir` - Working directory inside the container (e.g., "/workspace/job1")
    /// * `output_patterns` - List of glob patterns to match files (e.g., ["*.csv", "results/*.json"])
    /// * `cancel_rx` - Channel receiver for cancellation signals
    ///
    /// # Returns
    ///
    /// * `Ok(usize)` - Number of files collected
    /// * `Err(DockerError)` - Collection error
    async fn collect_output_files(
        &self,
        container_id: &str,
        job_work_dir: &str,
        output_patterns: &[String],
        cancel_rx: &mut mpsc::Receiver<()>,
    ) -> Result<usize, DockerError> {
        // Build a bash script that creates outputs/ dir and copies matching files
        // Note: We don't use 'set -e' to make it more forgiving when patterns don't match
        let mut script = String::from("mkdir -p outputs\n");
        script.push_str("file_count=0\n");
        script.push_str("echo 'Collecting output files...'\n");

        for pattern in output_patterns {
            // Use shopt -s nullglob to handle cases where pattern doesn't match anything
            script.push_str("shopt -s nullglob\n");
            script.push_str(&format!("matched_files=({pattern})\n"));
            script.push_str("shopt -u nullglob\n");
            script.push_str("if [ ${#matched_files[@]} -eq 0 ]; then\n");
            script.push_str(&format!(
                "  echo 'Pattern \"{pattern}\" matched no files'\n"
            ));
            script.push_str("else\n");
            script.push_str("  for file in \"${matched_files[@]}\"; do\n");
            script.push_str("    if [ -f \"$file\" ]; then\n");
            script.push_str("      if cp -v \"$file\" outputs/ 2>&1; then\n");
            script.push_str("        file_count=$((file_count + 1))\n");
            script.push_str("      else\n");
            script.push_str("        echo \"Warning: Failed to copy file: $file\"\n");
            script.push_str("      fi\n");
            script.push_str("    elif [ -d \"$file\" ]; then\n");
            script.push_str("      if cp -rv \"$file\" outputs/ 2>&1; then\n");
            script.push_str("        file_count=$((file_count + 1))\n");
            script.push_str("      else\n");
            script.push_str("        echo \"Warning: Failed to copy directory: $file\"\n");
            script.push_str("      fi\n");
            script.push_str("    fi\n");
            script.push_str("  done\n");
            script.push_str("fi\n");
        }

        script.push_str("echo \"Total files collected: $file_count\"\n");
        script.push_str("exit 0\n");

        let exec_config = CreateExecOptions {
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            cmd: Some(vec!["/bin/bash", "-c", &script]),
            working_dir: Some(job_work_dir),
            ..Default::default()
        };

        let exec = self.client.create_exec(container_id, exec_config).await?;

        let mut file_count = 0;
        let mut last_line = String::new();
        match self.client.start_exec(&exec.id, None).await? {
            StartExecResults::Attached { mut output, .. } => {
                loop {
                    tokio::select! {
                        result = output.next() => {
                            match result {
                                Some(Ok(LogOutput::StdOut { message })) => {
                                    let content = String::from_utf8_lossy(&message)
                                        .trim_end_matches("\n").to_string();

                                    // Save the last line to parse file count at the end
                                    if !content.is_empty() {
                                        last_line = content.clone();
                                        let log_line = LogLine::new(LogSource::Stdout, content);
                                        self.tx_send(JobStatus::Running, log_line).await?;
                                    }
                                }
                                Some(Ok(LogOutput::StdErr { message })) => {
                                    let content = String::from_utf8_lossy(&message)
                                        .trim_end_matches("\n").to_string();
                                    if !content.is_empty() {
                                        let log_line = LogLine::new(LogSource::Stderr, content);
                                        self.tx_send(JobStatus::Running, log_line).await?;
                                    }
                                }
                                Some(Err(e)) => {
                                    return Err(DockerError::LogStreamError(e.to_string()));
                                }
                                None => {
                                    break;
                                }
                                _ => {}
                            }
                        }
                        _ = cancel_rx.recv() => {
                            break;
                        }
                    }
                }
            }
            StartExecResults::Detached => {
                return Err(DockerError::LogStreamError(
                    "Exec started in detached mode".to_string(),
                ));
            }
        }

        // Parse the file count from the last line
        if let Some(count) = last_line
            .rsplit_once(':')
            .and_then(|(_, num)| num.trim().parse().ok())
        {
            file_count = count;
        } else {
            let log_line = LogLine::new(
                LogSource::Stderr,
                format!("parse file count from -{last_line}- error"),
            );
            self.tx_send(JobStatus::Running, log_line).await?;
        }

        // Get exit code to ensure the script ran successfully
        let inspect = self.client.inspect_exec(&exec.id).await?;
        let exit_code = inspect.exit_code.unwrap_or(1);

        if exit_code != 0 {
            return Err(DockerError::ScriptExecutionFailed {
                script: "output_collection".to_string(),
                exit_code,
            });
        }

        Ok(file_count)
    }

    /// Creates a tar archive from a directory for Docker build context.
    fn create_tar_archive(&self, path: &Path) -> Result<Vec<u8>, DockerError> {
        let mut tar = tar::Builder::new(Vec::new());
        tar.append_dir_all(".", path)?;
        let data = tar
            .into_inner()
            .map_err(|e| DockerError::IoError(std::io::Error::other(e)))?;
        Ok(data)
    }

    /// Waits for a container to reach running state.
    ///
    /// # Arguments
    ///
    /// * `container_id` - The container ID to monitor
    /// * `timeout_secs` - Maximum seconds to wait for the container to start
    ///
    /// # Returns
    ///
    /// * `Ok(())` - Container is running
    /// * `Err(DockerError)` - Container failed to start or timeout reached
    async fn wait_for_container_running(
        &self,
        container_id: &str,
        timeout_secs: u64,
    ) -> Result<(), DockerError> {
        use tokio::time::{Duration, sleep};

        let start = std::time::Instant::now();
        let timeout = Duration::from_secs(timeout_secs);

        loop {
            let inspect = self.client.inspect_container(container_id, None).await?;

            if let Some(state) = inspect.state {
                if state.running == Some(true) {
                    return Ok(());
                }
                if state.dead == Some(true) || state.oom_killed == Some(true) {
                    return Err(DockerError::ContainerStartFailed(
                        "Container died during startup".to_string(),
                    ));
                }
            }

            if start.elapsed() > timeout {
                return Err(DockerError::ContainerStartFailed(format!(
                    "Container did not start within {timeout_secs} seconds",
                )));
            }

            sleep(Duration::from_millis(100)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metas(workflow_toml: &str, job_toml: &str) -> (WorkflowMeta, JobMeta) {
        let job =
            format!("name = \"j\"\ndescription = \"d\"\n[container]\nimage = \"i\"\n{job_toml}");
        (
            toml::from_str(&format!(
                "name = \"w\"\ndescription = \"d\"\n{workflow_toml}"
            ))
            .unwrap(),
            toml::from_str(&job).unwrap(),
        )
    }

    fn resources(toml_body: &str) -> Resources {
        toml::from_str(toml_body).unwrap()
    }

    #[test]
    fn a_job_without_resources_keys_the_registry_by_image_alone() {
        assert_eq!(registry_key("ubuntu", None), "ubuntu");
        assert_eq!(registry_key("ubuntu", Some(&resources(""))), "ubuntu");
        assert_eq!(
            registry_key("ubuntu", Some(&resources("gpu = \"auto\""))),
            "ubuntu"
        );
        assert_eq!(
            registry_key(
                "ubuntu",
                Some(&resources("cpus = 0.5\nmemory = \"1g\"\ngpu = \"none\""))
            ),
            "ubuntu#cpus=0.5,memory=1073741824,gpu=none"
        );
        // The same limit spelt two ways shares a container.
        assert_eq!(
            registry_key("ubuntu", Some(&resources("memory = \"1024m\""))),
            registry_key("ubuntu", Some(&resources("memory = \"1g\"")))
        );
    }

    fn host_config(nano: i64, memory: i64, swap: i64) -> bollard::models::HostConfig {
        bollard::models::HostConfig {
            nano_cpus: Some(nano),
            memory: Some(memory),
            memory_swap: Some(swap),
            ..Default::default()
        }
    }

    #[test]
    fn a_dropped_cpu_or_memory_limit_fails_and_a_dropped_swap_cap_is_a_note() {
        let asked = resources("cpus = 0.5\nmemory = \"64m\"");
        let mib64 = 64 << 20;
        assert_eq!(
            limits_took(&asked, &host_config(500_000_000, mib64, mib64)),
            Ok(None)
        );

        let err = limits_took(&asked, &host_config(0, mib64, mib64)).unwrap_err();
        assert!(err.contains("cpus = 0.5 was not applied"), "{err}");
        let err = limits_took(&asked, &host_config(500_000_000, 0, 0)).unwrap_err();
        assert!(err.contains("memory = \"64m\" was not applied"), "{err}");

        let note = limits_took(&asked, &host_config(500_000_000, mib64, -1)).unwrap();
        assert!(note.is_some_and(|n| n.contains("does not cap swap")));
        assert_eq!(
            limits_took(&resources("gpu = \"none\""), &Default::default()),
            Ok(None)
        );
    }

    #[test]
    fn retry_backoff_starts_at_ten_seconds_and_doubles() {
        let waits: Vec<u64> = (1..=4).map(|a| retry_backoff(a).as_secs()).collect();
        assert_eq!(waits, vec![10, 20, 40, 80]);
    }

    fn param(name: &str, default: &str) -> String {
        format!("[params.{name}]\ntype = \"string\"\ndefault = \"{default}\"\nhint = \"h\"\n")
    }

    #[test]
    fn every_declared_param_resolves_even_from_a_partial_params_json() {
        let (workflow, job) = metas(
            &(param("greeting", "Hello") + &param("name", "you")),
            &(param("suffix", "!") + &param("mode", "fast")),
        );
        let global = HashMap::from([("name".to_string(), serde_json::json!("Ada"))]);
        let local = HashMap::from([
            ("mode".to_string(), serde_json::json!("slow")),
            ("extra".to_string(), serde_json::json!(1)),
        ]);

        let resolved = resolve_params(&workflow, &global, &job, &local);
        assert_eq!(resolved["greeting"], "Hello", "workflow default");
        assert_eq!(resolved["name"], "Ada", "global_params.json");
        assert_eq!(resolved["suffix"], "!", "job default");
        assert_eq!(resolved["mode"], "slow", "params.json");
        assert_eq!(resolved["extra"], 1, "undeclared keys pass through");
        assert_eq!(resolved.len(), 5);
    }

    #[test]
    fn a_job_declaration_shadows_the_global_value() {
        // workflow-029: 05_prodigy_score redeclares receptor_chain as "B" on purpose.
        let (workflow, job) = metas(&param("receptor_chain", "A"), &param("receptor_chain", "B"));
        let global = HashMap::from([("receptor_chain".to_string(), serde_json::json!("C"))]);

        let resolved = resolve_params(&workflow, &global, &job, &HashMap::new());
        assert_eq!(resolved["receptor_chain"], "B");

        let local = HashMap::from([("receptor_chain".to_string(), serde_json::json!("D"))]);
        assert_eq!(
            resolve_params(&workflow, &global, &job, &local)["receptor_chain"],
            "D"
        );
    }

    #[test]
    fn test_stream_error_message_recovers_the_discarded_string() {
        // bollard declares this variant as #[error("Docker stream error")], so
        // to_string() drops the only useful part.
        let err = bollard::errors::Error::DockerStreamError {
            error: "  The command '/bin/sh -c false' returned a non-zero code: 1\n".to_string(),
        };
        assert_eq!(err.to_string(), "Docker stream error");
        assert_eq!(
            stream_error_message(&err),
            "The command '/bin/sh -c false' returned a non-zero code: 1"
        );
    }

    #[test]
    fn test_pull_and_build_failures_are_labelled_differently() {
        // Both pull error paths used to construct ImageBuildFailed, so a failed
        // pull told the user the build failed. Harmless while nothing ever built
        // an image; actively misleading since 0.5.14, which made builds real.
        assert_eq!(
            DockerError::ImagePullFailed("pull access denied".to_string()).to_string(),
            "Image pull failed: pull access denied"
        );
        assert_eq!(
            DockerError::ImageBuildFailed("returned a non-zero code: 3".to_string()).to_string(),
            "Image build failed: returned a non-zero code: 3"
        );
    }

    #[test]
    fn test_stream_error_message_passes_other_variants_through() {
        let err = bollard::errors::Error::RequestTimeoutError;
        assert_eq!(stream_error_message(&err), err.to_string());
    }

    #[test]
    fn test_docker_executor_creation() {
        // This test will fail if Docker is not available
        let (tx, _rx) = mpsc::channel::<(usize, JobStatus, LogLine)>(32);
        let result = DockerExecutor::new(tx);
        // We don't assert success here as Docker may not be available in test environment
        match result {
            Ok(_) => println!("Docker connection successful"),
            Err(e) => println!("Docker connection failed (expected in CI): {e}"),
        }
    }

    #[tokio::test]
    async fn test_pull_image_uses_local_image() {
        // Test that pull_image uses local image when it already exists
        let (tx, mut rx) = mpsc::channel::<(usize, JobStatus, LogLine)>(32);
        let executor = match DockerExecutor::new(tx) {
            Ok(e) => e,
            Err(e) => {
                println!("Docker connection failed (expected in CI): {e}");
                return;
            }
        };

        // Use hello-world image which is small and commonly available
        let test_image = "hello-world:latest";

        // First pull to ensure image exists locally
        if let Err(e) = executor.pull_image(test_image).await {
            println!("Initial pull failed (may be network issue): {e}");
            return;
        }

        // Drain any messages from the first pull
        while rx.try_recv().is_ok() {}

        // Second pull should detect local image
        let result = executor.pull_image(test_image).await;
        assert!(result.is_ok(), "pull_image should succeed for local image");

        // Check that we received the "already exists locally" message
        let mut found_local_message = false;
        while let Ok((_idx, _status, log_line)) = rx.try_recv() {
            if log_line.content.contains("already exists locally") {
                found_local_message = true;
                break;
            }
        }
        assert!(
            found_local_message,
            "Expected 'already exists locally' message for cached image"
        );
    }
}
