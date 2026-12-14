# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.7.1]

### Fixed

- `silva run`: SIGTERM now stops a run the way Ctrl-C does: the containers the run created are removed and the run reports itself as cancelled, instead of silva exiting at once and leaving the job's container running with its script still inside (#157)
  - SIGTERM is what `kill`, supervisors and parent processes send, so every run they stopped leaked a container
  - A second signal of either kind still hard-exits, now with `128 + signo`: 130 after Ctrl-C, 143 after SIGTERM
  - Unix only; Windows has no SIGTERM, and a run stopped there by `taskkill` still leaves its container behind
- `silva run`: a failed or cancelled run prints its error once, in its ending, instead of again after the working folder (#159)
  - The error handler in `main.rs` printed every error a second time in human mode; the run's own output now reports it in both modes, as `--json` already did, including an error from before the run started

## [0.7.0]

### Changed

- A workflow's `apps/<name>_<date>/` image is rebuilt when its folder changes (#154). Silva records a SHA-256 of the build context, the folder's files minus what `.dockerignore` excludes, on the image as the label `org.chiral.silva.app-hash`, and rebuilds when the image is missing, carries no label, or carries a different one. The log says which. An unchanged folder is still skipped, now logged as `Local app image up to date, skipping`. An image built by an older silva is rebuilt once. Two workflows that ship the same folder name with different contents still share one tag, so running them alternately rebuilds each time.

### Added

- `silva run --skip-gpu-if-unavailable` (#150) lets a workflow with a `gpu = "required"` job be test-run on a machine without a GPU. On a host with no GPU runtime, each such job is skipped, the jobs that depend on it are skipped too, and the rest run. Without the flag the run is refused as before. A run with any skip ends `completed_with_skips` rather than `completed`, and still exits `0`. Every skipped job, in its `job` event and in `results`, now has a stable `reasonCode` beside `reason`: `no-gpu`, `upstream-skipped`, `upstream-failed` (the skip after a failure), or `cancelled`.
- `silva hash <workflow>` (#149) prints a SHA-256 content hash of the workflow's files, so a tool holding them can check that a run report belongs to exactly those files and not to an earlier version. `silva hash --json` adds every file it covers, with its own hash and size. Needs no Docker.

  Sample inputs (`input_files/`) and the export folders `cwl/` and `wdl/` are left out, and so are the files git, macOS and Windows add on their own: the top-level `.git`, and `.DS_Store` and `Thumbs.db` files outside the run folders. The folders a run fills, `@complete/` and each top-level folder's `inputs/` and `outputs/`, are left out too but must hold no files, because a run would use them, so the hash fails rather than miss them. Every hashed file must be text (valid UTF-8, no NUL byte). Paths are `/`-separated on every platform and sorted by their UTF-8 bytes, and file bytes are hashed as they are, so CRLF line endings change the hash. A binary file, a symbolic link, or a job named `input_files`, `cwl`, `wdl`, `.git` or `@complete` fails the hash rather than being followed or skipped. `doc/format.md` gives the exact rule and a worked example.

  `silva run --json` reports the same hash as `contentHash` on its `started` and final `workflow` events, and its final event gains `results`: each job's `passed`, `failed` (with `error`) or `skipped` (with `reason`). A `--json` run refuses a workflow it can't hash, such as one with a binary file outside `input_files/`, `cwl/` and `wdl/`. A run without `--json` doesn't hash and is unchanged.

- `silva export --cwl <workflow>` (#123) writes the workflow as CWL v1.2, so cwltool, Toil or another CWL runner can run it: `workflow.cwl` plus one tool per job, as JSON, in `<workflow>/cwl/` or `-o <dir>`. Each tool runs a generated bash script that does what silva does around a job: stage `inputs/` from dependency outputs or `input_files/`, run `pre`, `run` and `post`, and collect `outputs`. So the data flow is the same, including an empty `inputs` copying everything and the first dependency winning a name. The CWL passes whole folders rather than typed files. `timeout` becomes `ToolTimeLimit`, `[resources]` becomes `ResourceRequirement`, and `gpu = "required"` becomes cwltool's CUDA hint. `retry`, which CWL can't express, is dropped with a warning, as are `env_passthrough` and local `apps/` images, which export with instructions. Image files (`.tar`, `.sif`) and anything `silva run` would refuse are refused. CI installs cwltool and runs three exported fixtures, comparing each job's outputs with `silva run`'s.

- `silva export --wdl <workflow>` (#124) writes the workflow as WDL 1.2, so miniwdl or Sprocket can run it: `workflow.wdl`, a task per job plus the workflow, and `inputs.json` naming the job folders by absolute path, in `<workflow>/wdl/` or `-o <dir>`. Each task runs the same generated bash script as the CWL export, so the data flow is identical. WDL 1.2 is needed for `Directory`, which carries job folders and dependency outputs whole; Cromwell and Terra, which don't run 1.2, can't run the export. Params become `env` task inputs. `retry` becomes `max_retries`, though the runner re-runs the whole task without silva's backoff. `[resources]` becomes `requirements`. `timeout`, which WDL can't express, is dropped with a warning. A param or job name WDL can't carry as an identifier is refused. `--cwl` and `--wdl` are mutually exclusive. CI installs miniwdl and runs three exported fixtures against `silva run`'s outputs; miniwdl runs tasks in a single-node Docker swarm, which its first run turns on.

### Fixed

- A `silva run --json` refused before it starts (a failed check, no jobs, a file that can't be hashed) now ends with a `failed` `workflow` event carrying the `error`. It used to print nothing on stdout, only exit with `1`.

## [0.6.0]

### Added

- `[resources]` on `job.toml` (#121), the last field of format 1.1: `cpus` (may be fractional), `memory` (`k`, `m` or `g`, with no swap on top) and `gpu` (`"auto"`, `"required"` or `"none"`). Limits are set on the job's container, and silva inspects each new container and fails the job if Docker didn't apply a `cpus` or `memory` limit. A dropped swap cap is logged instead, because the memory limit still holds. Containers are now reused per image *and* resources, so jobs that declare nothing share a container exactly as before. `gpu = "required"` passes the GPU through even for an image without CUDA/ROCm markers, and a host with no GPU runtime refuses the workflow before the first job. `none` never passes it through. Malformed values fail `job.toml` parsing. `silva validate` notes a `[resources]` block in a workflow that doesn't declare `schema_version = "1.1"`, and notes a leftover `use_gpu`, which is still ignored.

- `retry` and `timeout` on `job.toml` (#120), the first fields of format 1.1, so `SCHEMA_VERSION` is now `1.1`. `retry = 2` re-runs the `run` script up to twice after it fails or times out, waiting 10 s and then doubling. `timeout = "30m"` limits each attempt, and an attempt that runs over has its container removed, because Docker can't stop the script any other way. `pre` and `post` run once. A value out of range (`retry` above 10, a `timeout` that isn't a whole number with s, m or h) fails `job.toml` parsing. `silva validate` notes a job that uses either field in a workflow that doesn't declare `schema_version = "1.1"`. Cancelling a run is no longer reported as the script failing with exit code 1, and a cancel is never retried.

- `schema_version` on `workflow.toml` (#114): a workflow can now state which version of the Silva Workflow Format it is written for. It is optional and independent of silva's version; absent means `1.0`, so no existing workflow changes, and a save omits it when unset. `job_config` exports `SCHEMA_VERSION` and `WorkflowMeta::schema_compat()` so every consumer classifies it the same way.

  `silva validate` fails a newer major version ("workflow requires format 2.0; this silva speaks 1.x — upgrade silva") or a value that is not `MAJOR.MINOR`. A newer minor version is reported as a **note** and stays valid: unknown keys already parse harmlessly, so a 1.1 workflow does run on a 1.0 build, minus the new behaviour. Notes are new — human output lists them after the result, and `--json` gains a `"notes"` array alongside `"findings"`.

- A JSON Schema for `workflow.toml` and `job.toml` (#115), generated from `job_config`'s structs with `schemars`: `silva schema workflow|job` prints it, `schema/` holds the committed copies, and each release publishes both as assets. A `job_config` test compares the committed files with the generated output, so a struct change that skips regeneration fails `cargo test`. The schema is stamped with `"x-schema-version": "1.0"`, and `schema_version` carries its `MAJOR.MINOR` pattern. The derive sits behind a default-on `schema` feature, so a consumer that only parses can build `job_config` without `schemars`.

- `silva validate` checks that every `inputs` pattern can be fed by a direct dependency (#117), as a new `ports` finding. Previously an unmatched pattern was silent at run time and the job just started without the file. A pattern containing `/` can never match, because `inputs` match file names only, so it is reported with the name to write instead. Only provable misses are reported: two globs count as overlapping unless their literal prefixes or suffixes conflict, and a job is not judged when a dependency declares no `outputs`, since its script may write into `outputs/` directly. Over collab-workflows this finds 11 real misses in workflow-002, 019 and 029, taking the passing count from 19 of 33 to 17. `validate` also rejects `env_passthrough` entries that are not environment variable names.

- `silva validate` checks each declared param `default` against its own `type` (#118), one `params` finding per param. Defaults now reach every run, so a mistyped one is a real value. Over collab-workflows this finds two, in workflow-023 and 024, which already failed. It also notes, without failing, a `${PARAM_X:-…}` fallback in a job script when `X` is declared for that job: a run always sets it, so the fallback is a second default that can drift from the declared one. A declared `""` is exempt, since `:-` still fires on an empty value. 22 corpus scripts carry such fallbacks.

### Changed

- A `global_params.json` or `params.json` that does not parse fails `silva run` and the TUI (#118). It used to be ignored, so the run went ahead on whatever values were left.

- `silva validate` reports each script-convention offence on its own job (#135): every install command, `../` reference and missing `run` script is one `script` finding with `job` and `file` (`<job>/run.sh`) set, so `--json` callers no longer parse the job out of the message. Human output still groups each convention under one heading and `Fix:` line. `silva run` and the TUI print the same messages as before.

- A job whose `run` script is missing is refused before anything runs (#117), by `silva run`, the TUI and `silva validate` alike, through a new `check_run_scripts` precheck. The script is piped into bash, which reads nothing from a missing file and exits 0, so such a job used to "complete" having done nothing. A missing `pre` or `post` script is still skipped.

- The workflow docs are one spec and one tutorial (#116). `doc/format.md` is normative. It leaves field lists to the schema and states the behaviour the schema cannot express, each rule tied to the function that implements it. Above all, it documents that an empty `inputs` copies **every** dependency output into `inputs/`, which several workflows rely on and no doc mentioned. `doc/tutorial.md` builds and runs a two-job workflow from an empty folder.

  They replace three copies that disagreed with the code and with each other: `doc/workflows.md`, the workflow half of `README.md`, and `GET_STARTED.md`. These still documented `@job.toml`, `depends_on` and `docker_image`, a promised alphabetical job order, and `job.toml` examples without the required `description`. `readme.md`, which differed from `README.md` only in case, is merged into it. Behaviour the spec marks as unspecified or TUI-divergent is filed as #128, #129 and #130.

### Fixed

- The TUI stages a job's inputs exactly as `silva run` does (#129): dependency outputs land in `<job>/inputs/` instead of the job folder, and `input_files/` is copied into each dependency-free job's `inputs/`, which the TUI never did although its precheck required the folder. Both now call the same staging code, so they can't drift again. A script reading `inputs/…` used to work only headless; workflow-007, for one, failed in the TUI at its second job. The staging code returns its messages instead of printing them, so the TUI shows them in the job's log, and `silva run` prints exactly what it did before.

- A job that fails stays failed in the TUI (#140). Container cleanup after a failure sent its log lines as "completed" under that job, and the TUI shows the last status it received, so the failed job turned ✓. Plain `silva run` output printed `[job] Completed` after `[job] Failed` for the same reason; those lines are gone, and `--json` output is unchanged. Starting a run in the TUI now resets every job to idle, so a failure from the previous run doesn't carry over.

- `silva run` and the TUI now read `schema_version` (#137), as `silva validate` already did. A workflow written for a newer major format (`2.0`) or with a malformed version is refused before any image is pulled or container started, with the same message `validate` gives; a newer minor (`1.1`) runs with a note, sent as a `note` event under `--json`. Previously both run paths ignored the field, so a `2.0` workflow ran on a 1.x silva without a word. The check comes first, ahead of the dependency sort and the prechecks, because a newer major may change what they mean.

- Every declared param reaches every run, and `silva run` and the TUI give a job the same values (#118). The merge happens once, inside the executor, per key: the workflow's default, then `global_params.json`, then the job's default, then `params.json`. A param a job redeclares belongs to that job, so a global value does not override it, as headless runs already behaved. Previously a workflow-level default was never used, a `params.json` naming some keys dropped the defaults of the others, and the TUI used no defaults at all. On collab-workflows, nine workflows declare workflow params that no file sets, and the TUI ran 86 jobs without their defaults. Undeclared keys still pass through. `job_config` gains `params::with_defaults`, which the params editor now shares, and silva's unused `JobFolder::ensure_default_params` is deleted.

- Jobs with no dependencies between them now run in folder-name order every time (#128). The topological sort seeded its queue from a `HashMap`, so a workflow without `[dependencies]` ran in a different order on each run. 20 runs of `silva validate` on a five-job folder used to give 17 different orders; they now give one. The TUI's copy of the sort, with its own error wording, is deleted, so `silva run`, the TUI and `validate` share one implementation.

- A `.chiral/workflow.toml` that does not parse now fails `silva run` and the TUI with the parse error (#117). It used to be swallowed into an empty workflow, so the run went ahead with no dependencies and jobs in the wrong order. A missing file still means "no dependencies".

## [0.5.15]

### Removed

- Deleted `job_config/src/config.rs` (#105). 944 lines defining a second, parallel `Container` enum with `DockerImage`/`DockerFile` variants, a hand-rolled `Deserialize`, mutual-exclusivity validation, and its own tests that read as passing coverage — none of it compiled, because `lib.rs` never declared the module. `CHANGELOG.md` already recorded this module as removed back in 0.4.x; the declaration went and the file did not. Deleting it makes that entry true.

  Together with the file below, it made Dockerfile-based image building look mostly finished and merely unwired. It was not, and #84 was ultimately implemented by an entirely different route — deriving image tags from `apps/` directory names rather than from a per-job config key.

- Deleted `silva/src/components/workflow/global_params_editor.rs` (#105). 388 lines, never declared in `mod.rs`, and unable to compile even if it were: its first import is `job_config::config`, the module above. That is why the two were orphaned together.

  ⚠️ **The global parameter editor feature is not removed.** It works through `ParamsEditorState<WorkflowParamSource>`, wired in `components/workflow/state.rs` and rendered from `layout.rs`. The live state field is still named `global_params_editor_state`, so the name overlap invites the opposite conclusion — this was a superseded earlier version, not a lost feature.

### Fixed

- A failed image **pull** no longer reports itself as a failed **build** (#105). Both error paths in `pull_image` constructed `DockerError::ImageBuildFailed`, whose `Display` is `"Image build failed: {msg}"`, and the enum had no pull variant at all. Before and after, on a tag that cannot resolve:

  ```
  Image build failed: Docker responded with status code 404: pull access denied for ...
  Image pull failed:  Docker responded with status code 404: pull access denied for ...
  ```

  This was merely untidy while nothing in silva ever built an image. **0.5.14 made it actively misleading**: builds are now real, so a user whose pull fails was being sent to inspect a Dockerfile that is not the problem.

- `pull_image` no longer discards what Docker said on a mid-stream failure (#105), applying the same fix 0.5.14 made in `build_image`. `bollard::errors::Error::DockerStreamError` is declared `#[error("Docker stream error")]`, so `to_string()` renders that literal and drops the `error` field. Note this path is latent rather than commonly hit — an unresolvable tag returns a 404 as `DockerResponseServerError`, whose `Display` works, which is why the message above survived intact. Covered by unit test rather than a live reproduction.

- Corrected `job_config/src/lib.rs`'s header comment (#105), which documented `docker_image` and `dockerfile` keys the crate cannot parse. It now describes the shape `Container` actually has, including the `registry = "local"` hint.

### Changed

- Documented `ImageSource` and `get_image_source()` as **not dead code** (#105). Nothing in this repository calls `get_image_source`, so both a repo-local search and `cargo check` suggest the type is unused. It is not: `job_config` is consumed outside this repository through a path dependency, and that consumer matches every variant, including routing `SifFile` to a different container runtime.

  ⚠️ This is the inverse of the rest of #105. Everywhere else in that issue, code looks alive and is dead; here it looks dead and is alive, so acting on the local signal would have deleted working code. The note now says so in place, and the downstream build was compiled against this branch to confirm — no command in this workspace can check it.

## [0.5.14]

### Added

- Workflows that ship their own `apps/` folder now have those images built before the run starts (#84). A workflow can carry one Dockerfile directory per image it needs, and the image tag is derived from the directory name by splitting on the last `_` followed by four digits — `admet_pipeline_2026_06_02` becomes `admet_pipeline:2026_06_02`. Images already present are skipped, so a second run rebuilds nothing, and a workflow with no `apps/` folder is untouched.

  This is a correctness gap rather than a convenience. silva applies no default-registry prefix on the execution path — `full_image_name()` belongs to the `applications.json` catalog panel and only renders a display string — so a job naming a bare `p2rank:2026_07_10` went to `pull_image`, missed the local check, and was then requested from Docker Hub, where it does not exist. **Six workflows in collab-workflows — 023, 024, 028, 033, 034 and 035 — could not run from a clean machine**, requiring a manual `docker build` per app with the tag derived by hand.

  Matching on the exact image string makes two cases fall out with no special handling. An app directory nothing references is not built: `workflow-023` ships two `admet_pipeline` versions and uses one. And a registry-qualified image can never equal a derived tag, so `workflow-028`'s `ghcr.io/chiral-data/boltz:2025_09_05` still goes to the pull path while its four local images are built.

  ⚠️ The derivation is deliberately **not** the one in that repo's `apps/build.sh`, which cuts on the first underscore (`cut -d'_' -f1`) and so mis-derives six of the ten app directories that exist — `admet:pipeline_2026_06_02` rather than `admet_pipeline:2026_06_02`. The four it happens to get right are the single-word and hyphenated names. The convention implemented here is the one the job configs actually use, checked against all ten.

  Wired into both run paths, since the TUI and headless modes each build their own executor and run their own pre-checks. Both resolve `apps/` against the source workflow folder rather than the temp copy, so a `.dockerignore` or symlink behaves as authored.

  Covered by three new integration tests over committed fixtures in `silva/tests/fixtures/workflow-apps/`, which exercise the negative cases as well as the happy path: an app directory nothing references is not built, a registry-qualified image is not treated as a local app, a second run does not rebuild, a workflow with no `apps/` folder produces no pre-flight output at all, and a failing build aborts before any container starts.

  ⚠️ The unreferenced fixture app's Dockerfile **fails on purpose** (`RUN ... && exit 7`). Nothing references it, so it must never be built — and if the referenced-only filter ever regresses, the build breaks loudly instead of the test passing quietly. Both that filter and the skip-if-present check were confirmed by mutation: disabling each one makes the test fail, at the assertion you would expect.

  Note this covers the pre-execution build in #84. The TUI image badge and the on-demand build keybinding described there are not included.

### Fixed

- A failing image build now says why (#84). `build_image` moved `output.stream` into an `if let` guarded on `contains("Successfully built")`, discarding every other fragment — so nothing the build printed reached the log. Worse, bollard declares its stream error as `#[error("Docker stream error")]`, and `to_string()` therefore drops the inner string, which is exactly where Docker puts the failing command and its exit code. A build that failed reported `Image build failed: Docker stream error` and nothing else; it now streams the `Step` lines and the build's own output, and reports `The command '/bin/sh -c ...' returned a non-zero code: 3`.

  `pull_image` has the same discarded-message bug one match arm away (`executor.rs:544`). Left alone here as it is on the pull path, and worth its own fix.

- `build_image` can now tag an image something other than `:latest` (#84). It took a bare name and appended `":latest"`, so it could not produce `p2rank:2026_07_10`. It now takes the full `name:tag`. It had no callers, so nothing depended on the old shape.

### Removed

- Dropped the `mkdir -p .../workflow-007/input_files` workaround from the `workflow-e2e` CI job (#106). It papered over `workflow-007` having no tracked `input_files/` folder, which is now fixed at the source with an `input_files/.gitkeep` in collab-workflows. ⚠️ That change must land there first, or this job goes red on `main` with no silva change.

- Deleted `silva/src/components/workflow/job.rs`, which was byte-identical to the live `job_folder.rs` (#105). It was left behind by the `job.rs` → `job_folder.rs` rename in v0.3.7, which added the new name without removing the old file, and `mod.rs` never declared it. An exact duplicate of a live file is worse than ordinary dead code: editing it silently does nothing, and nothing indicates which copy is authoritative. Pulled forward from #105 because #84 adds a module to that same directory.

## [0.5.13]

### Changed

- CI can now fail when tests fail (#106). The silva test step carried `continue-on-error: true`, justified in a comment as *"Silva has some pre-existing test failures"* — there are none. Measured under the exact command CI runs: **112 passing, 0 failing** (104 lib, 2 pre-check integration, 6 Docker integration). The setting was discarding a working signal, including the only tests that run a workflow end to end.
- A real published workflow now runs on every build (#106). A new `workflow-e2e` job checks out `collab-workflows` beside silva and runs `test_workflows.sh`, which executes `workflow-007` headlessly — three dependent nodes, all on the public `ghcr.io/chiral-data/pocketeer` image, pulled once. silva exits non-zero when a job fails, so this is a real gate rather than a report.

  Two deliberate trade-offs, recorded so they are not mistaken for oversights. `01-download` fetches from `files.rcsb.org`, so an outage there can fail the job with no silva change — and because the job is blocking on pull requests, it will block them while it lasts. If that becomes a problem the answer is a retry or a lighter fixture, **not** re-adding `continue-on-error`. And `collab-workflows` is tracked at its default branch rather than pinned, so silva is verified against the workflows users actually run, at the cost of an external commit being able to turn CI red.

  Wiring it up exposed that the script had **never** been reproducible from a clean checkout: workflow-007's pre-check requires an `input_files/` folder, that folder is empty because `01-download` fetches its own data, and git cannot store an empty directory — so it only worked on machines where someone had created it by hand. CI creates it; the durable fix is an `input_files/.gitkeep` in collab-workflows.

  Note what this gate does and does not prove: that silva loads a real workflow, resolves its dependency order, pulls the image, runs three containers and reports success. It does not check the scientific output — `03-visualize` currently collects zero files and still completes, which is the workflow's business rather than silva's.

- The three-OS build matrix runs on push to main/master only, not on pull requests (#106). It was the slowest part of the workflow — windows ~274s, macos ~210s — and it re-compiles what `test` and `workflow-e2e` already build on Linux, so paying it per pull request bought little. Cross-platform breakage is caught on merge instead. Pull requests now run `test` and `workflow-e2e`, both blocking.

### Fixed

- A missing Docker daemon no longer reports the integration tests as passing (#106). `require_docker()` called `std::process::exit(0)`, which ended the whole test binary with a **success** status: the harness printed `running 6 tests`, one truncated line, then nothing — no summary, exit code 0, and `cargo test` reported a pass. Five of the six tests in `integration_complete.rs` called it, so one absent daemon silently took four others down with it.

  It is now `docker_available() -> bool`, which each test branches on and returns from itself, so all six are reported — one running, five printing `[SKIP]`.

## [0.5.12]

### Added

- Updates install themselves, without asking (#101)
  - A patch release is fetched in the background, verified, and renamed into place while the current binary keeps running; it becomes the running version on the next start, which says `Now running silva v0.5.12, updated from v0.5.11.` once. Separating install from activation is what makes an unattended update safe — nothing changes underneath a workflow, so the version that starts a run is still the version that finishes it
  - `silva --rollback` restores the binary the last update replaced. It is kept next to the new one (a hard link, so it costs nothing), and restoring it needs no network
  - `SILVA_UPDATE=auto|notify|off` sets the policy; `auto` is the default for every kind of invocation — TUI, `silva run`, `--json`, terminal or pipe. `--no-update` and the existing `SILVA_NO_UPDATE_CHECK`/`NO_UPDATE`/`CI` opt-outs still switch it off entirely, and an explicit `SILVA_UPDATE` overrides them
  - `release.yml` now publishes a `.sha256` beside every release asset, which is what an update verifies against

### Changed

- The confirmation prompt is gone, along with the reasons it existed (#101)
  - Nothing is asked of the user at any point, and no invocation self-modifies mid-run
  - Installing no longer shells out to `curl … install.sh | sh`. The release asset is downloaded directly and checked against its published SHA-256, so the trust anchor is a digest rather than whatever is on the default branch at that moment. A download that does not match is discarded
  - Only within a patch series: a minor or major release is reported rather than installed, since that is the boundary where behaviour is allowed to change
  - Only when silva's own binary is writable, so a packaged or system-wide install is left to whoever owns it
  - The version check is cached for a day, so it costs roughly one request a day rather than one per invocation. The TUI's update badge is read from that cache, so the first frame no longer waits on a network request
  - Under `--json`, an update reports itself as a `note` event, which may arrive after the terminal `workflow` event

## [0.5.11]

### Fixed

- Self-update no longer fails on its own running binary, and no longer prompts inside a batch run (#101)
  - `install.sh` replaced its target with `cp`, which cannot write an executable that is currently running (`ETXTBSY`, "Text file busy") — so an update triggered from a running silva always failed. The new binary is now staged as a dotfile in the destination directory and `mv`'d over the target: the rename is atomic, the running process keeps its unlinked inode, and the next invocation is the new version
  - `install.ps1` had the same defect in Windows form (`Copy-Item -Force` hits a sharing violation on a running image). Windows does allow the running image to be renamed, so the old binary is moved aside first, then the new one is copied into the freed name, with the previous binary restored if that copy fails
  - The startup check was gated on `--json` alone, so a scripted human-output run (`silva run <dir>` with stdin piped) still printed `Update now? [Y/n]:` and read the pipe as an answer — then tried to install a new binary over the one about to run the workflow

### Changed

- What an invocation may do about updates is now decided before the check runs, from the shape of the invocation (#101)
  - A workflow run reports an available version and proceeds on the current one — it never prompts and never installs, so the version that starts a run is the version that finishes it
  - Stdin not being a terminal disables the check outright, rather than leaving a prompt to be answered by whatever the pipe happens to contain
  - New `--no-update` flag and `SILVA_NO_UPDATE_CHECK` / `NO_UPDATE` / `CI` env opt-outs skip the check entirely, so silva makes no outbound request of its own — relevant to workflows whose premise is local execution with an accounted-for network ledger
  - Unchanged for the case the feature was built for: starting the TUI on a terminal still checks, prompts, and installs

## [0.5.10]

### Fixed

- Headless mode (`silva run`): Ctrl-C during a run now stops and removes the containers the run created, instead of leaving them behind (#99)
  - Headless discarded the cancel sender it created, so the cancellation support `DockerExecutor::run_job`/`exec_script` already honour was unreachable — SIGINT just killed the process before `cleanup_containers` could run
  - Ctrl-C is now wired to a real sender via a `tokio::signal::ctrl_c()` handler, so it unwinds through the existing job loop into cleanup, and the run reports itself as cancelled (rather than failed) — in human output and as a terminal `{"event":"workflow","status":"cancelled",...}` line under `--json`
  - A second Ctrl-C hard-exits immediately, in case cleanup itself is stuck on a container that will not stop

## [0.5.9]

### Added

- CLI: `--json` on `silva run` — emit a headless run as newline-delimited JSON events instead of human output (#97)
  - Four event types: `workflow` (started/completed/failed with the output folder), `job` (phase changes, then exactly one terminal state), `log` (one container line, attributed to its job and stream), and `note` (silva's own diagnostics)
  - Jobs an aborted run never reached are reported as `skipped`, so "never ran" is distinguishable from "not part of this workflow"
  - Exactly one terminal event per job: the executor reports `Completed` once per script, which is progress rather than a job finishing, so terminal state is decided by the run moving on
  - Every line on stdout is a JSON object — diagnostics that used to be printed directly, including the `silva <WORKFLOW_PATH>` deprecation warning, become `note` events rather than unparseable lines
  - The startup update check is skipped: it prints human text onto the stream, prompts for input, and reaches the network
  - Flushed per event, so a consumer following a long run sees progress as it happens
  - Human output is unchanged, verified line for line against a run on the previous build

### Known limitations

- Job events carry silva's own failure message in `error` but not a numeric exit code. `DockerError::ScriptExecutionFailed` holds one, but the channel between the executor and the reporting side carries `(index, JobStatus, LogLine)` and has no field for it; adding one touches every send site in the TUI as well. Deferred deliberately rather than inferred from log text.

## [0.5.8]

### Added

- CLI: `silva run <WORKFLOW_PATH>` — explicit subcommand for headless mode, alongside `silva validate` (#95)
  - `silva <WORKFLOW_PATH>` (bare positional) still works but is deprecated; it now prints a one-line warning pointing at `silva run`

## [0.5.7]

### Added

- CLI: `silva validate <WORKFLOW_PATH>` — check a workflow folder without running it (#93)
  - Parses `workflow.toml` and every `job.toml`, resolves the dependency graph and reports the execution order, validates `global_params.json` and each job's `params.json` against their `[params]` definitions, and applies the existing prechecks (install commands, cross-node `../` references, `input_files/`)
  - Reuses `precheck` and the headless topological sort, so validation cannot disagree with what a run enforces
  - Reports every unresolvable dependency name rather than only the first, and excludes a job whose `job.toml` does not parse from later checks so one broken file does not cascade
  - Exit `0` when sound, `1` when not; `--json` emits a structured report with a `kind` taxonomy (`workflow`, `job`, `dependency`, `params`, `script`, `inputs`)
  - Reads the folder in place rather than the temp copy a run uses, so paths in messages are the paths being edited
  - Performs no update check, needs no Docker daemon and no network — usable in CI

## [0.5.6]

### Added

- `infra::dok` (headless mode only): automatic bundle preparation for `RUN_MODE=use_dok` jobs (#91)
  - Detects `RUN_MODE=use_dok` in a job's resolved env vars, tars the job's own directory (script files + its already-merged `inputs/` subdirectory, excluding only `outputs/`), and submits a tiny prep task to Sakura's DOK API whose `command` decodes and deposits the payload as a DOK artifact
  - Injects the resulting presigned `DOK_BUNDLE_URL` into the job's env vars before launching it — no manual bundle construction needed
  - Payload travels via `command`, not `environment` — DOK's `environment` field is capped at 8192 total characters (confirmed live), which even a small bundle's base64 payload exceeds; `command` was confirmed live to accept 200KB+
  - Requires silva's own `SAKURA_ACCESS_TOKEN`/`SAKURA_ACCESS_TOKEN_SECRET` (read from silva's host environment)
  - Verified live end-to-end against the real DOK API: a full 5-node dependency chain, including a 3-way dependency merge, all through the real `silva` binary

## [0.5.5]

### Added

- CLI: `-e/--env KEY=VALUE` flag (repeatable, headless mode only) — set ad-hoc environment variables in every job's container for a single run (#89)
  - Injected unprefixed into the container exec environment, alongside `PARAM_*` and `env_passthrough` values
  - Independent of `env_passthrough`'s allowlist — always applied regardless of `workflow.toml` contents
  - Malformed entries (missing `=`) are rejected before any container runs

## [0.5.4]

### Added

- `job_config`: `env_passthrough` field in `workflow.toml` — forward host environment variables into the container exec environment (#86)
  - Host env vars listed by name (e.g. `NGC_API_KEY`, `HF_TOKEN`) are read via `std::env::var()` and appended to the container's env vars alongside the existing `PARAM_*` values
  - Lets a workflow require API keys or secrets without hardcoding them into `global_params.json`
  - A listed variable not set in the host environment is silently skipped

## [0.5.3]

### Fixed

- Brace expansion in `inputs` patterns now works correctly (#82)
  - The `glob` crate silently returned zero matches for patterns like `*.{fasta,fa,faa}`; replaced with `globset` which supports brace expansion natively
  - Affects both headless and TUI execution paths (`headless.rs` and `state.rs`)

## [0.5.2]

### Added

- `job_config`: `registry = "local"` field in `[container]` — opt-out of default registry resolution (#80)
  - Locally-built Docker images (e.g. `aso-rna:latest`) that do not exist in any remote registry can now be marked with `registry = "local"` to bypass the worker's `default_registry` prefix logic and skip `docker pull`
  - Introduces `ImageSource::LocalImage` variant alongside existing `Registry`, `TarFile`, and `SifFile`

## [0.4.0]

### Changed

- **BREAKING**: Input files are now copied to `inputs/` subfolder instead of job root
  - Dependency outputs are copied to `{job}/inputs/` folder
  - Workflow `input_files/` contents are copied to first job's `inputs/` folder
  - Scripts should read from `./inputs/` and write to `./outputs/`

### Added

- Input files feature: workflows can now include an `input_files/` folder at the root, whose contents are automatically copied to the first job's `inputs/` folder before execution

## [0.3.8]

### Added

- Local Docker image detection: `pull_image` now checks if an image exists locally before attempting to pull from registry
- Test coverage for local Docker image detection feature
- Auto-update feature: checks GitHub releases on startup, prompts user to update if new version available, shows notification in TUI footer if update is deferred

### Changed

- Refactored `run_job` function signature to use tuple grouping for related parameters

### Fixed

- Workflow now correctly reports `Failed` status when a job fails (was incorrectly reporting `Completed`)
- `run_job` now returns error when script execution fails, stopping workflow immediately instead of continuing to next job

## [0.3.7]

### Added

- CLI argument support: run `silva <workflow_path>` to execute a workflow directly in headless mode
- Headless workflow execution outputs logs to stdout/stderr instead of TUI
- Container keep-alive command (`tail -f /dev/null`) for reliable container reuse across jobs
- Headless mode now copies input files from dependency outputs to current job folder
- Headless mode creates temp folder for workflow execution (mirrors TUI behavior)
- Example workflow-007 (Protein Pocket Analysis) with parameterized configuration:
  - Global `pdb_id` parameter in workflow.toml
  - Job-level parameters for pocketeer.find_pockets (r_min, r_max, polar_probe_radius, etc.)
  - Enum parameters for visualization options (pocket_style, render_method, representation, output_format)
- Docker image pull progress display: shows layer ID, download/extract status, and percentage
- `ImageSource` enum in `job_config` to support multiple image sources: Docker registry, local tar files (.tar), and Singularity/Apptainer images (.sif)

### Changed

- Extracted navigation and key bindings documentation to `doc/navigation.md`
- Extracted requirements, installation, and FAQ to `doc/get_started.md`
- Extracted workflow documentation to `doc/workflows.md`
- Moved release guide to `doc/releasing.md`
- **Configuration unification:**
  - Added new `JobMeta` struct in `job_config/src/job.rs` merging `JobConfig` and `NodeMetadata`
  - Moved `WorkflowMetadata` to separate `job_config/src/workflow.rs` module
  - Job definitions now use TOML format (`job.toml`) with `ParamDefinition` using `toml::Value`
  - Updated callers: `load_config()` → `load_meta()` across workflow and docker components
  - Added new `job_config/src/params.rs` module for JSON-based parameter storage
  - `JobParams` and `WorkflowParams` now use `serde_json::Value` (JSON format)
  - Parameter files: `params.json` for job params, `global_params.json` for workflow params
  - Added `toml_to_json()` and `json_to_toml()` conversion utilities
  - Simplified `Container` struct: now has `image` and `use_gpu` fields (removed DockerFile support)
  - Moved `use_gpu` from `JobMeta` into `Container` struct
  - Moved job dependencies from `JobMeta.depends_on` to `WorkflowMeta.dependencies`
  - Job dependencies are now defined at workflow level in `workflow.toml`
  - Renamed `WorkflowMetadata` to `WorkflowMeta` for consistency with `JobMeta`
  - Removed legacy `config` module (`job_config::config`) - use `job_config::job`, `job_config::params`, and `job_config::workflow` instead
  - Merged `params_editor.rs` and `global_params_editor.rs` into a single generic `ParamsEditorState<T>` using trait-based polymorphism
  - Fixed test race conditions using `serial_test` crate for tests that modify shared env vars
  - Fixed outdated test fixtures to use new `Container` struct format (`image` instead of `docker_image`)
  - Extracted `ParamSource` trait to separate `param_source.rs` module for better code organization
  - Extracted `WorkflowFolder` struct to separate `workflow_folder.rs` module
  - Renamed `Job` to `JobFolder` and `job.rs` to `job_folder.rs` for consistency with `WorkflowFolder`

### Fixed

- Docker `pull_image` now checks if image exists locally before pulling, avoiding unnecessary network requests

## [0.3.6]

### Added

- Global workflow parameters support for workflow-level configuration
- Workflow metadata schema in `.chiral/workflow.json` (similar to job-level `node.json`)
- Global parameter values stored in `global_params.json` at workflow root
- Global parameter editor UI accessible via 'g' hotkey
- Parameter merging: global parameters combined with job-level parameters
- Environment variable injection for merged parameters with `PARAM_` prefix
- Enhanced logging showing global, job, and total parameter counts during execution

### Changed

- `run_job()` function signature now accepts both workflow and job parameters
- Parameters are merged with job-level parameters taking precedence over global parameters

## [0.3.5]

### Fixed

- Windows: Fixed CRLF line endings in shell scripts causing execution failures in Linux containers
- Windows: Fixed script path resolution for relative paths (./run.sh patterns)
- Windows: Fixed path operations to use forward slashes for container compatibility
- Windows: Fixed Docker detection using `where` command instead of `which`

## [0.3.4]

### Added

- Job parameters support with interactive parameter editor UI
- Parameter types: string, integer, float, boolean, file, directory, enum, and array
- Parameter definitions in `.chiral/node.json` files
- Parameters loaded from `params.json` and injected as environment variables with `PARAM_` prefix
- Parameter editor accessible via 'p' hotkey with real-time validation

### Changed

- License changed from MIT to Mozilla Public License Version 2.0 (MPL-2.0)
- Job configuration file location from `@job.toml` to `.chiral/job.toml` (legacy location still supported)
- Job run hotkey changed from 'r' to 'Enter' for better usability

## [0.3.3]

### Added

- Job dependencies with `depends_on` field and topological sorting
- Input/output file patterns with glob support (`*.csv`, `data/*`)
- Recursive directory copying for input files
- Container reuse by image for improved performance

### Changed

- Extracted `job_config` as standalone publishable crate
- Restructured project as Cargo workspace

## [0.3.2]

- build images (2025-11-02): Dockerfile file path, Avoid rebuilding the image

## [0.3.1]

### Fixed

- Windows: Fixed double keystroke registration by filtering key press/release events
- Windows: Fixed PowerShell install script returning incorrect version string
- Windows: Improved emoji display compatibility
- Fixed CPU usage display format to show one decimal place

## [0.3.0] - 2025

### Added

- Initial release with workflow automation support
- Docker container management
- Terminal UI with multiple tabs (Applications, Workflows, Settings)
- Health check system monitoring
- Real-time log viewing for Docker jobs
- Multi-job workflow support

### Changed

- Updated dependencies and project structure

## [0.2.4]

### Fixed

- Various bug fixes and improvements

## [0.2.3]

### Fixed

- Docker environment variable handling

## [0.2.2]

### Fixed

- Tag naming issues
- Various stability improvements

## [0.2.1]

### Added

- Feature enhancements

## [0.1.0]

### Added

- Initial project setup
- Basic TUI framework
- Core workflow management features
