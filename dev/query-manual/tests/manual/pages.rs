//! The guard: every Rust block of a query manual page (`docs/src/query/*.md`)
//! is an include of an example this binary compiles.
//!
//! A block passes when each of its lines is blank or an
//! `{{#include ../../../dev/query-manual/tests/manual/<page>.rs:<anchor>}}` whose
//! file holds that anchor. A block that cannot be compiled is named in
//! [`ALLOWED`] with its reason. The other direction holds too: every anchor in
//! the example files is included by a page, or is the plugin's copy
//! ([`PLUGIN_COPIES`]), kept equal to the skill's text.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// A Rust block that stays plain text, found by its page and first line.
struct Allowed {
    page: &'static str,
    first_line: &'static str,
    why: &'static str,
}

const ALLOWED: &[Allowed] = &[
    Allowed {
        page: "binding.md",
        first_line: "impl User {",
        why: "what the derive generates for a root, written as signatures without bodies",
    },
    Allowed {
        page: "binding.md",
        first_line: "pub mod flusso_user_query {",
        why: "the module the derive generates, written as signatures without bodies",
    },
    Allowed {
        page: "binding.md",
        first_line: "const _: () = {",
        why: "the const check the derive generates, with the resolved subtree elided",
    },
    Allowed {
        page: "results-and-escape-hatch.md",
        first_line: "pub struct SearchResponse<T> {",
        why: "the shape of the client's own response types, not code a reader writes",
    },
];

/// A plugin skill block that repeats an anchored example verbatim.
struct PluginCopy {
    skill: &'static str,
    block: usize,
    example: &'static str,
    anchor: &'static str,
}

const PLUGIN_COPIES: &[PluginCopy] = &[PluginCopy {
    skill: "plugin/skills/flusso-query/maps.md",
    block: 0,
    example: "maps.rs",
    anchor: "plugin",
}];

const INCLUDE_PREFIX: &str = "{{#include ../../../dev/query-manual/tests/manual/";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/manual")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// A fenced block: its info string, the line its opening fence is on, its lines.
struct Block {
    info: String,
    line: usize,
    body: Vec<String>,
}

impl Block {
    fn is_rust(&self) -> bool {
        self.info == "rust" || self.info.starts_with("rust,")
    }

    fn first_line(&self) -> &str {
        self.body
            .iter()
            .map(|line| line.trim())
            .find(|line| !line.is_empty())
            .unwrap_or("")
    }
}

/// Every fenced block of a markdown text, indented ones (inside a list) included.
fn blocks(text: &str) -> Vec<Block> {
    let mut found = Vec::new();
    let mut open: Option<(String, Block)> = None;
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        match open.take() {
            None => {
                if let Some(info) = trimmed.strip_prefix("```") {
                    let indent = line.len() - trimmed.len();
                    let block = Block {
                        info: info.trim().to_owned(),
                        line: index + 1,
                        body: Vec::new(),
                    };
                    open = Some((" ".repeat(indent), block));
                }
            }
            Some((indent, mut block)) => {
                if trimmed.starts_with("```") {
                    found.push(block);
                } else {
                    block.body.push(
                        line.strip_prefix(indent.as_str())
                            .unwrap_or(line)
                            .to_owned(),
                    );
                    open = Some((indent, block));
                }
            }
        }
    }
    assert!(open.is_none(), "a fenced block is never closed");
    found
}

/// The anchors an example file declares.
fn anchors(text: &str) -> BTreeSet<String> {
    let mut opened = BTreeSet::new();
    let mut closed = BTreeSet::new();
    for line in text.lines() {
        if let Some(name) = line.trim().strip_prefix("// ANCHOR: ") {
            opened.insert(name.to_owned());
        } else if let Some(name) = line.trim().strip_prefix("// ANCHOR_END: ") {
            closed.insert(name.to_owned());
        }
    }
    assert_eq!(opened, closed, "every anchor is closed, once");
    opened
}

/// The text between an anchor's two lines, as mdBook includes it.
fn anchored(text: &str, anchor: &str) -> String {
    text.split(&format!("// ANCHOR: {anchor}\n"))
        .nth(1)
        .and_then(|rest| rest.split(&format!("// ANCHOR_END: {anchor}")).next())
        .unwrap_or_else(|| panic!("no anchor `{anchor}`"))
        .to_owned()
}

/// The manual pages, by file name, each with its Rust blocks.
fn pages() -> Vec<(String, Vec<Block>)> {
    let dir = repo().join("docs/src/query");
    let mut pages: Vec<(String, Vec<Block>)> = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let rust = blocks(&read(&path))
                .into_iter()
                .filter(Block::is_rust)
                .collect();
            (name, rust)
        })
        .collect();
    pages.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(
        pages.len() >= 16,
        "the query manual's pages are where this guard looks"
    );
    pages
}

