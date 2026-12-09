//! The documents the repository holds: its files as git lists them, and the
//! fenced code blocks of its Markdown.
//!
//! ```
//! use schema_check::{Candidates, Document};
//!
//! // In a suite the two lists are `corpus::files` and `corpus::fenced_blocks`.
//! let files = [Document { origin: "dev/users.schema.yml".to_owned(), text: "version: 1".to_owned() }];
//! let blocks = [Document { origin: "docs/page.md:12".to_owned(), text: "- keyword: email".to_owned() }];
//! let candidates = Candidates {
//!     files: &files,
//!     blocks: &blocks,
//!     whole_file: &|path| path.ends_with(".schema.yml"),
//!     whole_block: &|text| text.starts_with("- "),
//! };
//! let loads = |text: &str| match text.starts_with("version") {
//!     true => Ok(()),
//!     false => Err("no version".to_owned()),
//! };
//! let completions = |text: &str| vec![format!("version: 1\nfields:\n{text}")];
//!
//! let sorted = candidates.sorted(&loads, &completions);
//!
//! assert_eq!(sorted.accepted.len(), 2);
//! assert_eq!(sorted.unexplained(&[]), None);
//! ```
//!
//! # Owns
//!
//! Finding candidate documents, so a new fixture or manual example is covered
//! with no list to edit, and accounting for each: accepted, refused although
//! it is meant to load ([`Sorted::refused`]), or not a document of this kind.
//!
//! # Not here
//!
//! Deciding which candidates flusso accepts: each test crate asks its own
//! loader.

use std::path::{Path, PathBuf};
use std::process::Command;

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

/// Every path git lists under the repository root, tracked or new and not
/// ignored, in path order.
///
/// Git's list, not the directory tree: a checkout holds other trees (build
/// output, other worktrees) whose files are not the repository's.
///
/// # Panics
///
/// When git cannot list the root (no `git`, or a copy of the sources that is
/// no checkout). The corpus is then unknown, and a suite that ran on an empty
/// one would pass for a checked one.
fn listed_paths() -> Vec<String> {
    let root = repo_root();
    let listed = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
        .unwrap_or_else(|error| panic!("the corpus is what `git ls-files` lists: {error}"));
    assert!(
        listed.status.success(),
        "the corpus is what `git ls-files` lists, and {} is no git checkout: {}",
        root.display(),
        String::from_utf8_lossy(&listed.stderr)
    );
    let mut paths: Vec<String> = String::from_utf8_lossy(&listed.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// Every listed file whose name ends with one of `suffixes`, in path order.
/// A listed path that is no file now (deleted and not yet committed, another
/// repository's directory) is left out.
///
/// # Panics
///
/// When git cannot list the repository, or a matching file cannot be read: a
/// corpus silently cut short would pass for a checked one.
#[must_use]
pub fn files(suffixes: &[&str]) -> Vec<Document> {
    let root = repo_root();
    listed_paths()
        .into_iter()
        .filter(|path| suffixes.iter().any(|suffix| path.ends_with(suffix)))
        .filter(|path| root.join(path).is_file())
        .map(|path| Document {
            text: std::fs::read_to_string(root.join(&path))
                .unwrap_or_else(|error| panic!("reading {path}: {error}")),
            origin: path,
        })
        .collect()
}

/// A file the bump pull request writes from commit subjects: no page of the
/// manual, and CI's change classifier runs no test for a change to one.
const CHANGELOG: &str = "CHANGELOG.md";

/// Every fenced block of the repository's Markdown files whose info string
/// starts with one of `languages`, with the fence's indentation removed. A
/// changelog is left out.
///
/// # Panics
///
/// As [`files`].
#[must_use]
pub fn fenced_blocks(languages: &[&str]) -> Vec<Document> {
    files(&[".md"])
        .iter()
        .filter(|file| file.origin.rsplit('/').next() != Some(CHANGELOG))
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

/// The documents one loader may be given, and which of them are meant to
/// load as they stand.
#[derive(Clone, Copy)]
pub struct Candidates<'a> {
    /// Files, from [`files`].
    pub files: &'a [Document],
    /// Markdown blocks, from [`fenced_blocks`].
    pub blocks: &'a [Document],
    /// Whether a file of this path is one the loader is meant to load (a
    /// `flusso.toml`), as opposed to another file of the same format.
    pub whole_file: &'a dyn Fn(&str) -> bool,
    /// Whether a block of this text is meant to load, whole or completed, as
    /// opposed to text of the same language written for something else.
    pub whole_block: &'a dyn Fn(&str) -> bool,
}

impl std::fmt::Debug for Candidates<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Candidates")
            .field("files", &self.files.len())
            .field("blocks", &self.blocks.len())
            .finish_non_exhaustive()
    }
}

