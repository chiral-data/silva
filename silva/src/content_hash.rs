//! The content hash of a workflow folder (#149).
//!
//! A passing `silva run` says something only about the files it ran. The hash
//! lets another tool check that a report belongs to exactly the files it is
//! about to use, and was not made on an earlier version of them. `silva run
//! --json` reports it, and `silva hash` computes it without running anything,
//! so a tool holding the files can recompute it. The rule is written out in
//! `doc/format.md`, because another implementation has to match it byte for
//! byte.
//!
//! The rule:
//!
//! 1. Take every regular file under the workflow folder, except the sample
//!    inputs, export output and files the OS or git adds, which are ignored,
//!    and the folders a run fills, which must be empty (see [`place`] and
//!    [`IGNORED_OS_FILES`]). Directories count only
//!    through the files in them.
//! 2. Name each file by its path relative to the folder, with `/` between
//!    components on every platform.
//! 3. Every file must be text: valid UTF-8 with no NUL byte. A workflow is
//!    published as text, so a binary belongs in the image and data in
//!    `input_files/`. Hash each file's bytes as they are, with SHA-256. Line
//!    endings are not normalised: a CRLF `run.sh` is a different script to
//!    bash.
//! 4. Sort the files by path, comparing the paths' UTF-8 bytes.
//! 5. Write one line per file, `<lowercase hex SHA-256>  <path>\n` (two spaces,
//!    as `sha256sum` prints), and hash those lines with SHA-256.
//!
//! The result is `sha256:<lowercase hex>`. Hashing a list of per-file hashes,
//! rather than paths and bytes run together, keeps two different folders from
//! producing the same input: `a` holding `bc` and `ab` holding `c` would
//! otherwise be indistinguishable.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

/// Top-level folders that are not part of the workflow's definition, and that
/// no job reads: the sample inputs (`input_files/`, staged by silva itself)
/// and the default outputs of `silva export --cwl` (`cwl/`) and `--wdl`
/// (`wdl/`), so exporting a workflow doesn't change its hash. Their contents
/// are ignored.
/// Also the top-level `.git`: the folder of a workflow that is a git
/// repository, or the file a submodule or worktree has instead. Git adds it on
/// its own, it is never part of the workflow, and it is not text.
const IGNORED_TOP_LEVEL: &[&str] = &["input_files", "cwl", "wdl", ".git"];

/// Files the operating system adds to a folder on its own, never part of a
/// workflow and not text: macOS writes `.DS_Store` into any folder opened in
/// Finder, and Windows writes `Thumbs.db`. Ignored only as regular files, and
/// not in the folders a run fills, which must stay empty: a run copies them
/// too, and a job's dependents would receive them.
const IGNORED_OS_FILES: &[&str] = &[".DS_Store", "Thumbs.db"];

/// The folder a run moves finished jobs into. A run reads dependency outputs
/// from it, so files left here would reach the run: it must be empty.
const RUN_FOLDER: &str = "@complete";

/// Folders directly inside a top-level folder (a job) that a run fills: staged
/// inputs and collected outputs. A run copies whatever is already there and
/// a job's dependents receive all of `outputs/`, so they must be empty too.
const RUN_FOLDERS_IN_JOB: &[&str] = &["inputs", "outputs"];

/// Top-level names that are never hashed as a job.
const RESERVED_TOP_LEVEL: &[&str] = &["input_files", "cwl", "wdl", ".git", RUN_FOLDER];

/// Where a path sits, as far as the hash is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Part of the workflow: hashed.
    Hashed,
    /// Not part of the workflow, and not read by a run: skipped.
    Ignored,
    /// Filled by a run: left out of the hash, so it may hold folders but no
    /// files, or the hash would miss files a run uses.
    MustBeEmpty,
}

/// One file the hash covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashedFile {
    /// Relative to the workflow folder, `/`-separated.
    pub path: String,
    /// Lowercase hex SHA-256 of the file's bytes.
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentHash {
    /// `sha256:<lowercase hex>`.
    pub hash: String,
    /// Sorted by path, as hashed.
    pub files: Vec<HashedFile>,
}

impl ContentHash {
    /// Machine output for `silva hash --json`.
    pub fn to_json(&self) -> String {
        let files: Vec<serde_json::Value> = self
            .files
            .iter()
            .map(|f| serde_json::json!({ "path": f.path, "sha256": f.sha256, "size": f.size }))
            .collect();
        serde_json::to_string_pretty(&serde_json::json!({
            "contentHash": self.hash,
            "files": files,
        }))
        .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }
}

