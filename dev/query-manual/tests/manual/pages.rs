//! The guard: every Rust block of a query manual page (any `.md` under
//! `docs/src/query/`) is an include of an example this binary compiles, and
//! shows the imports a reader needs to paste it.
//!
//! Code blocks are found as mdBook finds them: parsed with `pulldown-cmark`,
//! fenced with backticks or tildes, at any depth (a list, a blockquote). A
//! block is Rust when the first token of its info string, split on `,` and
//! whitespace, is `rust` or `rs` in any case. It passes when each of its lines
//! is blank or an `{{#include ../../../dev/query-manual/tests/manual/<file>.rs:<anchor>}}`
//! whose file holds that anchor. A block that cannot be compiled is named in
//! [`ALLOWED`] by its page and the hash of its whole text, with its reason.
//!
//! mdBook expands its directives before it parses a page, so Rust can reach
//! a page other ways: an `{{#include}}`, `{{#rustdoc_include}}` or
//! `{{#playground}}` outside a Rust block brings a file in as written (a fence
//! inside it included), and a raw HTML block can carry `language-rust` itself.
//! Both are refused. What the guard can't see: an anchor placed where the
//! compiler doesn't look (inside a string literal, a `#[cfg]`-disabled item, a
//! macro never called). Proving the included text compiled would take
//! expanding the crate.
//!
//! The other direction holds too: every anchor in the example files is
//! included by a page, or repeated elsewhere ([`COPIES`]: the plugin skill's
//! map example, the `flusso-query` README's examples), kept equal to that text.
//!
//! **Imports** ([`unimported`]): the first block of a page that uses a
//! `flusso_query` item shows its `use` line; later blocks on the page may rely
//! on it. Checked by name, plus `Sortable` for a `.asc()`/`.desc()` call (a
//! trait method names nothing). `AsQuery`'s `.and()`/`.or()` are left to the
//! page's prose: `Query` and `Condition` have their own, so a call names no
//! trait the text could check.

use std::collections::BTreeSet;
use std::ops::Range;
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

/// A Rust block outside the manual that repeats an anchored example verbatim.
struct Repeated {
    file: &'static str,
    block: usize,
    example: &'static str,
    anchor: &'static str,
}

const COPIES: &[Repeated] = &[
    Repeated {
        file: "plugin/skills/flusso-query/maps.md",
        block: 0,
        example: "maps.rs",
        anchor: "skill_copy",
    },
    Repeated {
        file: "sdk/query/README.md",
        block: 0,
        example: "readme.rs",
        anchor: "query",
    },
    Repeated {
        file: "sdk/query/README.md",
        block: 1,
        example: "readme.rs",
        anchor: "read_time",
    },
    Repeated {
        file: "sdk/query/README.md",
        block: 2,
        example: "readme.rs",
        anchor: "paging",
    },
    Repeated {
        file: "sdk/query/README.md",
        block: 3,
        example: "readme.rs",
        anchor: "fence",
    },
];

const INCLUDE_PREFIX: &str = "{{#include ../../../dev/query-manual/tests/manual/";

/// The mdBook directives that bring a file's text into a page.
const DIRECTIVES: &[&str] = &["#include", "#rustdoc_include", "#playground"];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/manual")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].matches('\n').count() + 1
}

/// FNV-1a, 64 bits: stable across Rust releases, unlike `DefaultHasher`.
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A fenced code block: whether it is Rust, the line its fence opens on, its
/// text, and where that text sits in the page.
struct Block {
    rust: bool,
    line: usize,
    text: String,
    content: Vec<Range<usize>>,
}

/// What a page holds that the guard judges: its fenced blocks, and its raw
/// HTML (line, text).
struct Parsed {
    blocks: Vec<Block>,
    html: Vec<(usize, String)>,
}

/// Whether mdBook takes a fence's info string for Rust.
fn is_rust(info: &str) -> bool {
    info.split(|c: char| c == ',' || c.is_whitespace())
        .find(|token| !token.is_empty())
        .is_some_and(|token| token.eq_ignore_ascii_case("rust") || token.eq_ignore_ascii_case("rs"))
}

fn parse(markdown: &str) -> Parsed {
    let mut blocks = Vec::new();
    let mut html = Vec::new();
    let mut open: Option<Block> = None;
    for (event, range) in Parser::new(markdown).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                open = Some(Block {
                    rust: is_rust(&info),
                    line: line_of(markdown, range.start),
                    text: String::new(),
                    content: Vec::new(),
                });
            }
            Event::Text(text) => {
                if let Some(block) = open.as_mut() {
                    block.text.push_str(&text);
                    block.content.push(range);
                }
            }
            Event::End(TagEnd::CodeBlock) => blocks.extend(open.take()),
            Event::Html(text) | Event::InlineHtml(text) => {
                html.push((line_of(markdown, range.start), text.into_string()));
            }
            _ => {}
        }
    }
    Parsed { blocks, html }
}