/// A document meant to load that the loader refuses.
#[derive(Debug, Clone)]
pub struct Refused {
    /// The document.
    pub document: Document,
    /// Why the loader refuses it.
    pub reason: String,
}

/// A refused document that is meant to be refused.
#[derive(Debug, Clone, Copy)]
pub struct OnPurpose {
    /// The path of the file, or of the Markdown file holding the block.
    pub path: &'static str,
    /// Text the block holds, telling it from the page's other blocks; empty
    /// for a file.
    pub holding: &'static str,
    /// Why it is there although the loader refuses it.
    pub reason: &'static str,
}

/// What became of every candidate.
#[derive(Debug, Default)]
pub struct Sorted {
    /// What the loader accepts: files and blocks as written, and fragments
    /// completed into a whole document.
    pub accepted: Vec<Document>,
    /// Whole files and whole blocks the loader refuses.
    pub refused: Vec<Refused>,
    /// Blocks that are not the loader's kind and that no completion turns
    /// into a document, by origin.
    pub fragments: Vec<String>,
    /// How many files of the format are not the loader's kind and do not load.
    pub other_files: usize,
}

impl Candidates<'_> {
    /// Asks `loads` about every candidate. A block the loader refuses as
    /// written is tried as each of its `completions`.
    #[must_use]
    pub fn sorted(
        &self,
        loads: &dyn Fn(&str) -> Result<(), String>,
        completions: &dyn Fn(&str) -> Vec<String>,
    ) -> Sorted {
        let mut sorted = Sorted::default();
        for file in self.files {
            match loads(&file.text) {
                Ok(()) => sorted.accepted.push(file.clone()),
                Err(reason) if (self.whole_file)(&file.origin) => sorted.refused.push(Refused {
                    document: file.clone(),
                    reason,
                }),
                Err(_) => sorted.other_files += 1,
            }
        }
        for block in self.blocks {
            let reason = match loads(&block.text) {
                Ok(()) => {
                    sorted.accepted.push(block.clone());
                    continue;
                }
                Err(reason) => reason,
            };
            let completions = completions(&block.text);
            let verdicts: Vec<Result<(), String>> =
                completions.iter().map(|text| loads(text)).collect();
            let loaded = verdicts.iter().position(Result::is_ok);
            match loaded.and_then(|position| completions.get(position)) {
                Some(text) => sorted.accepted.push(Document {
                    origin: format!("{} (completed)", block.origin),
                    text: text.clone(),
                }),
                None if (self.whole_block)(&block.text) => sorted.refused.push(Refused {
                    document: block.clone(),
                    // A fragment's own refusal says only that it is one; its
                    // first completion's says what is wrong with it.
                    reason: verdicts.into_iter().find_map(Result::err).unwrap_or(reason),
                }),
                None => sorted.fragments.push(block.origin.clone()),
            }
        }
        sorted
    }
}

