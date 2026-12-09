//! The documents the repository holds: files found by walking it, and the
//! fenced code blocks of its Markdown.
//!
//! # Owns
//!
//! Finding candidate documents, so a new fixture or manual example is covered
//! with no list to edit.
//!
//! # Not here
//!
//! Deciding which candidates flusso accepts: each test crate asks its own
//! loader, and skips what it refuses.

use std::path::{Path, PathBuf};

/// Directories the walk never enters: version control, build output and
/// installed packages hold no document flusso's own tree wrote.
const SKIPPED_DIRECTORIES: &[&str] = &[".git", "target", "node_modules"];

/// One candidate document.
#[derive(Debug, Clone)]
pub struct Document {
    /// Where it came from: a path relative to the repository root, with the
    /// line of a fenced block's opening fence.
    pub origin: String,
    /// Its text.
    pub text: String,
}

/// The repository root.
#[must_use]
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every file under the repository root whose name ends with one of
/// `suffixes`, in path order.
///
/// # Panics
///
/// When a directory or a matching file cannot be read: a corpus silently cut
/// short would pass for a checked one.
#[must_use]
pub fn files(suffixes: &[&str]) -> Vec<Document> {
    let root = repo_root();
    let mut paths = Vec::new();
    collect_paths(&root, &mut paths);
    paths.sort();
    paths
        .into_iter()
        .filter(|path| {
            let name = path.file_name().and_then(|name| name.to_str());
            name.is_some_and(|name| suffixes.iter().any(|suffix| name.ends_with(suffix)))
        })
        .map(|path| Document {
            origin: relative(&root, &path),
            text: std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("reading {}: {error}", path.display())),
        })
        .collect()
}

/// Every fenced block of the repository's Markdown files whose info string
/// starts with one of `languages`, with the fence's indentation removed.
///
/// # Panics
///
/// As [`files`].
#[must_use]
pub fn fenced_blocks(languages: &[&str]) -> Vec<Document> {
    files(&[".md"])
        .iter()
        .flat_map(|file| blocks_of(file, languages))
        .collect()
}

fn blocks_of(file: &Document, languages: &[&str]) -> Vec<Document> {
    let mut blocks = Vec::new();
    let mut open: Option<(usize, usize, Vec<&str>)> = None;
    for (number, line) in file.text.lines().enumerate() {
        let indent = line.len() - line.trim_start().len();
        let Some(info) = line.trim_start().strip_prefix("```") else {
            if let Some((_, fence_indent, lines)) = &mut open {
                lines.push(line.get((*fence_indent).min(indent)..).unwrap_or(""));
            }
            continue;
        };
        match open.take() {
            Some((opened_at, _, lines)) => blocks.push(Document {
                origin: format!("{}:{opened_at}", file.origin),
                text: lines.join("\n") + "\n",
            }),
            None => {
                let language = info
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .next()
                    .unwrap_or("");
                if languages.contains(&language) {
                    open = Some((number + 1, indent, Vec::new()));
                }
            }
        }
    }
    blocks
}

fn collect_paths(directory: &Path, paths: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("listing {}: {error}", directory.display()));
    for entry in entries {
        let entry =
            entry.unwrap_or_else(|error| panic!("listing {}: {error}", directory.display()));
        let path = entry.path();
        let file_type = entry
            .file_type()
            .unwrap_or_else(|error| panic!("reading the type of {}: {error}", path.display()));
        if file_type.is_file() {
            paths.push(path);
            continue;
        }
        let skipped = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| SKIPPED_DIRECTORIES.contains(&name));
        if file_type.is_dir() && !skipped {
            collect_paths(&path, paths);
        }
    }
}

fn relative(root: &Path, path: &Path) -> String {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    path.strip_prefix(&root)
        .unwrap_or(&path)
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fenced_block_is_read_without_its_fence_or_its_indentation() {
        let file = Document {
            origin: "page.md".to_owned(),
            text: "intro\n\n  ```toml title=x\n  [source]\n    type = \"postgres\"\n  ```\n\n```yaml\nversion: 1\n```\n```rust\nfn f() {}\n```\n".to_owned(),
        };

        let blocks = blocks_of(&file, &["toml", "yaml"]);

        let texts: Vec<&str> = blocks.iter().map(|block| block.text.as_str()).collect();
        assert_eq!(texts, ["[source]\n  type = \"postgres\"\n", "version: 1\n"]);
        assert_eq!(
            blocks.first().map(|block| block.origin.as_str()),
            Some("page.md:3")
        );
    }

    #[test]
    fn the_walk_finds_this_crate_and_skips_build_output() {
        let manifests = files(&["Cargo.toml"]);

        assert!(
            manifests
                .iter()
                .any(|file| file.origin == "dev/schema-check/Cargo.toml")
        );
        assert!(
            manifests
                .iter()
                .all(|file| !file.origin.starts_with("target/"))
        );
    }
}
