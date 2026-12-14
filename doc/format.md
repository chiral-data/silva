# Silva Workflow Format 1.1

This is the normative description of the format: what a workflow folder must contain and what silva does with it. To learn the format by building a workflow, start with the [tutorial](tutorial.md).

Each rule below can be checked against the JSON Schema or against a named function in silva's source. Where `silva run` and the TUI behave differently, `silva run` is the reference, and the difference is stated with the issue that owns it. Behaviour marked **unspecified** may change without a format version bump.

## Fields are defined by the schema

The keys of `workflow.toml` and `job.toml` — their types, defaults, and which are required — are defined by two JSON Schemas generated from the structs silva parses with:

- [`schema/workflow.schema.json`](../schema/workflow.schema.json), also printed by `silva schema workflow`
- [`schema/job.schema.json`](../schema/job.schema.json), also printed by `silva schema job`

Each release publishes both as assets. This document does not repeat their field lists. Three schema facts that surprise people:

- `description` is required in both files, not only `name`.
- A `[params.<name>]` block requires all of `type`, `default` and `hint`. The schema accepts any value for `default`; `silva validate` checks it against `type`.
- Unknown keys are ignored, not rejected. A misspelt key is silently dropped.

`schema_version` (in `workflow.toml`) is the format version as `"MAJOR.MINOR"`, independent of silva's own version. Absent means `1.0`. `silva validate` accepts a newer minor version with a note — features newer than the silva build are ignored — and rejects a newer major version and anything malformed (`check_schema_version`). `silva run` and the TUI apply the same check before anything else: they refuse what `validate` rejects, and print the note and run otherwise.