/// Every fenced code block of a markdown text.
fn blocks(markdown: &str) -> Vec<Block> {
    parse(markdown).blocks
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

/// The manual's query pages: name (relative to `docs/src/query/`) and text.
fn pages() -> Vec<(String, String)> {
    let dir = repo().join("docs/src/query");
    let pages: Vec<(String, String)> = markdown_files(&dir)
        .into_iter()
        .map(|page| (page.to_string_lossy().into_owned(), read(&dir.join(&page))))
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

/// The includes of a Rust block: (example file, anchor).
fn includes_of(block: &Block) -> Vec<(String, String)> {
    block
        .text
        .lines()
        .filter_map(|line| line.trim().strip_prefix(INCLUDE_PREFIX))
        .map(|rest| {
            let target = rest.strip_suffix("}}").unwrap_or(rest);
            let (file, anchor) = target.split_once(':').unwrap_or((target, ""));
            (file.to_owned(), anchor.to_owned())
        })
        .collect()
}

/// Every include of every Rust block: (page, line, example file, anchor).
fn includes() -> Vec<(String, usize, String, String)> {
    let mut found = Vec::new();
    for (page, text) in pages() {
        for block in blocks(&text).iter().filter(|block| block.rust) {
            for (file, anchor) in includes_of(block) {
                found.push((page.clone(), block.line, file, anchor));
            }
        }
    }
    found
}

/// Where each mdBook directive that brings in text starts, unescaped.
fn directives(text: &str) -> Vec<usize> {
    let mut found = Vec::new();
    for (at, _) in text.match_indices("{{") {
        if at > 0 && text.as_bytes().get(at - 1) == Some(&b'\\') {
            continue;
        }
        let rest = text[at + 2..].trim_start();
        if DIRECTIVES
            .iter()
            .any(|directive| rest.starts_with(directive))
        {
            found.push(at);
        }
    }
    found
}

/// What is wrong with one page: a Rust block that is no include of a
/// compiled example, a directive outside a Rust block, raw HTML marked Rust.
fn page_problems(page: &str, text: &str) -> Vec<String> {
    let parsed = parse(text);
    let mut problems = Vec::new();
    for block in parsed.blocks.iter().filter(|block| block.rust) {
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
    let in_rust_block = |at: usize| {
        parsed
            .blocks
            .iter()
            .filter(|block| block.rust)
            .any(|block| block.content.iter().any(|range| range.contains(&at)))
    };
    for at in directives(text) {
        if !in_rust_block(at) {
            problems.push(format!(
                "{page}:{}: an mdBook directive outside a Rust block: mdBook brings the file in \
                 before it reads the page, so its text is never compiled; include an anchor of \
                 a compiled example inside a ```rust block instead",
                line_of(text, at)
            ));
        }
    }
    for (line, html) in &parsed.html {
        let lower = html.to_ascii_lowercase();
        if lower.contains("language-rust") || lower.contains("language-rs") {
            problems.push(format!(
                "{page}:{line}: raw HTML marked as Rust, which nothing compiles; use a ```rust \
                 block including a compiled example"
            ));
        }
    }
    problems
}

/// The names `flusso_query` exports that a reader imports: every `pub use`
/// of its `lib.rs` (but the derive's const-check vocabulary, `__` items and
/// the date and uuid crates a reader names directly) and every `pub mod`.
/// `Result` is left out: unimported, the name is the prelude's.
fn exports() -> BTreeSet<String> {
    let lib: String = read(&repo().join("sdk/query/src/lib.rs"))
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            !line.starts_with("//") && !line.starts_with('#')
        })
        .collect::<Vec<_>>()
        .join(" ");
    let mut names = BTreeSet::new();
    for statement in lib.split(';') {
        let code = statement.trim();
        if let Some(path) = code.strip_prefix("pub use ") {
            if path.starts_with("check::") || path.contains("__") {
                continue;
            }
            let items = match path.split_once('{') {
                Some((_, items)) => items.trim_end_matches('}').to_owned(),
                None => path.rsplit("::").next().unwrap_or(path).to_owned(),
            };
            names.extend(identifiers(&items));
        } else if let Some(module) = code.strip_prefix("pub mod ") {
            names.insert(module.trim().to_owned());
        }
    }
    for left_out in ["chrono", "uuid", "Result"] {
        names.remove(left_out);
    }
    names
}

fn identifiers(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| {
            word.chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() || c == '_')
        })
        .map(str::to_owned)
        .collect()
}

