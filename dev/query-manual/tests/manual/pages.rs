//! The guard: every Rust block of a query manual page (any `.md` under
//! `docs/src/query/`) is an include of an example this binary compiles.
//!
//! Code blocks are found as mdBook finds them: parsed with `pulldown-cmark`,
//! fenced with backticks or tildes, at any depth (a list, a blockquote). A
//! block is Rust when the first token of its info string, split on `,` and
//! whitespace, is `rust` or `rs` in any case. It passes when each of its lines
//! is blank or an `{{#include ../../../dev/query-manual/tests/manual/<file>.rs:<anchor>}}`
//! whose file holds that anchor. A block that cannot be compiled is named in
//! [`ALLOWED`] by its page and the hash of its whole text, with its reason.
//! The other direction holds too: every anchor in the example files is
//! included by a page, or is a plugin copy ([`PLUGIN_COPIES`]), kept equal to
//! the skill's text.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};

/// A Rust block that stays plain text: its page (relative to
/// `docs/src/query/`), the FNV-1a hash of its whole text (the guard prints it
/// for a block it refuses), what it shows, and why it cannot compile.
struct Allowed {
    page: &'static str,
    hash: u64,
    shows: &'static str,
    why: &'static str,
}

const ALLOWED: &[Allowed] = &[
    Allowed {
        page: "binding.md",
        hash: 0xfca7_31ce_2556_cec1,
        shows: "impl User { … }",
        why: "what the derive generates for a root, written as signatures without bodies",
    },
    Allowed {
        page: "binding.md",
        hash: 0x303e_b401_6ed0_1813,
        shows: "pub mod flusso_user_query { … }",
        why: "the module the derive generates, written as signatures without bodies",
    },
    Allowed {
        page: "binding.md",
        hash: 0xba8c_1217_0d8d_a853,
        shows: "const _: () = { … };",
        why: "the const check the derive generates, with the resolved subtree elided",
    },
    Allowed {
        page: "results-and-escape-hatch.md",
        hash: 0xa7d9_1333_edef_02bb,
        shows: "pub struct SearchResponse<T> { … } pub struct Hit<T> { … }",
        why: "the shape of the client's own response types, not code a reader writes; \
              `results_and_escape_hatch.rs` destructures both types field by field",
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
    anchor: "skill_copy",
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

/// FNV-1a, 64 bits: stable across Rust releases, unlike `DefaultHasher`.
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A fenced code block: whether it is Rust, the line its fence opens on, its text.
struct Block {
    rust: bool,
    line: usize,
    text: String,
}

/// Whether mdBook takes a fence's info string for Rust.
fn is_rust(info: &str) -> bool {
    info.split(|c: char| c == ',' || c.is_whitespace())
        .find(|token| !token.is_empty())
        .is_some_and(|token| token.eq_ignore_ascii_case("rust") || token.eq_ignore_ascii_case("rs"))
}

/// Every fenced code block of a markdown text.
fn blocks(markdown: &str) -> Vec<Block> {
    let mut found = Vec::new();
    let mut open: Option<Block> = None;
    for (event, range) in Parser::new(markdown).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let line = markdown[..range.start].matches('\n').count() + 1;
                open = Some(Block {
                    rust: is_rust(&info),
                    line,
                    text: String::new(),
                });
            }
            Event::Text(text) => {
                if let Some(block) = open.as_mut() {
                    block.text.push_str(&text);
                }
            }
            Event::End(TagEnd::CodeBlock) => found.extend(open.take()),
            _ => {}
        }
    }
    found
}

/// Every markdown file under `dir`, subfolders included, relative to it.
fn markdown_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "md") {
                found.push(path.strip_prefix(dir).unwrap().to_path_buf());
            }
        }
    }
    found.sort();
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

/// The manual's query pages, each with its Rust blocks.
fn pages() -> Vec<(String, Vec<Block>)> {
    let dir = repo().join("docs/src/query");
    let pages: Vec<(String, Vec<Block>)> = markdown_files(&dir)
        .into_iter()
        .map(|page| {
            let rust = blocks(&read(&dir.join(&page)))
                .into_iter()
                .filter(|block| block.rust)
                .collect();
            (page.to_string_lossy().into_owned(), rust)
        })
        .collect();
    assert!(
        pages.len() >= 16,
        "the query manual's pages are where this guard looks"
    );
    pages
}

/// Whether `ALLOWED` names this block of this page.
fn allowed(page: &str, block: &Block) -> bool {
    ALLOWED
        .iter()
        .any(|allowed| allowed.page == page && allowed.hash == fnv1a(&block.text))
}

