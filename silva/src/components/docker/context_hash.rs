//! Content hash of a local app's Docker build context.
//!
//! `ensure_local_app_images` records this hash on the image it builds (see
//! [`APP_HASH_LABEL`]) and rebuilds when the folder no longer hashes to it.
//!
//! The hash covers the files Docker would receive: everything under the folder
//! except what `.dockerignore` excludes. `Dockerfile` and `.dockerignore` are
//! always covered, as Docker always sends them. Hashing a different file set
//! than the build uses would either rebuild on every run or miss a change.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};
use sha2::{Digest, Sha256};

/// Image label that carries the build-context hash.
pub const APP_HASH_LABEL: &str = "org.chiral.silva.app-hash";

/// One `.dockerignore` line.
struct Pattern {
    matcher: GlobMatcher,
    /// A leading `!` re-includes what earlier patterns excluded.
    negated: bool,
}

/// The parsed `.dockerignore` of a build context.
struct IgnoreRules {
    patterns: Vec<Pattern>,
}

impl IgnoreRules {
    fn parse(text: &str) -> Self {
        let mut patterns = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (negated, body) = match line.strip_prefix('!') {
                Some(rest) => (true, rest.trim()),
                None => (false, line),
            };
            // Docker cleans the pattern and anchors it at the context root.
            let body = body.trim_start_matches('/').trim_end_matches('/');
            if body.is_empty() {
                continue;
            }
            // `*` and `?` stop at `/`; only `**` crosses directories.
            let Ok(glob) = GlobBuilder::new(body).literal_separator(true).build() else {
                continue;
            };
            patterns.push(Pattern {
                matcher: glob.compile_matcher(),
                negated,
            });
        }
        Self { patterns }
    }

    /// Whether the file at `rel` (relative, `/`-separated) is excluded.
    ///
    /// The last pattern matching the path or any parent directory wins, as in Docker.
    fn is_ignored(&self, rel: &str) -> bool {
        let mut ignored = false;
        for p in &self.patterns {
            if matches_self_or_parent(&p.matcher, rel) {
                ignored = !p.negated;
            }
        }
        ignored
    }

    fn has_exceptions(&self) -> bool {
        self.patterns.iter().any(|p| p.negated)
    }
}

fn matches_self_or_parent(matcher: &GlobMatcher, rel: &str) -> bool {
    if matcher.is_match(rel) {
        return true;
    }
    let mut end = rel.len();
    while let Some(i) = rel[..end].rfind('/') {
        if matcher.is_match(&rel[..i]) {
            return true;
        }
        end = i;
    }
    false
}