/// A block's code with string literals and comments blanked.
fn code_only(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            out.push(' ');
            while let Some(inner) = chars.next() {
                if inner == '\\' {
                    chars.next();
                } else if inner == '"' {
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            let mut last = ' ';
            for inner in chars.by_ref() {
                if last == '*' && inner == '/' {
                    break;
                }
                last = inner;
            }
            out.push(' ');
        } else if c == '/' && chars.peek() == Some(&'/') {
            for rest in chars.by_ref() {
                if rest == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Takes out every `use …;` statement and returns the names those of
/// `flusso_query` import.
fn take_uses(code: &mut String) -> BTreeSet<String> {
    let mut imported = BTreeSet::new();
    while let Some(at) = code
        .match_indices("use ")
        .map(|(at, _)| at)
        .find(|&at| at == 0 || !code.as_bytes()[at - 1].is_ascii_alphanumeric())
    {
        let end = code[at..].find(';').map_or(code.len(), |end| at + end + 1);
        let statement = code[at..end].to_owned();
        if let Some(path) = statement.strip_prefix("use flusso_query::") {
            imported.extend(identifiers(path));
        }
        code.replace_range(at..end, " ");
    }
    imported
}

/// Takes out every attribute and returns the names its `derive` lists.
fn take_attributes(code: &mut String) -> Vec<String> {
    let mut derived = Vec::new();
    while let Some(at) = code.find("#[") {
        let mut depth = 0;
        let mut end = code.len();
        for (offset, c) in code[at + 1..].char_indices() {
            match c {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = at + 1 + offset + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        if let Some(list) = code[at..end].strip_prefix("#[derive(") {
            derived.extend(identifiers(list));
        }
        code.replace_range(at..end, " ");
    }
    derived
}

/// The names a block's code uses: identifiers not reached through `.` or `::`.
fn used(code: &str) -> Vec<String> {
    let bytes = code.as_bytes();
    let mut names = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let c = bytes[at];
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = at;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                at += 1;
            }
            let before = code[..start].trim_end();
            if !before.ends_with('.') && !before.ends_with("::") {
                names.push(code[start..at].to_owned());
            }
        } else {
            at += 1;
        }
    }
    names
}

/// Each `flusso_query` name a page's blocks (in page order) use before a
/// block shows its import: (block index, name).
fn unimported(blocks: &[String], exports: &BTreeSet<String>) -> Vec<(usize, String)> {
    let mut imported = BTreeSet::new();
    let mut missing = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        let mut code = code_only(block);
        imported.extend(take_uses(&mut code));
        let mut names = take_attributes(&mut code);
        names.extend(used(&code));
        if code.contains(".asc(") || code.contains(".desc(") {
            names.push("Sortable".to_owned());
        }
        for name in names {
            if exports.contains(&name) && !imported.contains(&name) {
                missing.push((index, name));
                imported.insert(missing.last().unwrap().1.clone());
            }
        }
    }
    missing
}

/// A page's Rust blocks as a reader sees them, includes expanded, the
/// allowed ones left out: (line, text).
fn expanded(page: &str, text: &str) -> Vec<(usize, String)> {
    blocks(text)
        .iter()
        .filter(|block| block.rust && !allowed(page, block))
        .map(|block| {
            let text = includes_of(block)
                .iter()
                .map(|(file, anchor)| anchored(&read(&examples_dir().join(file)), anchor))
                .collect::<Vec<_>>()
                .join("\n");
            (block.line, text)
        })
        .collect()
}

#[test]
fn every_rust_block_is_a_compiled_example() {
    let mut problems = Vec::new();
    for (page, text) in pages() {
        problems.extend(page_problems(&page, &text));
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
fn every_page_shows_the_imports_its_examples_use() {
    let exports = exports();
    let mut problems = Vec::new();
    for (page, text) in pages() {
        let blocks = expanded(&page, &text);
        let texts: Vec<String> = blocks.iter().map(|(_, text)| text.clone()).collect();
        for (index, name) in unimported(&texts, &exports) {
            problems.push(format!(
                "{page}:{}: uses `{name}` before any block of the page shows `use flusso_query::…{name}…;`",
                blocks[index].0
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn every_allowed_block_is_still_on_its_page() {
    let pages = pages();
    for allowed in ALLOWED {
        assert!(!allowed.why.is_empty() && !allowed.shows.is_empty());
        let on_page = pages.iter().any(|(page, text)| {
            page == allowed.page
                && blocks(text)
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
            let copied = COPIES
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
fn every_repeated_example_is_the_tested_one() {
    for copy in COPIES {
        let tested = anchored(&read(&examples_dir().join(copy.example)), copy.anchor);
        let text = read(&repo().join(copy.file));
        let rust: Vec<Block> = blocks(&text)
            .into_iter()
            .filter(|block| block.rust)
            .collect();
        let block = rust
            .get(copy.block)
            .unwrap_or_else(|| panic!("{} has no Rust block {}", copy.file, copy.block));
        assert_eq!(
            block.text, tested,
            "{}'s Rust block {} drifted from {}:{}",
            copy.file, copy.block, copy.example, copy.anchor
        );
    }
    for file in COPIES.iter().map(|copy| copy.file).collect::<BTreeSet<_>>() {
        let rust = blocks(&read(&repo().join(file)))
            .into_iter()
            .filter(|block| block.rust)
            .count();
        let covered = COPIES.iter().filter(|copy| copy.file == file).count();
        if file.ends_with("README.md") {
            assert_eq!(
                rust, covered,
                "every Rust block of {file} is a tested example"
            );
        }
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
    assert_eq!(found.first().unwrap().line, 3);
    assert_eq!(page_problems("sample.md", FENCES).len(), 9);
}

/// Each way mdBook would put text on a page that no Rust block holds.
const SMUGGLED: &str = r#"# A page

{{#include smuggle.txt}}

{{ #rustdoc_include ../../../dev/query-manual/tests/manual/sorting.rs:builder }}

Inline {{#playground example.rs}} too.

```text
{{#include ../../../dev/query-manual/tests/manual/sorting.rs:builder}}
```

<pre><code class="language-rust">fn broken( {}</code></pre>

<div class="Language-RS">x</div>

```rust
{{#include ../../../dev/query-manual/tests/manual/sorting.rs:builder}}{{#include smuggle.txt}}
```

Escaped: \{{#include ../../../dev/query-manual/tests/manual/sorting.rs:builder}}

```rust
{{#include ../../../dev/query-manual/tests/manual/sorting.rs:builder}}
```
"#;

#[test]
fn the_guard_refuses_text_mdbook_would_bring_in_outside_a_rust_block() {
    let problems = page_problems("sample.md", SMUGGLED);
    let lines: Vec<&str> = problems
        .iter()
        .map(|problem| problem.split(": ").next().unwrap())
        .collect();
    assert_eq!(
        lines,
        [
            "sample.md:3",
            "sample.md:5",
            "sample.md:7",
            "sample.md:10",
            "sample.md:13",
            "sample.md:15",
        ],
        "{problems:#?}"
    );
    let smuggled_in_a_rust_block = blocks(SMUGGLED)
        .into_iter()
        .filter(|block| block.rust)
        .flat_map(|block| includes_of(&block))
        .any(|(_, anchor)| anchor.contains("smuggle"));
    assert!(
        smuggled_in_a_rust_block,
        "an include line naming another file fails its anchor check"
    );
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
    let lookalike = format!("```rust\n{first_line}\n    pub fn added() {{}}\n}}\n```\n");
    assert!(page_problems(allowed.page, &format!("```rust\n{}```\n", block.text)).is_empty());
    assert_eq!(page_problems(allowed.page, &lookalike).len(), 1);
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

#[test]
fn the_import_check_reads_names_derives_and_trait_methods() {
    let exports = exports();
    for name in [
        "Client",
        "Sortable",
        "FlussoRoot",
        "Decimal",
        "position",
        "rules",
    ] {
        assert!(exports.contains(name), "{name} is an export");
    }
    for name in ["Result", "chrono", "children"] {
        assert!(!exports.contains(name), "{name} is left out");
    }
    let blocks = [
        "#[derive(serde::Deserialize, FlussoRoot)]\n#[flusso(index = \"users\")]\nstruct User {}"
            .to_owned(),
        "use flusso_query::{Client, FlussoRoot};\nlet c = Client::connect(\"x\")?; // Search\n"
            .to_owned(),
        "let q = Search::default(); User::query().sort(User::id().asc()); q.client::Client;"
            .to_owned(),
        "use flusso_query::{Search, Sortable};\nlet q: Search<User> = User::query();\nUser::id().desc();"
            .to_owned(),
    ];
    assert_eq!(
        unimported(&blocks, &exports),
        [
            (0, "FlussoRoot".to_owned()),
            (2, "Search".to_owned()),
            (2, "Sortable".to_owned()),
        ]
    );
}