/// Every include of every Rust block: (page, line, example file, anchor).
fn includes() -> Vec<(String, usize, String, String)> {
    let mut found = Vec::new();
    for (page, blocks) in pages() {
        for block in blocks {
            for line in &block.body {
                let Some(rest) = line.trim().strip_prefix(INCLUDE_PREFIX) else {
                    continue;
                };
                let target = rest.strip_suffix("}}").unwrap_or(rest);
                let (file, anchor) = target.split_once(':').unwrap_or((target, ""));
                found.push((page.clone(), block.line, file.to_owned(), anchor.to_owned()));
            }
        }
    }
    found
}

#[test]
fn every_rust_block_is_a_compiled_example() {
    let mut problems = Vec::new();
    for (page, blocks) in pages() {
        for block in &blocks {
            if ALLOWED
                .iter()
                .any(|allowed| allowed.page == page && allowed.first_line == block.first_line())
            {
                continue;
            }
            let lines: Vec<&str> = block.body.iter().map(|line| line.trim()).collect();
            let plain: Vec<&&str> = lines
                .iter()
                .filter(|line| !line.is_empty() && !line.starts_with(INCLUDE_PREFIX))
                .collect();
            if !plain.is_empty() || lines.iter().all(|line| line.is_empty()) {
                problems.push(format!(
                    "{page}:{}: a Rust block that is not an include of a compiled example; move it \
                     into dev/query-manual/tests/manual/ and include it by anchor (or, if it \
                     cannot compile, add it to ALLOWED with its reason)",
                    block.line
                ));
            }
        }
    }
    for (page, line, file, anchor) in includes() {
        let path = examples_dir().join(&file);
        if !path.is_file() || file.contains('/') {
            problems.push(format!(
                "{page}:{line}: includes `{file}`, not a file of tests/manual/"
            ));
        } else if !anchors(&read(&path)).contains(&anchor) {
            problems.push(format!("{page}:{line}: `{file}` has no anchor `{anchor}`"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn every_allowed_block_is_still_on_its_page() {
    let pages = pages();
    for allowed in ALLOWED {
        assert!(!allowed.why.is_empty());
        let on_page = pages.iter().any(|(page, blocks)| {
            page == allowed.page
                && blocks
                    .iter()
                    .any(|block| block.first_line() == allowed.first_line)
        });
        assert!(
            on_page,
            "ALLOWED names a block `{}` that {} no longer has: remove the entry",
            allowed.first_line, allowed.page
        );
    }
}

#[test]
fn every_example_is_on_a_page() {
    let included: BTreeSet<(String, String)> = includes()
        .into_iter()
        .map(|(_, _, file, anchor)| (file, anchor))
        .collect();
    let mut orphans = Vec::new();
    for entry in std::fs::read_dir(examples_dir()).unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        for anchor in anchors(&read(&path)) {
            let copied = PLUGIN_COPIES
                .iter()
                .any(|copy| copy.example == file && copy.anchor == anchor);
            if !copied && !included.contains(&(file.clone(), anchor.clone())) {
                orphans.push(format!("{file}:{anchor}"));
            }
        }
    }
    assert!(
        orphans.is_empty(),
        "anchors no page includes (drop them, or include them): {}",
        orphans.join(", ")
    );
}

#[test]
fn every_page_example_file_is_named_for_its_page() {
    for (page, _, file, _) in includes() {
        let expected = format!("{}.rs", page.trim_end_matches(".md").replace('-', "_"));
        assert_eq!(file, expected, "{page} includes another page's examples");
    }
}

#[test]
fn the_plugin_map_example_is_the_tested_one() {
    for copy in PLUGIN_COPIES {
        let tested = anchored(&read(&examples_dir().join(copy.example)), copy.anchor);
        let skill = read(&repo().join(copy.skill));
        let block = blocks(&skill)
            .into_iter()
            .filter(Block::is_rust)
            .nth(copy.block)
            .unwrap_or_else(|| panic!("{} has no Rust block {}", copy.skill, copy.block));
        let text: String = block.body.iter().map(|line| format!("{line}\n")).collect();
        assert_eq!(
            text, tested,
            "{}'s example drifted from {}:{}",
            copy.skill, copy.example, copy.anchor
        );
    }
}

#[test]
fn the_guard_reads_fences_inside_lists_and_finds_rust_alone() {
    let text = "intro\n\n```rust\nlet a = 1;\n```\n\n- item\n\n  ```rust,ignore\n  let b = 2;\n  ```\n\n```toml\nx = 1\n```\n";
    let rust: Vec<Block> = blocks(text).into_iter().filter(Block::is_rust).collect();
    assert_eq!(rust.len(), 2);
    assert_eq!(rust[0].body, ["let a = 1;"]);
    assert_eq!(rust[1].body, ["let b = 2;"]);
    assert_eq!(rust[1].line, 9);
}