/// Hashes the build context rooted at `context` and returns it as lowercase hex.
///
/// Covers each file's relative path and contents (symlinks: their target) in
/// sorted order, so the result does not depend on directory-listing order or
/// timestamps.
pub fn hash_build_context(context: &Path) -> io::Result<String> {
    let rules = match fs::read_to_string(context.join(".dockerignore")) {
        Ok(text) => IgnoreRules::parse(&text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => IgnoreRules::parse(""),
        Err(e) => return Err(e),
    };

    let mut files = Vec::new();
    collect(context, context, &rules, &mut files)?;
    files.sort();

    let mut hasher = Sha256::new();
    for (rel, path) in &files {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(path)?;
            hasher.update(b"L\0");
            hasher.update(rel.as_bytes());
            hasher.update(b"\0");
            hasher.update(target.to_string_lossy().as_bytes());
        } else {
            hasher.update(b"F\0");
            hasher.update(rel.as_bytes());
            hasher.update(b"\0");
            hasher.update(meta.len().to_le_bytes());
            io::copy(&mut fs::File::open(path)?, &mut hasher)?;
        }
        hasher.update(b"\0");
    }

    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn collect(
    root: &Path,
    dir: &Path,
    rules: &IgnoreRules,
    out: &mut Vec<(String, PathBuf)>,
) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(io::Error::other)?
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let always_sent = rel == "Dockerfile" || rel == ".dockerignore";
        let ignored = !always_sent && rules.is_ignored(&rel);

        if entry.file_type()?.is_dir() {
            // An excluded directory can only hold re-included files when an
            // exception pattern exists, so otherwise skip the walk.
            if ignored && !rules.has_exceptions() {
                continue;
            }
            collect(root, &path, rules, out)?;
        } else if !ignored {
            out.push((rel, path));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str, body: &str) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }

    fn app() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "Dockerfile", "FROM ubuntu:latest\n");
        write(d.path(), "scripts/run.sh", "echo hi\n");
        d
    }

    #[test]
    fn unchanged_folder_hashes_identically() {
        let d = app();
        assert_eq!(
            hash_build_context(d.path()).unwrap(),
            hash_build_context(d.path()).unwrap()
        );
    }

    #[test]
    fn editing_the_dockerfile_changes_the_hash() {
        let d = app();
        let before = hash_build_context(d.path()).unwrap();
        write(d.path(), "Dockerfile", "FROM ubuntu:22.04\n");
        assert_ne!(before, hash_build_context(d.path()).unwrap());
    }

    #[test]
    fn editing_a_nested_file_changes_the_hash() {
        let d = app();
        let before = hash_build_context(d.path()).unwrap();
        write(d.path(), "scripts/run.sh", "echo bye\n");
        assert_ne!(before, hash_build_context(d.path()).unwrap());
    }

    #[test]
    fn adding_or_renaming_a_file_changes_the_hash() {
        let d = app();
        let before = hash_build_context(d.path()).unwrap();
        fs::rename(
            d.path().join("scripts/run.sh"),
            d.path().join("scripts/go.sh"),
        )
        .unwrap();
        let renamed = hash_build_context(d.path()).unwrap();
        assert_ne!(before, renamed);
        write(d.path(), "extra.txt", "x");
        assert_ne!(renamed, hash_build_context(d.path()).unwrap());
    }

    #[test]
    fn content_moving_between_files_changes_the_hash() {
        let a = tempfile::tempdir().unwrap();
        write(a.path(), "a", "xy");
        write(a.path(), "b", "z");
        let b = tempfile::tempdir().unwrap();
        write(b.path(), "a", "x");
        write(b.path(), "b", "yz");
        assert_ne!(
            hash_build_context(a.path()).unwrap(),
            hash_build_context(b.path()).unwrap()
        );
    }

    #[test]
    fn ignored_files_do_not_affect_the_hash() {
        let d = app();
        write(d.path(), ".dockerignore", "*.log\nweights/\n/notes.md\n");
        let before = hash_build_context(d.path()).unwrap();
        write(d.path(), "debug.log", "noise");
        write(d.path(), "weights/model.bin", "big");
        write(d.path(), "notes.md", "scratch");
        assert_eq!(before, hash_build_context(d.path()).unwrap());
        // `*` does not cross `/`, so a nested log is not covered by `*.log`.
        write(d.path(), "scripts/debug.log", "noise");
        assert_ne!(before, hash_build_context(d.path()).unwrap());
    }

    #[test]
    fn exception_patterns_reinclude_files() {
        let d = app();
        write(d.path(), ".dockerignore", "data/**\n!data/keep.txt\n");
        write(d.path(), "data/keep.txt", "1");
        write(d.path(), "data/drop.txt", "1");
        let before = hash_build_context(d.path()).unwrap();
        write(d.path(), "data/drop.txt", "2");
        assert_eq!(before, hash_build_context(d.path()).unwrap());
        write(d.path(), "data/keep.txt", "2");
        assert_ne!(before, hash_build_context(d.path()).unwrap());
    }

    #[test]
    fn dockerfile_is_covered_even_when_ignored() {
        let d = app();
        write(d.path(), ".dockerignore", "Dockerfile\n");
        let before = hash_build_context(d.path()).unwrap();
        write(d.path(), "Dockerfile", "FROM ubuntu:22.04\n");
        assert_ne!(before, hash_build_context(d.path()).unwrap());
    }

    #[test]
    fn editing_dockerignore_changes_the_hash() {
        let d = app();
        let before = hash_build_context(d.path()).unwrap();
        write(d.path(), ".dockerignore", "*.log\n");
        assert_ne!(before, hash_build_context(d.path()).unwrap());
    }
}