Format 1.1 adds `retry`, `timeout` and a `[resources]` table to `job.toml` (see [Execution](#execution)). A build that speaks only 1.0 ignores them: it runs each job once, with no time limit, no resource limits and automatic GPU. `silva validate` notes a job that uses them in a workflow that doesn't declare `schema_version = "1.1"`.

## Layout

```
<workflow>/
├── .chiral/workflow.toml
├── global_params.json      # optional
├── input_files/            # required when any job has no dependencies
└── <job>/
    ├── .chiral/job.toml
    ├── params.json         # optional
    └── run.sh              # and any other files the job needs
```

- **The workflow** is a folder. Its `.chiral/workflow.toml` is required by `silva validate`. `silva run` and the TUI fall back to an empty one (no dependencies, no params) when it is missing, and refuse to run when it does not parse.
- **A job** is any direct child folder that contains a regular file `.chiral/job.toml` (`JobScanner::scan_jobs`). Only one level is scanned. A job's name is its folder name. The legacy `@job.toml` is not read.
- **`input_files/`** at the workflow root holds the data for jobs that have no dependencies. If any such job exists, the folder must exist, even if empty (`check_input_files_folder`). With no `workflow.toml`, every job counts as having no dependencies.
- **`global_params.json`** and a job's **`params.json`** are flat JSON objects of parameter values (see [Parameters](#parameters)).

In TUI mode, workflows are the folders directly inside `$SILVA_WORKFLOW_HOME`, which defaults to `./home`.

## Order

Defined by `topological_sort_jobs`:

- A job runs after every job listed for it in `[dependencies]`.
- A cycle is an error, and so is a dependency naming a job that does not exist.
- A `[dependencies]` key that is not a job is ignored by `silva run` and reported by `silva validate` (`check_dependency_names`).
- The order is deterministic. Jobs with no dependencies start in folder-name order, and a job runs as soon as its last dependency has finished, behind any job that became ready before it. A workflow without `[dependencies]` therefore runs in folder-name order.

Jobs run one at a time.

## Execution

`silva run` copies the workflow into a fresh folder, `silva-<timestamp>-…` in the system temp directory, and runs the copy. The source folder is never written to. The copy is kept after the run and its path is printed. When a job succeeds, its folder is moved to `@complete/<job>/` in the copy (`move_job_to_complete`).

For each job (`DockerExecutor::run_job`):

- One container is started per image and `[resources]`, and reused by every job with the same image and resources. Jobs that declare no resources share one container per image. The copy's root is mounted at `/workspace`, and the container runs as the user and group that own the workflow folder.
- Scripts run in this order: `pre`, `run`, `post`, with defaults `pre_run.sh`, `run.sh` and `post_run.sh`. Each value is a **file name** relative to the job folder, not a command.
- A script is fed to `/bin/bash` with working directory `/workspace/<job>` (`exec_script`). It needs no execute bit, its shebang is ignored, and CRLF line endings are stripped. The image must provide `/bin/bash`.
- A missing `pre` or `post` file is skipped. A missing `run` file is refused before anything runs (below), unless its path is absolute, in which case it names a file inside the image.
- The first script that exits non-zero fails the job, skips the job's remaining scripts and its output collection, and stops the workflow. Jobs not yet run are reported as skipped, with `reasonCode` `upstream-failed`.
- **`retry`** (0–10) re-runs `run` after it exits non-zero or times out, waiting 10 s before the second attempt and doubling each time (10, 20, 40 …). `pre` and `post` are never retried. The job folder is not reset between attempts, so `run` must cope with what a failed attempt left behind. Outputs are collected only after the attempt that succeeds. A cancel is never retried.
- **`timeout`** (a whole number with `s`, `m` or `h`, e.g. `"30m"`) limits each attempt of `run`. Docker can't stop an exec, so an attempt that runs over has its container removed, and the next attempt or job starts a fresh one.
- **`[resources]`** limits the job's container. Every field is optional.
  - `cpus` may be fractional and must be at least 0.01. More CPUs than the host has is rejected by Docker when the container is created.
  - `memory` is a whole number with `k`, `m` or `g`, in binary units. Swap is capped at the same value, so there is no swap on top. A host without swap accounting can't apply that cap, and silva logs a warning.
  - A `cpus` or `memory` limit that Docker accepts but doesn't apply fails the job: silva inspects each new container and compares.
  - `gpu` is `"auto"` (the default), `"required"` or `"none"`. `auto` passes the GPU through when the host has a GPU runtime and the image is built for one (CUDA or ROCm environment markers). `required` always passes it through, and a host with no GPU runtime refuses the workflow before the first job (`check_gpu_required`), unless `silva run --skip-gpu-if-unavailable` skips that job and the jobs that depend on it instead (README, "Machine-Readable Runs"). `none` never passes it through. The old `use_gpu` key is ignored, and `silva validate` notes it.

Three conventions are enforced before anything runs, by `silva run`, the TUI and `silva validate`:

- No install commands in scripts: `pip`/`pip3`/`apt-get`/`apt`/`conda`/`npm` followed by `install`, or `apk add`, on a non-comment line (`check_install_commands`). Dependencies belong in the image.
- No `../` on a non-comment script line (`check_cross_node_references`). Jobs exchange data through `inputs` and `outputs` only.
- Every job's `run` script exists (`check_run_scripts`). bash would otherwise read nothing from a missing file and exit 0.

## Data flow

**Into a job, before it runs** (`copy_input_files_from_dependencies`):

- Files come from the `outputs/` folder of each job **directly** listed for it in `[dependencies]`. Dependencies of dependencies contribute nothing.
- **An empty or missing `inputs` copies everything** in each dependency's `outputs/`. Many existing workflows rely on this.
- Otherwise each `inputs` entry is a glob, and an entry of a dependency's `outputs/` is copied when its **name** matches one. Matching is on the name only, so a pattern containing `/` never matches ([#130](https://github.com/chiral-data/silva/issues/130)). A matched folder is copied whole.
- When two dependencies provide the same name, the one listed first in `[dependencies]` wins, and the other is skipped with a warning.
- Files land in the job's `inputs/` folder.
- At run time, a pattern that matches nothing is ignored silently and the job still runs. `silva validate` reports it instead (`check_input_ports`).

Jobs with no dependencies instead receive the contents of the workflow's `input_files/`, also in their `inputs/` folder (`copy_input_files_to_dependency_free_jobs`).

**Out of a job, after it succeeds** (`collect_output_files`):

- `outputs` is optional. Each entry is a bash glob evaluated in the job folder, and every match is copied into the job's `outputs/` folder. Paths are flattened: `results/a.json` becomes `outputs/a.json`, and same-named files overwrite each other ([#130](https://github.com/chiral-data/silva/issues/130)).
- An empty `outputs` collects nothing, but a script may write into `outputs/` directly. Whatever is in `outputs/` when the job ends is what its dependents receive.
- A failed collection is a warning and does not fail the job.

## Parameters

A parameter is declared as `[params.<name>]` in `workflow.toml` (shared by all jobs) or in a `job.toml` (that job only). Its value reaches every script as the environment variable `PARAM_<NAME>`, where `<NAME>` is the name upper-cased and otherwise unchanged. Strings are passed as they are. Numbers and booleans are written out, and arrays and objects as JSON.

Values come from `global_params.json` at the workflow root and from each job's `params.json`. Either file may be missing; one that does not parse fails the run. Every key in `global_params.json` must be declared in `workflow.toml`, and every key in a `params.json` in that job's `job.toml`. `silva validate` reports undeclared keys as `Unknown parameter`. `silva run` does not check them, and passes them through.

Each param a job sees takes its value from the highest of these layers that has one (`resolve_params`):

1. the `default` declared in `workflow.toml`
2. `global_params.json`
3. the `default` declared in the job's `job.toml`
4. the job's `params.json`

So every declared param is always set. A job that declares a param of the same name as a workflow param shadows it: the workflow's value, even one from `global_params.json`, does not reach that job. `silva run` and the TUI resolve values identically.

The container environment is then built in this order, later entries overriding earlier ones (`DockerExecutor::run_job`):

1. the resolved `PARAM_` values
2. host variables named in `env_passthrough`
3. `-e`/`--env` values

## Environment

**`env_passthrough`** in `workflow.toml` lists host environment variables (set in the shell running `silva`) to forward into every job's container. This lets a workflow take API keys without writing them into `global_params.json`. A listed variable that is not set is skipped silently.

**`-e KEY=VALUE`** (`silva run` only) injects a variable, unprefixed, into every job for that run. It is not limited by `env_passthrough`. A malformed entry, with no `=`, fails before any container starts.

```bash
silva run workflows/my-workflow -e RUN_MODE=use_gpu -e FOO=bar
```

**GPU.** If the image declares CUDA or ROCm environment variables and the host has a matching runtime (NVIDIA Container Toolkit, or AMD `/dev/kfd`), GPU access is enabled. Otherwise the container runs on CPU.

### `RUN_MODE=use_dok` bundling (`silva run` only)

Some workflows dispatch to a remote GPU cloud (Sakura's 高火力 DOK managed-container API) instead of computing in the container. They do it through a `run_dok.sh` script that the job's `run.sh` calls when `RUN_MODE=use_dok`. DOK's task API has no bind-mount or upload endpoint — it only accepts `image`, `command` and `environment` — so `run_dok.sh` needs a presigned URL (`DOK_BUNDLE_URL`) to a tar.gz of the job's folder (its scripts and its merged `inputs/`), which it cannot produce itself.

When silva sees `RUN_MODE=use_dok` for a job, after merging `PARAM_*`, `env_passthrough` and `-e`, it prepares this automatically:

1. It tars the job's folder, excluding `outputs/`.
2. It submits a small prep task to DOK that deposits the payload as a DOK artifact.
3. It injects the resulting presigned `DOK_BUNDLE_URL` into the job's environment before launching it.

This needs silva's own `SAKURA_ACCESS_TOKEN` and `SAKURA_ACCESS_TOKEN_SECRET` from silva's host environment. These are separate from whatever is forwarded into the container for `run_dok.sh`:

```bash
export SAKURA_ACCESS_TOKEN=...
export SAKURA_ACCESS_TOKEN_SECRET=...
silva run workflows/my-workflow \
  -e RUN_MODE=use_dok \
  -e DOK_PLAN=v100-32gb \
  -e SAKURA_ACCESS_TOKEN=$SAKURA_ACCESS_TOKEN \
  -e SAKURA_ACCESS_TOKEN_SECRET=$SAKURA_ACCESS_TOKEN_SECRET
```

## What `silva validate` checks beyond the schema

`silva validate <workflow>` (`validate_workflow`) needs no Docker and no network. It reports every finding rather than stopping at the first:

1. The path is a folder, and `.chiral/workflow.toml` exists and parses. If either fails, validation stops here.
2. `schema_version` is acceptable (`check_schema_version`), and every `env_passthrough` entry is an environment variable name (`check_env_passthrough`).
3. At least one job exists, and every `job.toml` parses.
4. Every `[dependencies]` key and value names a job (`check_dependency_names`). If so, the graph has no cycle.
5. Every `inputs` pattern can be fed by a direct dependency (`check_input_ports`, kind `ports`). A pattern containing `/` can never match, so it is reported as such. Otherwise a pattern is reported when it cannot match any name the dependencies' `outputs` could produce, with output paths reduced to their last component, as collection does. A job is not judged when one of its dependencies declares no `outputs`, because that dependency may write into `outputs/` directly.
6. Every declared `default` matches its `type`. `global_params.json` and each `params.json` parse and declare no unknown keys. A `${PARAM_X:-…}` fallback on a param declared for the job is reported as a note, which does not fail validation, unless the declared default is `""`.
7. The install-command, `../`, `run`-script and `input_files/` conventions above.

It does not check that `pre` or `post` scripts exist or that images exist.

## Export to CWL

`silva export --cwl <workflow>` writes CWL v1.2 into `<workflow>/cwl/` (or `-o <dir>`; a folder with files needs `--force`): `workflow.cwl` and one `<job>.cwl` per job, as JSON. It refuses what `silva run` refuses, through the same checks. `cwltool <dir>/workflow.cwl` runs it, and each job's `outputs/` comes out as a folder named after the job.

Each job's tool runs a generated bash script that does what this spec says silva does: it stages `inputs/` from dependency outputs or `input_files/`, runs `pre`, `run` and `post`, and collects `outputs`. So the data flow above holds exactly, at the cost of CWL that passes whole folders instead of typed files. Beyond that:

| silva | In the CWL |
| --- | --- |
| image name | `DockerRequirement.dockerPull`. A local `apps/` image is exported by tag, with a warning to build it first |
| image file (`.tar`, `.sif`) | refused |
| a container's network access | `NetworkAccess`, since CWL's default is no network |
| `[params]`, and undeclared keys in `global_params.json` / `params.json` | `string` (or `enum`) workflow inputs defaulting to the resolved value, and constants, set as `PARAM_*` |
| `env_passthrough` | a warning: run cwltool with `--preserve-environment <NAME>` |
| `timeout` | `ToolTimeLimit`. Enforcement is the runner's: cwltool 3.3 logs the overrun but lets a Docker job finish |
| `retry` | dropped, with a warning: CWL has no retry |
| `[resources] cpus` / `memory` | `ResourceRequirement` (`coresMin`/`coresMax`, `ramMin`/`ramMax` in MiB). cwltool applies them to the container only with `--strict-cpu-limit --strict-memory-limit` |
| `gpu = "required"` | the `cwltool:CUDARequirement` hint (NVIDIA, cwltool only); `"auto"` warns, `"none"` needs nothing |

## Export to WDL

`silva export --wdl <workflow>` writes WDL 1.2 into `<workflow>/wdl/` (or `-o <dir>`; a folder with files needs `--force`): `workflow.wdl`, holding a task per job and the workflow calling them, and `inputs.json`, naming the job folders and `input_files/` by absolute path, since WDL can't default a `Directory` input. Moving the workflow folder means exporting again. It refuses what `silva run` refuses, through the same checks, and writes nothing when it refuses. `miniwdl run <dir>/workflow.wdl -i <dir>/inputs.json` runs it.

WDL 1.2 is required for `Directory`, which carries job folders and dependency outputs whole; WDL 1.1 has no such type, so engines without 1.2 (Cromwell, Terra) can't run the export. Each task runs the same generated bash script as the CWL export, so the data flow above holds exactly. Beyond that:

| silva | In the WDL |
| --- | --- |
| a job | `task job_<name>`, the name made into a WDL identifier; two jobs that become the same identifier are refused |
| image name | `requirements.container`. A local `apps/` image is exported by tag, with a warning to build it first |
| image file (`.tar`, `.sif`) | refused |
| `[params]`, and undeclared keys in `global_params.json` / `params.json` | `env String PARAM_*` task inputs, passed from `String` workflow inputs defaulting to the resolved value; constants as private `env` declarations. An `enum`'s choices are listed in `parameter_meta`. A `PARAM_*` name that isn't a WDL identifier is refused |
| `env_passthrough` | a warning: run miniwdl with `--env <NAME>` |
| `retry` | `requirements.max_retries`. The runner re-runs the whole task in a fresh folder, without silva's 10 s doubling backoff |
| `timeout` | dropped, with a warning: WDL has no time limit |
| `[resources] cpus` / `memory` | `requirements.cpu` / `memory` (in MiB); enforcement is the runner's |
| `gpu = "required"` | `requirements.gpu: true`; `"auto"` warns, `"none"` needs nothing. Whether a GPU reaches the task is the runner's: miniwdl 1.16 ran such a task without one on a host where `silva run` passes the GPU through |

miniwdl runs tasks as Docker swarm services: its first run turns on a single-node swarm (`docker swarm init`) on the host it runs on.

## Content hash

`silva hash <workflow>` prints a SHA-256 hash of the workflow's files, and `--json` adds every file it covers with that file's own hash and size. It needs no Docker and no network. A tool that holds a workflow's files can recompute the hash and compare it with a run report, to check that the report belongs to exactly those files (`content_hash.rs`).

The rule:

1. Take every regular file under the workflow folder, except:
   - anything in the top-level `input_files/` (the sample inputs), `cwl/` and `wdl/` (the default outputs of `silva export --cwl` and `--wdl`), which are ignored, so exporting a workflow doesn't change its hash;
   - files git and the operating system add on their own, never part of a workflow and not text, also ignored: the top-level `.git` (a repository's folder, or the file a submodule has), and any regular file named `.DS_Store` (macOS adds one to a folder opened in Finder) or `Thumbs.db` (Windows), except in the folders a run fills, below;
   - the folders a run fills: the top-level `@complete/` and each top-level folder's `inputs/` and `outputs/`. These may exist, but must hold no files: a run copies what it finds there and uses it (a job's dependents receive all of its `outputs/`), so the hash fails rather than leave such files out. A top-level `inputs/` folder, or an `outputs/` folder deeper down, is hashed like any other.
2. Name each file by its path relative to the workflow folder, with `/` between components on every platform.
3. Hash each file's bytes with SHA-256, as they are. Line endings are not normalised: a `run.sh` with CRLF line endings is a different script to bash, so it has a different hash. A Git checkout with `core.autocrlf` on Windows therefore hashes differently; a `.gitattributes` with `* text eol=lf` avoids that.
4. Sort the files by path, comparing the paths' UTF-8 bytes (so `C.txt` sorts before `a.txt`, and `b.txt` before `b/c.txt`).
5. Write one line per file, `<lowercase hex SHA-256>  <path>` and a newline (two spaces, as `sha256sum` prints), and hash all the lines with SHA-256. The result is `sha256:` followed by that hash in lowercase hex.

Every hashed file must be text: valid UTF-8 with no NUL byte. A workflow is published as text, so a binary belongs in the image and data in `input_files/`. A binary file, a symbolic link, a name that is not valid UTF-8 or contains a newline, a file that cannot be read, or a job folder called `input_files`, `cwl`, `wdl`, `.git` or `@complete` fails the hash rather than being skipped. Folders count only through their files, so an empty folder changes nothing. Names that differ only in case can't both exist on a usual macOS or Windows folder, so a workflow that relies on them doesn't hash the same everywhere.

Another implementation has to match this byte for byte. Sort the paths' UTF-8 bytes, not strings as JavaScript's default `sort` compares them (by UTF-16 code units, which differ above U+FFFF). Hash each file's raw bytes, not decoded text, which can drop a byte-order mark that silva hashes. Names are hashed as the filesystem returns them, with no Unicode normalisation, so the same name written in NFC and NFD hashes differently.

The hash covers what defines the workflow, not everything a job could reach. A job runs with the whole copied folder at `/workspace`, so a script that reads `input_files/`, `cwl/`, `wdl/` or `.git/` by absolute path reads files the hash leaves out.

`silva run --json` reports the same hash, of the workflow folder just before the run copies it, as `contentHash` on its `started` and final `workflow` events, and refuses a workflow whose files can't be hashed. A run without `--json` doesn't hash.

For example, a folder holding only `.chiral/workflow.toml` (`name = "demo"` and a newline) and `job/run.sh` (`echo hi` and a newline) hashes these two lines:

```
2364dc3e3b8f6ec3e7c237a77e86b3f85a06633f6d60cd78300dc62c639397d4  .chiral/workflow.toml
ab08508fdf5ca4da5c4995987bc41c56c048aaa5eeb046417ae4049b7d40286e  job/run.sh
```

and its content hash is `sha256:bd9b431bb92f63c37ef8a84f9bff7935e1f3cfa73edd12fcfaea62136892fa01`. On macOS the same value comes from `find . -type f | sed 's|^\./||' | LC_ALL=C sort | while IFS= read -r p; do shasum -a 256 "$p"; done | shasum -a 256`, run in a folder with nothing excluded in it and no backslash in a file name (`shasum` escapes those). On Linux, `sha256sum` in place of `shasum -a 256` prints the same lines.

## Exit codes

| Command | Code | Meaning |
| --- | --- | --- |
| `silva run` | `0` | every job succeeded, or, with `--skip-gpu-if-unavailable`, every job that ran succeeded and the rest were skipped (`completed_with_skips`) |
| | `1` | a job failed, a check failed, no jobs were found, a `-e` value was malformed, or the run was cancelled with one Ctrl-C or SIGTERM |
| | `130` | cancelled, then stopped hard by a second signal that was Ctrl-C |
| | `143` | cancelled, then stopped hard by a second signal that was SIGTERM (Unix) |
| `silva validate` | `0` | no findings |
| | `1` | at least one finding |
| `silva hash` | `0` | the hash was printed |
| | `1` | the path is not a folder, a file could not be hashed, or a folder a run fills holds files |