/// Where a path, given as its relative path components, sits.
pub fn place(components: &[&str]) -> Place {
    match components {
        [top, ..] if IGNORED_TOP_LEVEL.contains(top) => Place::Ignored,
        [top, _, ..] if *top == RUN_FOLDER => Place::MustBeEmpty,
        // `<job>/inputs/...` and `<job>/outputs/...`, but not a top-level file
        // or folder that happens to be called `inputs`.
        [_, second, _, ..] if RUN_FOLDERS_IN_JOB.contains(second) => Place::MustBeEmpty,
        _ => Place::Hashed,
    }
}

/// Computes the content hash of the workflow folder at `root`.
///
/// Fails, rather than skipping anything, on a symlink, a path that is not
/// valid UTF-8 or contains a newline, a file that cannot be read, or a file in
/// a folder a run fills: a hash that quietly left a file out would vouch for
/// files it never saw.
pub fn hash_workflow(root: &Path) -> Result<ContentHash, String> {
    let meta = fs::metadata(root).map_err(|e| format!("{}: {e}", root.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }

    // A top-level folder with `.chiral/job.toml` is a job (`JobScanner`), so a
    // job named like an ignored folder would run without its files being
    // hashed: its scripts could change and the hash would not.
    //
    // The name is compared exactly, as `place` compares it: on macOS and
    // Windows `root.join("cwl")` would also find a `CWL/` folder, which the
    // hash does include.
    let top_level: Vec<String> = fs::read_dir(root)
        .map_err(|e| format!("{}: {e}", root.display()))?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    for name in RESERVED_TOP_LEVEL {
        if top_level.iter().any(|n| n == name)
            && root.join(name).join(".chiral").join("job.toml").is_file()
        {
            return Err(format!(
                "`{name}` is a job folder, but the hash leaves `{name}/` out; rename the job"
            ));
        }
    }

    let mut files = Vec::new();
    collect(root, &mut Vec::new(), &mut files)?;
    files.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));

    let mut manifest = Sha256::new();
    for file in &files {
        manifest.update(format!("{}  {}\n", file.sha256, file.path).as_bytes());
    }
    Ok(ContentHash {
        hash: format!("sha256:{}", hex(&manifest.finalize())),
        files,
    })
}

fn collect(dir: &Path, prefix: &mut Vec<String>, out: &mut Vec<HashedFile>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = entry.path();
        let name = entry
            .file_name()
            .into_string()
            .map_err(|name| format!("{}: the name is not valid UTF-8", dir.join(name).display()))?;
        if name.contains('\n') {
            return Err(format!(
                "{}: the name contains a newline",
                relative(prefix, &name)
            ));
        }

        prefix.push(name);
        let components: Vec<&str> = prefix.iter().map(String::as_str).collect();
        let place = place(&components);
        if place != Place::Ignored {
            // `symlink_metadata`, so a link is seen as a link and not followed.
            let kind = fs::symlink_metadata(&path)
                .map_err(|e| format!("{}: {e}", prefix.join("/")))?
                .file_type();
            if place == Place::MustBeEmpty && !kind.is_dir() {
                return Err(format!(
                    "{}: a run would use files left in `{}`, so they can't be left out of the hash; remove them",
                    prefix.join("/"),
                    run_folder_of(&components),
                ));
            } else if kind.is_symlink() {
                return Err(format!(
                    "{}: symbolic links can't be hashed; replace it with the file or folder itself",
                    prefix.join("/")
                ));
            } else if kind.is_dir() {
                collect(&path, prefix, out)?;
            } else if kind.is_file()
                && components
                    .last()
                    .is_some_and(|name| IGNORED_OS_FILES.contains(name))
            {
                // An OS file outside the run folders: ignored.
            } else if kind.is_file() {
                let (sha256, size) = hash_file(&path).map_err(|e| match e {
                    FileError::Io(e) => format!("{}: {e}", prefix.join("/")),
                    FileError::NotText(why) => format!(
                        "{}: only text files can be hashed, and this one {why}. Binaries belong in the image, and data in `input_files/`",
                        prefix.join("/")
                    ),
                })?;
                out.push(HashedFile {
                    path: prefix.join("/"),
                    sha256,
                    size,
                });
            } else {
                return Err(format!(
                    "{}: not a regular file or folder",
                    prefix.join("/")
                ));
            }
        }
        prefix.pop();
    }
    Ok(())
}

