use std::path::PathBuf;
use std::{error::Error, io};

use clap::{Parser, Subcommand, ValueEnum};
use crossterm::{
    event::{DisableMouseCapture, EnableMouseCapture},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use silva::run_app;

/// Silva - Terminal UI for managing Docker-based data workflows
#[derive(Parser, Debug)]
#[command(name = "silva")]
#[command(version, about, long_about = None)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Path to a workflow folder to run directly (headless mode)
    ///
    /// Deprecated: use `silva run <WORKFLOW_PATH>` instead. If neither this nor
    /// a subcommand is given, the TUI application starts.
    #[arg(value_name = "WORKFLOW_PATH")]
    workflow_path: Option<PathBuf>,

    /// Emit the run as newline-delimited JSON events instead of human output
    ///
    /// Headless mode only. Every line on stdout is one JSON object: workflow
    /// start and end, each job's state changes, and every log line attributed
    /// to the job and stream that produced it.
    #[arg(long)]
    json: bool,

    /// Set an environment variable in every job's container (headless mode only)
    ///
    /// Repeatable, format KEY=VALUE (e.g. `-e RUN_MODE=use_gpu`). Injected as-is,
    /// unprefixed, into every job's container exec environment for this run —
    /// independent of workflow.toml's `env_passthrough` allowlist.
    #[arg(short = 'e', long = "env", value_name = "KEY=VALUE")]
    env: Vec<String>,

    /// Never check for or install a new version
    ///
    /// Updating is otherwise automatic and needs no confirmation: it is verified
    /// against the release checksum, applies only within a patch series, and
    /// takes effect on the next start rather than the current one.
    /// `SILVA_UPDATE=off|notify|auto` sets the same thing per environment, and
    /// `SILVA_NO_UPDATE_CHECK`, `NO_UPDATE` or `CI` also switch it off — with no
    /// outbound request at all.
    #[arg(long, global = true)]
    no_update: bool,

    /// Restore the binary that the last automatic update replaced
    ///
    /// Updates keep the outgoing binary alongside the new one, so a release that
    /// misbehaves can be undone without a network round trip. Acts immediately
    /// and exits.
    #[arg(long)]
    rollback: bool,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run a workflow folder headlessly (no TUI)
    Run {
        /// Path to the workflow folder
        #[arg(value_name = "WORKFLOW_PATH")]
        path: PathBuf,

        /// Emit the run as newline-delimited JSON events instead of human output
        ///
        /// Every line on stdout is one JSON object: workflow start and end, each
        /// job's state changes, silva's own diagnostics, and every log line
        /// attributed to the job and stream that produced it.
        #[arg(long)]
        json: bool,

        /// Set an environment variable in every job's container
        ///
        /// Repeatable, format KEY=VALUE (e.g. `-e RUN_MODE=use_gpu`). Injected as-is,
        /// unprefixed, into every job's container exec environment for this run —
        /// independent of workflow.toml's `env_passthrough` allowlist.
        #[arg(short = 'e', long = "env", value_name = "KEY=VALUE")]
        env: Vec<String>,

        /// On a host with no GPU runtime, skip jobs that declare
        /// gpu = "required" instead of refusing the run
        ///
        /// The jobs that depend on a skipped job are skipped too, and the rest
        /// run. Each skip is reported with a reason, and the run ends as
        /// completed with skips, never as a full pass.
        #[arg(long)]
        skip_gpu_if_unavailable: bool,
    },

    /// Check a workflow folder without running it
    ///
    /// Parses workflow.toml and every job.toml, checks the dependency graph and
    /// parameter files, and applies the same conventions a headless run applies.
    /// Needs no Docker and starts no containers.
    Validate {
        /// Path to the workflow folder
        #[arg(value_name = "WORKFLOW_PATH")]
        path: PathBuf,

        /// Emit the report as JSON
        #[arg(long)]
        json: bool,
    },

    /// Print the content hash of a workflow folder, without running it
    ///
    /// The same hash `silva run --json` reports, so a tool holding a
    /// workflow's files can check that a run report belongs to exactly those
    /// files. Sample inputs (`input_files/`), `cwl/` and the files git, macOS
    /// and Windows add (the top-level `.git`, `.DS_Store`, `Thumbs.db`) are
    /// left out, and
    /// every other file must be text; doc/format.md has the exact rule. Needs
    /// no Docker.
    Hash {
        /// Path to the workflow folder
        #[arg(value_name = "WORKFLOW_PATH")]
        path: PathBuf,

        /// Emit the hash and every file it covers as JSON
        #[arg(long)]
        json: bool,
    },

    /// Print the JSON Schema for workflow.toml or job.toml
    ///
    /// Generated from the same structs silva parses with, so it never drifts
    /// from what silva accepts. Describes structure only: the graph, file and
    /// parameter checks are `silva validate`'s.
    Schema {
        /// Which file's schema to print
        #[arg(value_enum)]
        kind: SchemaKind,
    },

    /// Write a workflow folder in another workflow language
    ///
    /// The export runs with that language's tools instead of silva. Whatever
    /// the target can't express is refused or reported as a warning. Needs no
    /// Docker.
    #[command(group = clap::ArgGroup::new("format").required(true).args(["cwl", "wdl"]))]
    Export {
        /// Path to the workflow folder
        #[arg(value_name = "WORKFLOW_PATH")]
        path: PathBuf,

        /// Write CWL v1.2: workflow.cwl plus one tool per job
        #[arg(long)]
        cwl: bool,

        /// Write WDL 1.2: workflow.wdl plus inputs.json
        #[arg(long)]
        wdl: bool,

        /// Output folder [default: WORKFLOW_PATH/cwl or WORKFLOW_PATH/wdl]
        #[arg(short = 'o', long = "out", value_name = "DIR")]
        out: Option<PathBuf>,

        /// Write into an output folder that already has files
        #[arg(long)]
        force: bool,
    },
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum SchemaKind {
    /// .chiral/workflow.toml
    Workflow,
    /// .chiral/job.toml
    Job,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();

    // Rolling back is a local file operation and the reason for it is usually
    // that this version misbehaves, so it runs before anything else does.
    if args.rollback {
        match silva::update::rollback() {
            Ok(message) => {
                println!("{message}");
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }

    // Validation is a local, offline check: no update probe, no network, no
    // Docker — so it stays usable in CI and inside another tool.
    if let Some(Command::Validate { path, json }) = args.command {
        let report = silva::validate::validate_workflow(&path);
        if json {
            println!("{}", report.to_json());
        } else if report.is_valid() {
            print!("{}", report.render());
        } else {
            eprint!("{}", report.render());
        }
        std::process::exit(if report.is_valid() { 0 } else { 1 });
    }

    // Offline for the same reason as validation.
    if let Some(Command::Hash { path, json }) = &args.command {
        match silva::content_hash::hash_workflow(path) {
            Ok(content) => {
                if *json {
                    println!("{}", content.to_json());
                } else {
                    println!("{}", content.hash);
                }
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("Cannot hash the workflow: {e}");
                std::process::exit(1);
            }
        }
    }

    // Offline for the same reason as validation.
    if let Some(Command::Schema { kind }) = args.command {
        print!(
            "{}",
            match kind {
                SchemaKind::Workflow => job_config::schema::workflow_schema(),
                SchemaKind::Job => job_config::schema::job_schema(),
            }
        );
        std::process::exit(0);
    }

    // Offline for the same reason as validation.
    if let Some(Command::Export {
        path,
        wdl,
        out,
        force,
        ..
    }) = &args.command
    {
        let exported = if *wdl {
            silva::export::export_wdl(path, out.as_deref(), *force)
        } else {
            silva::export::export_cwl(path, out.as_deref(), *force)
        };
        match exported {
            Ok((dir, warnings)) => {
                for warning in &warnings {
                    eprintln!("Warning: {warning}");
                }
                if *wdl {
                    println!("Wrote WDL to {}", dir.display());
                    println!(
                        "Run it with: miniwdl run {} -i {}",
                        dir.join("workflow.wdl").display(),
                        dir.join("inputs.json").display()
                    );
                } else {
                    println!("Wrote CWL to {}", dir.display());
                    println!(
                        "Run it with: cwltool {}",
                        dir.join("workflow.cwl").display()
                    );
                }
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("Export failed: {e}");
                std::process::exit(1);
            }
        }
    }

    // Whether this invocation wants machine-readable output, in either form:
    // `silva run <path> --json` or the deprecated `silva <path> --json`.
    let json = args.json || matches!(&args.command, Some(Command::Run { json: true, .. }));

    silva::events::set_json_mode(json);

    // An update installed by an earlier invocation becomes the running version
    // here, so this is where it is worth saying so. Reading a small cache file
    // is all it costs, and it means an automatic update is never silent.
    silva::update::announce_completed_update();

    // Updating runs alongside the work and takes effect on the next start, so it
    // is started before the work rather than gating it: nothing it does can
    // disturb the version already executing.
    let updater =
        silva::update::UpdateTask::spawn(silva::update::UpdateMode::resolve(args.no_update));

    // `silva run <path>` is the explicit form; a bare `silva <path>` is the
    // deprecated alias kept for existing scripts.
    let (workflow_path, env, skip_gpu_if_unavailable) = match args.command {
        Some(Command::Run {
            path,
            env,
            skip_gpu_if_unavailable,
            ..
        }) => (Some(path), env, skip_gpu_if_unavailable),
        Some(
            Command::Validate { .. }
            | Command::Hash { .. }
            | Command::Schema { .. }
            | Command::Export { .. },
        ) => {
            unreachable!("handled above")
        }
        None => {
            if args.workflow_path.is_some() {
                silva::events::warn_line(
                    "warning: `silva <WORKFLOW_PATH>` is deprecated, use `silva run <WORKFLOW_PATH>` instead"
                        .to_string(),
                );
            }
            (args.workflow_path, args.env, false)
        }
    };

    if let Some(workflow_path) = workflow_path {
        // Validate and parse -e/--env KEY=VALUE entries before running anything
        let cli_env_vars = match parse_cli_env_vars(&env) {
            Ok(vars) => vars,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        };

        // Headless mode: run workflow directly
        let output = if json {
            silva::events::OutputFormat::Json
        } else {
            silva::events::OutputFormat::Human
        };
        if let Err(e) = silva::headless::run_workflow(
            &workflow_path,
            &cli_env_vars,
            output,
            skip_gpu_if_unavailable,
        )
        .await
        {
            // In JSON mode the terminal workflow event already carries this,
            // and stdout must stay parseable.
            if !json {
                eprintln!("{e}");
            }
            // The run failed, which is what the caller needs to hear about;
            // an update still in flight is abandoned rather than waited for.
            std::process::exit(1);
        }
        updater.finish().await;
        Ok(())
    } else {
        // TUI mode: the badge comes from the last check rather than a fresh one,
        // so the first frame is not behind a network request.
        let result = run_tui(silva::update::cached_available_version()).await;
        updater.finish().await;
        result
    }
}

/// Validates `-e/--env` entries and returns them unchanged as `KEY=VALUE` strings.
///
/// Rejects entries missing a `=` or with an empty key, so malformed flags fail
/// before any container runs rather than producing a confusing env var later.
fn parse_cli_env_vars(entries: &[String]) -> Result<Vec<String>, String> {
    for entry in entries {
        match entry.split_once('=') {
            Some((key, _)) if !key.is_empty() => {}
            _ => {
                return Err(format!(
                    "Invalid -e/--env value '{entry}': expected KEY=VALUE"
                ));
            }
        }
    }
    Ok(entries.to_vec())
}

/// Runs the TUI application
async fn run_tui(update_available: Option<String>) -> Result<(), Box<dyn Error>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_app(&mut terminal, update_available).await;

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    if let Err(err) = res {
        println!("{err:?}");
    }

    Ok(())
}