impl Sorted {
    /// Every refused document `on_purpose` does not name, and every entry of
    /// `on_purpose` that names none, or `None` when the two lists are equal.
    #[must_use]
    pub fn unexplained(&self, on_purpose: &[OnPurpose]) -> Option<String> {
        let names = |entry: &OnPurpose, refused: &Refused| {
            let path = refused.document.origin.split(".md:").next().unwrap_or("");
            let is_block = refused.document.origin.contains(".md:");
            let path = if is_block {
                format!("{path}.md")
            } else {
                path.to_owned()
            };
            path == entry.path && (!is_block || refused.document.text.contains(entry.holding))
        };
        let unnamed: Vec<String> = self
            .refused
            .iter()
            .filter(|refused| !on_purpose.iter().any(|entry| names(entry, refused)))
            .map(|refused| {
                format!(
                    "  {}: {}",
                    refused.document.origin,
                    one_line(&refused.reason)
                )
            })
            .collect();
        let unused: Vec<String> = on_purpose
            .iter()
            .filter(|entry| !self.refused.iter().any(|refused| names(entry, refused)))
            .map(|entry| format!("  {} {:?}", entry.path, entry.holding))
            .collect();
        let mut report = String::new();
        if !unnamed.is_empty() {
            report.push_str(&format!(
                "meant to load, and the loader refuses them (fix the document, or name it as \
                 refused on purpose):\n{}\n",
                unnamed.join("\n")
            ));
        }
        if !unused.is_empty() {
            report.push_str(&format!(
                "named as refused on purpose, and no refused document matches:\n{}\n",
                unused.join("\n")
            ));
        }
        (!report.is_empty()).then_some(report)
    }

    /// One line per kind of candidate with its count, then the origin of each
    /// fragment left out, for a test's output.
    #[must_use]
    pub fn summary(&self) -> String {
        let blocks = |documents: &[Document]| {
            documents
                .iter()
                .filter(|document| document.origin.contains(".md:"))
                .count()
        };
        let accepted_blocks = blocks(&self.accepted);
        format!(
            "{} accepted: {} files, {} Markdown blocks ({} of them completed); {} meant to load \
             and refused; {} other files of the format; {} Markdown blocks of another kind left \
             out:\n  {}",
            self.accepted.len(),
            self.accepted.len() - accepted_blocks,
            accepted_blocks,
            self.accepted
                .iter()
                .filter(|document| document.origin.ends_with("(completed)"))
                .count(),
            self.refused.len(),
            self.other_files,
            self.fragments.len(),
            self.fragments.join("\n  ")
        )
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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
    fn the_listing_finds_this_crate_and_no_build_output() {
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

    fn document(origin: &str, text: &str) -> Document {
        Document {
            origin: origin.to_owned(),
            text: text.to_owned(),
        }
    }

    fn loads(text: &str) -> Result<(), String> {
        match text.contains("good") {
            true => Ok(()),
            false => Err("not good".to_owned()),
        }
    }

    #[test]
    fn a_refused_whole_document_is_unexplained_until_it_is_named() {
        let files = [
            document("a/flusso.toml", "good"),
            document("b/flusso.toml", "bad"),
            document("Cargo.toml", "another kind"),
        ];
        let blocks = [
            document("page.md:3", "whole and bad"),
            document("page.md:9", "half"),
            document("page.md:20", "fragment"),
        ];
        let candidates = Candidates {
            files: &files,
            blocks: &blocks,
            whole_file: &|path| path.ends_with("flusso.toml"),
            whole_block: &|text| text.contains("whole"),
        };
        let completions = |text: &str| match text {
            "half" => vec!["half made good".to_owned()],
            _ => Vec::new(),
        };

        let sorted = candidates.sorted(&loads, &completions);

        let origins: Vec<&str> = sorted.accepted.iter().map(|d| d.origin.as_str()).collect();
        assert_eq!(origins, ["a/flusso.toml", "page.md:9 (completed)"]);
        assert_eq!(sorted.fragments, ["page.md:20"]);
        assert_eq!(sorted.other_files, 1);
        let unexplained = sorted.unexplained(&[]).unwrap_or_default();
        assert!(unexplained.contains("b/flusso.toml"), "{unexplained}");
        assert!(unexplained.contains("page.md:3"), "{unexplained}");
        let named = [
            OnPurpose {
                path: "b/flusso.toml",
                holding: "",
                reason: "a test",
            },
            OnPurpose {
                path: "page.md",
                holding: "whole and",
                reason: "a test",
            },
        ];
        assert_eq!(sorted.unexplained(&named), None);
        let stale = OnPurpose {
            path: "gone.toml",
            holding: "",
            reason: "a test",
        };
        let with_stale = [named[0], named[1], stale];
        assert!(
            sorted
                .unexplained(&with_stale)
                .unwrap_or_default()
                .contains("gone.toml")
        );
    }
}