/// `name` below the components in `prefix`, `/`-separated, for a message.
fn relative(prefix: &[String], name: &str) -> String {
    prefix
        .iter()
        .map(String::as_str)
        .chain([name])
        .collect::<Vec<_>>()
        .join("/")
}

/// The run folder a path sits in, for the refusal message: `@complete/` or
/// `<job>/inputs/` / `<job>/outputs/`.
fn run_folder_of(components: &[&str]) -> String {
    match components {
        [top, ..] if *top == RUN_FOLDER => format!("{RUN_FOLDER}/"),
        [job, folder, ..] => format!("{job}/{folder}/"),
        _ => components.join("/"),
    }
}

enum FileError {
    Io(io::Error),
    /// Why the file is not text, as the end of a sentence.
    NotText(&'static str),
}

/// Hashes the file and checks that it is text, reading it in chunks so a large
/// file is never held in memory. A UTF-8 character split across two chunks is
/// carried over and checked with the next one.
fn hash_file(path: &Path) -> Result<(String, u64), FileError> {
    let mut file = File::open(path).map_err(FileError::Io)?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    // Bytes not yet known to be valid UTF-8: at most an incomplete character
    // from the end of the last chunk, followed by the new chunk.
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let n = file.read(&mut buf).map_err(FileError::Io)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        hasher.update(chunk);
        size += n as u64;
        if chunk.contains(&0) {
            return Err(FileError::NotText("contains a NUL byte"));
        }
        pending.extend_from_slice(chunk);
        match std::str::from_utf8(&pending) {
            Ok(_) => pending.clear(),
            // An invalid sequence, not just one cut off at the chunk's end.
            Err(e) if e.error_len().is_some() => {
                return Err(FileError::NotText("is not valid UTF-8"));
            }
            Err(e) => {
                pending.drain(..e.valid_up_to());
            }
        }
    }
    if !pending.is_empty() {
        // The file ends in the middle of a character.
        return Err(FileError::NotText("is not valid UTF-8"));
    }
    Ok((hex(&hasher.finalize()), size))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write(root: &Path, rel: &str, bytes: &[u8]) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    /// A small two-job workflow, with files in the ignored places and empty
    /// run folders.
    fn workflow() -> TempDir {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        write(root, ".chiral/workflow.toml", b"name = \"demo\"\n");
        write(root, "global_params.json", b"{}\n");
        write(root, "01-prep/.chiral/job.toml", b"name = \"prep\"\n");
        write(root, "01-prep/run.sh", b"echo prep\n");
        write(root, "02-fit/.chiral/job.toml", b"name = \"fit\"\n");
        write(root, "02-fit/run.sh", b"echo fit\n");
        write(root, "02-fit/lib/model.py", b"x = 1\n");
        write(root, "input_files/sample.csv", b"a,b\n");
        write(root, "cwl/workflow.cwl", b"{}\n");
        write(root, "wdl/workflow.wdl", b"version 1.2\n");
        fs::create_dir_all(root.join("@complete/01-prep/outputs")).unwrap();
        fs::create_dir_all(root.join("01-prep/inputs")).unwrap();
        fs::create_dir_all(root.join("02-fit/outputs/deep")).unwrap();
        dir
    }

    fn hash(dir: &TempDir) -> String {
        hash_workflow(dir.path()).unwrap().hash
    }

    #[test]
    fn the_same_folder_always_gives_the_same_hash() {
        let dir = workflow();
        assert_eq!(hash(&dir), hash(&dir));
        // A copy elsewhere is the same workflow.
        assert_eq!(hash(&dir), hash(&workflow()));
    }

    #[test]
    fn the_order_files_were_written_in_does_not_matter() {
        let a = TempDir::new().unwrap();
        write(a.path(), "x/run.sh", b"1");
        write(a.path(), "a.txt", b"2");
        write(a.path(), "x/a.txt", b"3");
        let b = TempDir::new().unwrap();
        write(b.path(), "x/a.txt", b"3");
        write(b.path(), "a.txt", b"2");
        write(b.path(), "x/run.sh", b"1");
        assert_eq!(hash(&a), hash(&b));
    }