/// Every include of every Rust block: (page, line, example file, anchor).
fn includes() -> Vec<(String, usize, String, String)> {
    let mut found = Vec::new();
    for (page, blocks) in pages() {
        for block in blocks {
            for line in block.text.lines() {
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

/// The problems with one page's Rust blocks.
fn problems_of(page: &str, blocks: &[Block]) -> Vec<String> {
    let mut problems = Vec::new();
    for block in blocks.iter().filter(|block| block.rust) {
        if allowed(page, block) {
            continue;
        }
        let lines: Vec<&str> = block.text.lines().map(str::trim).collect();
        let plain = lines
            .iter()
            .any(|line| !line.is_empty() && !line.starts_with(INCLUDE_PREFIX));
        if plain || lines.iter().all(|line| line.is_empty()) {
            problems.push(format!(
                "{page}:{}: a Rust block that is not an include of a compiled example (its hash: \
                 {:#018x}); move it into dev/query-manual/tests/manual/ and include it by anchor, \
                 or, if it cannot compile, add it to ALLOWED with its reason",
                block.line,
                fnv1a(&block.text)
            ));
        }
    }
    problems
}

#[test]
fn every_rust_block_is_a_compiled_example() {
    let mut problems = Vec::new();
    for (page, blocks) in pages() {
        problems.extend(problems_of(&page, &blocks));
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
        assert!(!allowed.why.is_empty() && !allowed.shows.is_empty());
        let on_page = pages.iter().any(|(page, blocks)| {
            page == allowed.page
                && blocks
                    .iter()
                    .any(|block| fnv1a(&block.text) == allowed.hash)
        });
        assert!(
            on_page,
            "ALLOWED names a block ({}) that {} no longer holds as written: update its hash or remove it",
            allowed.shows, allowed.page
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
        let stem = Path::new(&page)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .replace('-', "_");
        assert_eq!(
            file,
            format!("{stem}.rs"),
            "{page} includes another page's examples"
        );
    }
}

#[test]
fn the_plugin_copies_are_the_tested_examples() {
    for copy in PLUGIN_COPIES {
        let tested = anchored(&read(&examples_dir().join(copy.example)), copy.anchor);
        let skill = read(&repo().join(copy.skill));
        let block = blocks(&skill)
            .into_iter()
            .filter(|block| block.rust)
            .nth(copy.block)
            .unwrap_or_else(|| panic!("{} has no Rust block {}", copy.skill, copy.block));
        assert_eq!(
            block.text, tested,
            "{}'s example drifted from {}:{}",
            copy.skill, copy.example, copy.anchor
        );
    }
}

/// Each way a page can spell a Rust block, and the blocks it must leave alone.
const FENCES: &str = "\
# A page

```rust
let a = 1;
```

```rs
let b = 2;
```

```Rust
let c = 3;
```

~~~rust
let d = 4;
~~~

````rust
let e = 5;
````

> ```rust
> let f = 6;
> ```

```rust ignore
let g = 7;
```

```rust,no_run
let h = 8;
```

- an item

  ```RS
  let i = 9;
  ```

```toml
x = 1
```

```text
let j = 10;
```

```rustdoc
let k = 11;
```

    let l = 12;
";

#[test]
fn the_guard_finds_every_spelling_of_a_rust_block() {
    let found = blocks(FENCES);
    let rust: Vec<&str> = found
        .iter()
        .filter(|block| block.rust)
        .map(|block| block.text.trim())
        .collect();
    assert_eq!(
        rust,
        [
            "let a = 1;",
            "let b = 2;",
            "let c = 3;",
            "let d = 4;",
            "let e = 5;",
            "let f = 6;",
            "let g = 7;",
            "let h = 8;",
            "let i = 9;",
        ]
    );
    let first = found.first().unwrap();
    assert_eq!(first.line, 3);
    assert_eq!(problems_of("sample.md", &found).len(), 9);
}

#[test]
fn an_allowed_block_is_matched_by_its_whole_text_not_its_first_line() {
    let allowed = ALLOWED.first().unwrap();
    let page = repo().join("docs/src/query").join(allowed.page);
    let block = blocks(&read(&page))
        .into_iter()
        .find(|block| block.rust && fnv1a(&block.text) == allowed.hash)
        .unwrap();
    let first_line = block.text.lines().next().unwrap();
    let lookalike = Block {
        rust: true,
        line: 1,
        text: format!("{first_line}\n    pub fn added() {{}}\n}}\n"),
    };
    assert!(allowed_page_block(allowed.page, &block));
    assert!(!allowed_page_block(allowed.page, &lookalike));
}

fn allowed_page_block(page: &str, block: &Block) -> bool {
    problems_of(page, std::slice::from_ref(block)).is_empty()
}

#[test]
fn the_guard_reads_pages_in_subfolders() {
    let dir = std::env::temp_dir().join(format!("flusso-query-manual-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("deeper")).unwrap();
    std::fs::write(dir.join("top.md"), "x").unwrap();
    std::fs::write(dir.join("deeper/page.md"), "x").unwrap();
    std::fs::write(dir.join("deeper/notes.txt"), "x").unwrap();
    let found = markdown_files(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        found,
        [PathBuf::from("deeper/page.md"), PathBuf::from("top.md")]
    );
}