    #[test]
    fn changing_any_included_file_changes_the_hash() {
        let before = hash(&workflow());
        for rel in [
            ".chiral/workflow.toml",
            "global_params.json",
            "01-prep/run.sh",
            "02-fit/.chiral/job.toml",
            "02-fit/lib/model.py",
        ] {
            let dir = workflow();
            write(dir.path(), rel, b"changed\n");
            assert_ne!(hash(&dir), before, "{rel}");
        }
    }

    #[test]
    fn adding_removing_or_renaming_a_file_changes_the_hash() {
        let before = hash(&workflow());

        let added = workflow();
        write(added.path(), "02-fit/notes.md", b"");
        assert_ne!(hash(&added), before, "an empty file still counts");

        let removed = workflow();
        fs::remove_file(removed.path().join("02-fit/lib/model.py")).unwrap();
        assert_ne!(hash(&removed), before);

        let renamed = workflow();
        fs::rename(
            renamed.path().join("02-fit/lib/model.py"),
            renamed.path().join("02-fit/lib/model2.py"),
        )
        .unwrap();
        assert_ne!(hash(&renamed), before);
    }

    #[test]
    fn ignored_files_do_not_change_the_hash() {
        let before = hash(&workflow());
        for rel in [
            "input_files/sample.csv",
            "input_files/more/other.csv",
            "cwl/02-fit.cwl",
            "wdl/workflow.wdl",
            "wdl/inputs.json",
        ] {
            let dir = workflow();
            write(dir.path(), rel, b"changed\n");
            assert_eq!(hash(&dir), before, "{rel}");
        }
    }

    #[test]
    fn os_files_and_the_top_level_git_are_ignored() {
        let before = hash(&workflow());
        let dir = workflow();
        // Binary, so they would otherwise fail the hash.
        for rel in [
            ".DS_Store",
            "02-fit/.DS_Store",
            "Thumbs.db",
            "01-prep/lib/Thumbs.db",
            ".git/objects/78/98abcd",
        ] {
            write(dir.path(), rel, b"\x00\x01binary");
        }
        assert_eq!(hash(&dir), before);

        // A submodule's `.git` is a file.
        let submodule = workflow();
        write(submodule.path(), ".git", b"gitdir: ../.git/modules/wf\n");
        assert_eq!(hash(&submodule), before);
    }

    #[test]
    fn an_os_file_in_a_run_folder_is_still_refused() {
        // A run copies it too, and the job's dependents would receive it.
        for (rel, folder) in [
            ("02-fit/outputs/.DS_Store", "02-fit/outputs/"),
            ("@complete/Thumbs.db", "@complete/"),
        ] {
            let dir = workflow();
            write(dir.path(), rel, b"\x00\x01");
            let err = hash_workflow(dir.path()).unwrap_err();
            assert!(
                err.contains(&format!("files left in `{folder}`")),
                "{rel}: {err}"
            );
        }
    }

    #[test]
    fn os_names_are_ignored_only_as_files_and_git_only_at_the_top() {
        let dir = TempDir::new().unwrap();
        // A folder named `.DS_Store` is not one macOS made: hashed.
        write(dir.path(), "job/.DS_Store/notes.md", b"x\n");
        // A `.git` inside a job is not the workflow's repository: hashed.
        write(dir.path(), "job/.git/HEAD", b"ref: refs/heads/main\n");
        let paths: Vec<String> = hash_workflow(dir.path())
            .unwrap()
            .files
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(paths, vec!["job/.DS_Store/notes.md", "job/.git/HEAD"]);
    }

    #[test]
    fn only_the_exact_os_and_git_names_are_ignored() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), ".gitignore", b"outputs/\n");
        write(dir.path(), "job/.github/ci.yml", b"on: push\n");
        write(dir.path(), "job/DS_Store.md", b"notes\n");
        let paths: Vec<String> = hash_workflow(dir.path())
            .unwrap()
            .files
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(
            paths,
            vec![".gitignore", "job/.github/ci.yml", "job/DS_Store.md"]
        );
    }

    #[test]
    fn a_file_in_a_folder_a_run_fills_is_refused() {
        // A run copies these and uses what it finds, so leaving them out of
        // the hash would let them change unseen.
        for (rel, folder) in [
            ("@complete/02-fit/outputs/fit.json", "@complete/"),
            ("@complete/stray.txt", "@complete/"),
            ("01-prep/inputs/sample.csv", "01-prep/inputs/"),
            ("02-fit/outputs/fit.json", "02-fit/outputs/"),
            ("02-fit/outputs/deep/plot.png", "02-fit/outputs/"),
        ] {
            let dir = workflow();
            write(dir.path(), rel, b"x");
            let err = hash_workflow(dir.path()).unwrap_err();
            assert!(
                err.contains(&format!("files left in `{folder}`")),
                "{rel}: {err}"
            );
        }
    }

    #[test]
    fn empty_run_folders_are_fine() {
        // The fixture has empty `@complete/`, `inputs/` and `outputs/` folders.
        let dir = workflow();
        let paths: Vec<String> = hash_workflow(dir.path())
            .unwrap()
            .files
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert!(
            !paths
                .iter()
                .any(|p| p.contains("inputs") || p.contains("outputs"))
        );
    }

    #[test]
    fn only_a_jobs_own_inputs_and_outputs_are_run_folders() {
        let dir = TempDir::new().unwrap();
        for rel in [
            "inputs/top.txt",
            "outputs",
            "job/sub/outputs/kept.txt",
            "job/inputs",
        ] {
            write(dir.path(), rel, b"x");
        }
        let paths: Vec<String> = hash_workflow(dir.path())
            .unwrap()
            .files
            .into_iter()
            .map(|f| f.path)
            .collect();
        // A top-level `inputs/` folder and `outputs` file, a nested
        // `outputs/`, and a job's file called `inputs` are all hashed.
        assert_eq!(
            paths,
            vec![
                "inputs/top.txt",
                "job/inputs",
                "job/sub/outputs/kept.txt",
                "outputs"
            ]
        );
    }

    #[test]
    fn paths_are_slash_separated_and_sorted_by_bytes() {
        let dir = TempDir::new().unwrap();
        // No two names differ only in case: macOS and Windows folders usually
        // treat those as one file.
        write(dir.path(), "b/c/d.txt", b"");
        write(dir.path(), "C.txt", b"");
        write(dir.path(), "a.txt", b"");
        write(dir.path(), "b.txt", b"");
        let paths: Vec<String> = hash_workflow(dir.path())
            .unwrap()
            .files
            .into_iter()
            .map(|f| f.path)
            .collect();
        // Uppercase sorts before lowercase, and `.` (0x2e) before `/` (0x2f).
        assert_eq!(paths, vec!["C.txt", "a.txt", "b.txt", "b/c/d.txt"]);
    }

    #[test]
    fn line_endings_are_hashed_as_they_are() {
        let lf = TempDir::new().unwrap();
        write(lf.path(), "job/run.sh", b"echo hi\n");
        let crlf = TempDir::new().unwrap();
        write(crlf.path(), "job/run.sh", b"echo hi\r\n");
        assert_ne!(hash(&lf), hash(&crlf));
    }

    #[test]
    fn a_path_and_its_bytes_cannot_run_together() {
        let a = TempDir::new().unwrap();
        write(a.path(), "a", b"bc");
        let b = TempDir::new().unwrap();
        write(b.path(), "ab", b"c");
        assert_ne!(hash(&a), hash(&b));
    }

    /// The worked example in doc/format.md. Another implementation of the rule
    /// can check itself against these values.
    #[test]
    fn known_answer() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), ".chiral/workflow.toml", b"name = \"demo\"\n");
        write(dir.path(), "job/run.sh", b"echo hi\n");
        let result = hash_workflow(dir.path()).unwrap();
        assert_eq!(
            result.files,
            vec![
                HashedFile {
                    path: ".chiral/workflow.toml".to_string(),
                    sha256: KNOWN_WORKFLOW_TOML.to_string(),
                    size: 14,
                },
                HashedFile {
                    path: "job/run.sh".to_string(),
                    sha256: KNOWN_RUN_SH.to_string(),
                    size: 8,
                },
            ]
        );
        assert_eq!(result.hash, KNOWN_HASH);
    }

    // Computed with `shasum -a 256`, not with this module.
    const KNOWN_WORKFLOW_TOML: &str =
        "2364dc3e3b8f6ec3e7c237a77e86b3f85a06633f6d60cd78300dc62c639397d4";
    const KNOWN_RUN_SH: &str = "ab08508fdf5ca4da5c4995987bc41c56c048aaa5eeb046417ae4049b7d40286e";
    const KNOWN_HASH: &str =
        "sha256:bd9b431bb92f63c37ef8a84f9bff7935e1f3cfa73edd12fcfaea62136892fa01";

    #[test]
    fn a_job_named_like_an_excluded_folder_is_refused() {
        // Listed here rather than read from the constant, so a name dropped from
        // it fails this test.
        for name in ["input_files", "cwl", "wdl", ".git", "@complete"] {
            let dir = workflow();
            write(
                dir.path(),
                &format!("{name}/.chiral/job.toml"),
                b"name = \"x\"\n",
            );
            let err = hash_workflow(dir.path()).unwrap_err();
            assert!(err.contains(&format!("`{name}` is a job folder")), "{err}");
        }
    }

    #[test]
    fn a_file_that_is_not_text_is_refused() {
        for (bytes, why) in [
            (b"\x89PNG\r\n\x1a\n\x00\x00".to_vec(), "contains a NUL byte"),
            (b"caf\xe9\n".to_vec(), "is not valid UTF-8"),
            (
                b"ends mid-character \xe2\x82".to_vec(),
                "is not valid UTF-8",
            ),
        ] {
            let dir = workflow();
            write(dir.path(), "02-fit/model.bin", &bytes);
            let err = hash_workflow(dir.path()).unwrap_err();
            assert!(err.contains("02-fit/model.bin: only text files"), "{err}");
            assert!(err.contains(why), "{err}");
        }
    }

    #[test]
    fn a_binary_in_an_ignored_folder_is_fine() {
        let dir = workflow();
        let before = hash(&dir);
        write(
            dir.path(),
            "input_files/protein.pdb.gz",
            b"\x1f\x8b\x00\xff",
        );
        assert_eq!(hash(&dir), before);
    }

    #[test]
    fn utf8_text_is_accepted_even_when_a_character_spans_two_reads() {
        // Each `€` is three bytes, so one of them straddles the 64 KiB boundary.
        let text = "€".repeat(30_000);
        let dir = TempDir::new().unwrap();
        write(dir.path(), "job/notes.md", text.as_bytes());
        let result = hash_workflow(dir.path()).unwrap();
        assert_eq!(result.files[0].size, text.len() as u64);
    }

    #[test]
    fn a_reserved_name_is_matched_exactly() {
        // `CWL/` is not `cwl/`: it is hashed, and so may be a job, on every
        // platform, even where the folder lookup ignores case.
        // A fresh folder: on macOS the fixture's `cwl/` would be the same
        // folder as `CWL/`.
        let dir = TempDir::new().unwrap();
        write(dir.path(), "CWL/.chiral/job.toml", b"name = \"x\"\n");
        let paths: Vec<String> = hash_workflow(dir.path())
            .unwrap()
            .files
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert!(paths.contains(&"CWL/.chiral/job.toml".to_string()));
    }

    #[test]
    fn a_top_level_file_named_like_a_run_folder_is_hashed() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "@complete", b"x");
        write(dir.path(), "job/outputs", b"x");
        let paths: Vec<String> = hash_workflow(dir.path())
            .unwrap()
            .files
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(paths, vec!["@complete", "job/outputs"]);
    }

    #[test]
    fn a_missing_folder_or_a_file_is_refused() {
        let dir = workflow();
        assert!(hash_workflow(&dir.path().join("nope")).is_err());
        assert!(hash_workflow(&dir.path().join("global_params.json")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_refused_rather_than_followed_or_skipped() {
        let dir = workflow();
        std::os::unix::fs::symlink(
            dir.path().join("01-prep/run.sh"),
            dir.path().join("02-fit/link.sh"),
        )
        .unwrap();
        let err = hash_workflow(dir.path()).unwrap_err();
        // Named relative to the workflow, like every other refusal.
        assert!(err.starts_with("02-fit/link.sh: symbolic links"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_in_a_run_folder_is_refused() {
        let dir = workflow();
        std::os::unix::fs::symlink("/nowhere", dir.path().join("02-fit/outputs/link")).unwrap();
        let err = hash_workflow(dir.path()).unwrap_err();
        assert!(err.contains("files left in `02-fit/outputs/`"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_in_an_ignored_folder_is_not_looked_at() {
        let dir = workflow();
        let before = hash(&dir);
        std::os::unix::fs::symlink("/nowhere", dir.path().join("input_files/link")).unwrap();
        assert_eq!(hash(&dir), before);
    }
}
