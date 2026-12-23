//! Human-readable rendering for `flusso check` and `flusso show`.
//!
//! `check` is built for a person who wants to know what is wrong: a section
//! that passes is one line, a section with a problem prints in full, with its
//! SQL, then the schema findings, warnings above errors, and a summary line.
//! `show config` prints the deployment (source, stream, sinks, indexes, secrets
//! redacted) and `show mapping` a field tree per index with the typed mapping,
//! then what the mapping costs to index.
//!
//! Color is emitted only when stdout is a terminal and `NO_COLOR` is unset, so
//! piping the output to a file or `grep` stays clean. Alignment is computed on
//! the *uncolored* text, then color is applied as the line is written.

use std::io::{IsTerminal, Write};

use anyhow::Result;
use config::{Config, IndexMapping, ResolvedField, SoftDelete};
use kernel::{OptionValue, Port, PortEntry};
use sink_opensearch::{LevelCost, MappingCost, StringFields};

use crate::clusters;
use source::{CoverageReport, Diagnostic, PreImageGap, PreImageReport, Severity};

/// When a report is coloured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum ColorChoice {
    /// When the output is a terminal and `NO_COLOR` is unset.
    Auto,
    /// Always, even into a pipe or a file.
    Always,
    /// Never.
    Never,
}

/// A palette that paints ANSI color only when enabled. Cheap to copy, so it is
/// threaded by value through the render functions.
#[derive(Clone, Copy)]
pub(crate) struct Pen {
    color: bool,
}

impl Pen {
    /// No color, for output a test reads.
    #[cfg(test)]
    pub(crate) fn plain() -> Self {
        Self { color: false }
    }

    /// Color always, for a test that reads the escapes.
    #[cfg(test)]
    pub(crate) fn coloured() -> Self {
        Self { color: true }
    }

    /// Color as `choice` says, `auto` deciding on stdout.
    pub(crate) fn for_stdout(choice: ColorChoice) -> Self {
        match choice {
            ColorChoice::Auto => Self::detect(),
            ColorChoice::Always => Self { color: true },
            ColorChoice::Never => Self { color: false },
        }
    }

    /// Color when stdout is a terminal and `NO_COLOR` is not set.
    pub(crate) fn detect() -> Self {
        Self {
            color: std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
        }
    }

    /// Color when stderr is a terminal and `NO_COLOR` is not set.
    pub(crate) fn detect_stderr() -> Self {
        Self {
            color: std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
        }
    }

    fn paint(self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn bold(self, t: &str) -> String {
        self.paint("1", t)
    }
    fn dim(self, t: &str) -> String {
        self.paint("2", t)
    }
    fn green(self, t: &str) -> String {
        self.paint("32", t)
    }
    fn yellow(self, t: &str) -> String {
        self.paint("33", t)
    }
    fn magenta(self, t: &str) -> String {
        self.paint("35", t)
    }
}

/// A bold section heading with a dim note beside it.
pub(crate) fn heading(out: &mut impl Write, pen: Pen, title: &str, note: &str) -> Result<()> {
    writeln!(out, "\n{} {}", pen.bold(title), pen.dim(note))?;
    Ok(())
}

/// A red cross followed by the failure, its excerpt lines kept as they are.
pub(crate) fn failure(out: &mut impl Write, pen: Pen, message: &str) -> Result<()> {
    writeln!(out, "{} {}", pen.paint("31", "✗"), message)?;
    Ok(())
}

/// A green check mark followed by a bold message.
pub(crate) fn success(out: &mut impl Write, pen: Pen, message: &str) -> Result<()> {
    writeln!(out, "{} {}", pen.green("✓"), pen.bold(message))?;
    Ok(())
}

/// A yellow `!` followed by a note the reader should see first.
pub(crate) fn note(out: &mut impl Write, pen: Pen, message: &str) -> Result<()> {
    writeln!(out, "{} {message}", pen.paint("1;33", "!"))?;
    Ok(())
}

/// A bold section title with a dim underline the width of the title.
fn section(out: &mut impl Write, pen: Pen, title: &str) -> Result<()> {
    writeln!(out, "\n{}", pen.bold(title))?;
    writeln!(out, "{}", pen.dim(&"─".repeat(title.chars().count())))?;
    Ok(())
}

/// A passing check on one line: a green check mark and what passed.
fn passed(out: &mut impl Write, pen: Pen, what: &str) -> Result<()> {
    writeln!(out, "{} {what}", pen.green("✓"))?;
    Ok(())
}

/// `n` with `one`, pluralised with an `s`: `1 index`, `2 sinks`.
fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {many}")
    }
}

/// The config `check` read, on one line: its path and what it declares.
pub(crate) fn config_line(
    out: &mut impl Write,
    pen: Pen,
    path: &std::path::Path,
    config: &Config,
) -> Result<()> {
    let disabled = config.indexes.values().filter(|i| !i.enabled).count();
    let mut indexes = count(config.indexes.len(), "index", "indexes");
    if disabled > 0 {
        indexes.push_str(&format!(" ({disabled} disabled)"));
    }
    let sinks = if config.sinks.is_empty() {
        "no sink (stdout by default)".to_owned()
    } else {
        count(config.sinks.len(), "sink", "sinks")
    };
    passed(
        out,
        pen,
        &format!("config valid: {}: {indexes}, {sinks}", path.display()),
    )
}

/// That the database was not checked, on one line (`check --offline`).
pub(crate) fn offline(out: &mut impl Write, pen: Pen) -> Result<()> {
    writeln!(
        out,
        "{} offline: the database was not checked (types, nullability, the source server, \
         publication and replica identity)",
        pen.paint("1;33", "!"),
    )?;
    Ok(())
}

/// Report whether the source server is one `flusso run` accepts: the primary,
/// and not a server that would make flusso a synchronous standby. `problem` is
/// the refusal `run` would stop with. One line when it passes.
pub(crate) fn server(out: &mut impl Write, pen: Pen, problem: Option<&str>) -> Result<()> {
    match problem {
        None => passed(
            out,
            pen,
            "source server: the primary, and flusso is not a synchronous standby of it",
        ),
        Some(problem) => {
            section(out, pen, "Source server")?;
            writeln!(out, "  {} {problem}", pen.paint("1;31", "✗"))?;
            Ok(())
        }
    }
}

/// The OpenSearch sinks' clusters (`clusters::cluster_findings`): nothing
/// when no finding, else a section with each pair on one cluster (an error)
/// and each sink not checked (a warning).
pub(crate) fn clusters(
    out: &mut impl Write,
    pen: Pen,
    findings: &[clusters::ClusterFinding],
) -> Result<()> {
    if findings.is_empty() {
        return Ok(());
    }
    section(out, pen, "Sinks")?;
    for finding in findings {
        let mark = if finding.is_error() {
            pen.paint("1;31", "✗")
        } else {
            pen.paint("1;33", "!")
        };
        writeln!(out, "  {mark} {}", finding.message())?;
    }
    Ok(())
}

/// How a section of `flusso check` came out: one line, or in full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    /// Nothing to do.
    Ok,
    /// The next `flusso run` closes the gap itself, or flusso keeps it on
    /// purpose: nothing to do by hand.
    RunFixes,
    /// Something to do by hand that only makes flusso slower (an update that
    /// changes no column a document reads still rebuilds): the section prints
    /// in full, with its SQL, and is no error.
    ByHand,
    /// A gap `flusso run` won't close, which leaves an index short of changes
    /// or with stale documents: an error, printed in full with its SQL.
    Problem,
}

impl Status {
    /// The status as a stable `snake_case` token.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::RunFixes => "run_fixes",
            Self::ByHand => "by_hand",
            Self::Problem => "problem",
        }
    }
}

/// How the publication section comes out under `manage`.
pub(crate) fn coverage_status(report: &CoverageReport, manage: bool) -> Status {
    if report.satisfied {
        Status::Ok
    } else if report.manageable && manage {
        Status::RunFixes
    } else {
        Status::Problem
    }
}

/// How the replica identity section comes out under `manage`.
pub(crate) fn pre_image_status(report: &PreImageReport, manage: bool) -> Status {
    let by_hand = |gap: &&PreImageGap| gap.kept.is_none() && !gap.will_manage(manage);
    let every = || report.gaps.iter().chain(&report.partial);
    if report.complete() {
        Status::Ok
    } else if report.gaps.iter().any(|gap| by_hand(&gap)) {
        Status::Problem
    } else if report.partial.iter().any(|gap| by_hand(&gap)) {
        Status::ByHand
    } else if every().any(|gap| gap.kept.is_none()) {
        Status::RunFixes
    } else {
        Status::Ok
    }
}

/// Report whether the source streams every table the indexes read, and — when it
/// doesn't — whether `flusso run` will fix it automatically or the operator must.
///
/// `manage` is the effective publication-management setting `run` would use, so
/// the phrasing matches what running would actually do; the remediation SQL is
/// always printed when there's a gap the operator must close. One line when
/// nothing is missing, or when `flusso run` closes the gap itself.
pub(crate) fn coverage(
    out: &mut impl Write,
    pen: Pen,
    report: &CoverageReport,
    manage: bool,
) -> Result<()> {
    match coverage_status(report, manage) {
        Status::Ok => {
            let covered = match report.present.len() {
                0 => "publication: the indexes read no table".to_owned(),
                1 => "publication covers the one table the indexes read".to_owned(),
                n => format!("publication covers all {n} tables the indexes read"),
            };
            return passed(out, pen, &covered);
        }
        Status::RunFixes => {
            return passed(
                out,
                pen,
                &format!(
                    "publication: the next `flusso run` covers the {} it misses",
                    count(
                        report.missing.len() + report.misrouted.len(),
                        "table",
                        "tables"
                    )
                ),
            );
        }
        Status::ByHand | Status::Problem => {}
    }
    section(out, pen, "Publication coverage")?;

    if !report.missing.is_empty() {
        writeln!(
            out,
            "  {} {} table(s) the indexes read are not yet streamed:",
            pen.yellow("!"),
            report.missing.len(),
        )?;
        for table in &report.missing {
            writeln!(out, "    {} {}", pen.dim("•"), table)?;
        }
    }
    if !report.misrouted.is_empty() {
        writeln!(
            out,
            "  {} {} partitioned table(s) stream under their partitions' names, which no index reads:",
            pen.yellow("!"),
            report.misrouted.len(),
        )?;
        for table in &report.misrouted {
            writeln!(out, "    {} {}", pen.dim("•"), table)?;
        }
    }

    if report.manageable {
        writeln!(
            out,
            "  {}",
            pen.yellow(
                "→ the source role CAN fix this, but automatic management is disabled \
                 (manage_publication = false) — run the SQL below",
            ),
        )?;
    } else {
        writeln!(
            out,
            "  {}",
            pen.bold(&pen.yellow("→ flusso will NOT fix this automatically:")),
        )?;
        for blocker in &report.blockers {
            writeln!(out, "    {} {}", pen.dim("-"), blocker)?;
        }
    }

    if !report.remediation.is_empty() {
        section(out, pen, "Run to stream every table")?;
        for sql in &report.remediation {
            writeln!(out, "  {sql}")?;
        }
    }
    Ok(())
}

/// Report the tables an index reads whose replica identity isn't the whole old
/// row, in two groups: the ones that miss a parent link (a delete or re-parent
/// leaves the old parent's document stale) or part of the primary key (changes
/// are keyed by other columns: live writes can land under other ids and a
/// delete can leave its document) and the ones that only
/// lose the unread-column skip. Each says whether `flusso run` will set it (`manage` is
/// the effective `manage_replica_identity`) or keeps it on purpose; the SQL is
/// printed for the ones it won't set and doesn't keep. One line when there is
/// nothing to set by hand: every table logs its whole old row, or the next
/// `flusso run` sets it, or flusso keeps it on purpose.
pub(crate) fn pre_image(
    out: &mut impl Write,
    pen: Pen,
    report: &PreImageReport,
    manage: bool,
) -> Result<()> {
    if report.complete() {
        return passed(
            out,
            pen,
            "replica identity: every table an index reads logs its whole old row",
        );
    }
    let every = || report.gaps.iter().chain(&report.partial);
    if matches!(
        pre_image_status(report, manage),
        Status::Ok | Status::RunFixes
    ) {
        let set = every().filter(|gap| gap.kept.is_none()).count();
        let kept = every().filter(|gap| gap.kept.is_some()).count();
        let mut parts = Vec::new();
        if set > 0 {
            parts.push(format!(
                "the next `flusso run` sets REPLICA IDENTITY FULL on {}",
                count(set, "table", "tables")
            ));
        }
        if kept > 0 {
            parts.push(format!(
                "{} kept as is (updates there always rebuild)",
                count(kept, "table", "tables")
            ));
        }
        return passed(out, pen, &format!("replica identity: {}", parts.join("; ")));
    }
    section(out, pen, "Replica identity")?;

    let verdict = |gap: &PreImageGap| {
        if let Some(reason) = &gap.kept {
            pen.dim(&format!(
                "→ kept as is ({reason}); updates to this table always rebuild"
            ))
        } else if gap.will_manage(manage) {
            pen.green("→ will be set automatically on the next `flusso run`")
        } else if gap.manageable {
            pen.yellow("→ the role CAN set it, but manage_replica_identity = false")
        } else {
            pen.yellow(&format!(
                "→ flusso will NOT set it where: {}",
                gap.blockers.join("; ")
            ))
        }
    };

    if report.satisfied() {
        writeln!(
            out,
            "  {} every table's changes carry their primary key, and every child table's the \
             link to its parent",
            pen.green("✓"),
        )?;
    } else {
        writeln!(
            out,
            "  {} {} table(s) don't log their primary key or parent link on delete or update:",
            pen.yellow("!"),
            report.gaps.len(),
        )?;
        for gap in &report.gaps {
            let columns = |label: &str, columns: &[config::ColumnName]| {
                (!columns.is_empty()).then(|| {
                    let names = columns
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("{label} {names}")
                })
            };
            let missing = [
                columns("primary key", &gap.missing_key),
                columns("parent link", &gap.missing),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("; ");
            writeln!(
                out,
                "    {} {} ({})  {}",
                pen.dim("•"),
                gap.table,
                missing,
                verdict(gap)
            )?;
        }
    }

    if !report.partial.is_empty() {
        writeln!(
            out,
            "  {} {} table(s) don't log their whole old row, so an update there rebuilds what \
             reads it even when it changes no column a document reads:",
            pen.dim("·"),
            report.partial.len(),
        )?;
        for gap in &report.partial {
            writeln!(out, "    {} {}  {}", pen.dim("•"), gap.table, verdict(gap))?;
        }
    }

    fn manual(gaps: &[PreImageGap], manage: bool) -> Vec<&PreImageGap> {
        gaps.iter()
            .filter(|gap| gap.kept.is_none() && !gap.will_manage(manage))
            .collect()
    }
    let unset = manual(&report.gaps, manage);
    if unset.iter().any(|gap| !gap.missing_key.is_empty()) {
        writeln!(
            out,
            "  {}",
            pen.yellow(
                "→ until the primary key is logged, changes there are keyed by other columns or \
                 by none: live writes can land under other ids and a delete can leave its \
                 document in the index",
            ),
        )?;
    }
    if unset.iter().any(|gap| !gap.missing.is_empty()) {
        writeln!(
            out,
            "  {}",
            pen.yellow(
                "→ until a parent link is logged, deleting or re-parenting that table's rows \
                 leaves the old parent's document stale",
            ),
        )?;
    }
    if !unset.is_empty() {
        section(
            out,
            pen,
            "Run so deletes and re-parents reach the right documents",
        )?;
        for gap in unset {
            writeln!(out, "  {}", gap.remediation)?;
        }
    }
    let rows = manual(&report.partial, manage);
    if !rows.is_empty() {
        section(out, pen, "Run to skip updates of columns no document reads")?;
        for gap in rows {
            writeln!(out, "  {}", gap.remediation)?;
        }
    }
    Ok(())
}

/// The deployment at a glance: where data comes from, where it goes, and which
/// indexes are declared. Field detail is left to the schema trees.
pub(crate) fn config(out: &mut impl Write, pen: Pen, config: &Config) -> Result<()> {
    section(out, pen, "Source")?;
    writeln!(
        out,
        "  {}  {}",
        pen.magenta(&config.source.kind),
        pen.dim(&describe_entry(Port::Source, &config.source)),
    )?;

    section(out, pen, "Stream")?;
    writeln!(
        out,
        "  {}  {}",
        pen.magenta(&config.stream.kind),
        pen.dim(&describe_entry(Port::Stream, &config.stream)),
    )?;

    section(out, pen, "Sinks")?;
    if config.sinks.is_empty() {
        writeln!(out, "  {}", pen.dim("(none — defaults to a stdout sink)"))?;
    } else {
        let rows: Vec<(String, String, String)> = config
            .sinks
            .iter()
            .map(|(name, entry)| {
                (
                    name.as_ref().to_owned(),
                    pen.magenta(&entry.kind),
                    pen.dim(&describe_entry(Port::Sink, entry)),
                )
            })
            .collect();
        aligned_rows(out, pen, &rows)?;
    }

    section(out, pen, "Indexes")?;
    let rows: Vec<(String, String, String)> = config
        .indexes
        .iter()
        .map(|(name, index)| {
            let schema = &index.schema;
            let state = if index.enabled {
                pen.green("enabled")
            } else {
                pen.dim("disabled")
            };
            let mut detail = format!("{}.{}", schema.db_schema, schema.table);
            if let Some(pk) = &schema.primary_key {
                detail.push_str(&format!("   pk {pk}"));
            }
            if let Some(sd) = &schema.soft_delete {
                detail.push_str(&format!("   soft-delete {}", describe_soft_delete(sd)));
            }
            (name.as_ref().to_owned(), state, pen.dim(&detail))
        })
        .collect();
    aligned_rows(out, pen, &rows)?;
    Ok(())
}

/// Print a left-aligned bold name column sized to the widest entry, followed by
/// two already-colored cells. The name column is padded on its *uncolored*
/// width (via [`pen_pad`]) so colored names still line up.
fn aligned_rows(out: &mut impl Write, pen: Pen, rows: &[(String, String, String)]) -> Result<()> {
    let width = rows
        .iter()
        .map(|(name, _, _)| name.chars().count())
        .max()
        .unwrap_or(0);
    for (name, col1, col2) in rows {
        writeln!(
            out,
            "  {:<width$}  {}  {}",
            pen.bold(name),
            col1,
            col2,
            width = width + pen_pad(pen, name),
        )?;
    }
    Ok(())
}

/// One rendered line of a field tree: its indented name and the columns that
/// describe it (type + nullability, or a source description). Built with
/// *uncolored* text so widths align; colored at print time.
struct Row {
    /// Nesting depth (0 = top-level field).
    depth: usize,
    name: String,
    /// Right-hand columns, paired with an ANSI color code.
    cells: Vec<(String, &'static str)>,
}

/// The resolved schema of every index: each field with the type and nullability
/// the source resolved. This is the heart of an online check.
pub(crate) fn resolved(out: &mut impl Write, pen: Pen, mappings: &[IndexMapping]) -> Result<()> {
    for mapping in mappings {
        section(out, pen, &format!("Index  {}", mapping.index))?;
        let mut rows = Vec::new();
        flatten_resolved(&mapping.fields, 0, &mut rows);
        print_rows(out, pen, &rows)?;
    }
    Ok(())
}

/// Where the manual explains the two opt-outs that shrink a mapping.
const OPT_OUTS_PAGE: &str = "https://alias2k.github.io/flusso/author/keep-content-unindexed.html";

/// What one index's mapping costs to index on `sinks`, which render it alike:
/// the indexed fields of the document and of each `nested` level, by kind,
/// then what `subfields: false` and `indexed: false` could take away.
pub(crate) fn cost(
    out: &mut impl Write,
    pen: Pen,
    index: &str,
    sinks: &[String],
    cost: &MappingCost,
) -> Result<()> {
    section(
        out,
        pen,
        &format!("Indexing cost  {index}  ({})", sink_list(sinks)),
    )?;
    let subfields: usize = cost.levels.iter().map(|level| level.subfields).sum();
    writeln!(
        out,
        "  {} per document, {} of them subfields",
        pen.bold(&count(
            cost.indexed_fields,
            "indexed field",
            "indexed fields"
        )),
        subfields
    )?;
    let rows: Vec<Row> = cost
        .levels
        .iter()
        .map(|level| Row {
            depth: level.depth,
            name: if level.depth == 0 {
                "document".to_owned()
            } else {
                level.path.clone()
            },
            cells: vec![
                (
                    if level.depth == 0 {
                        count(level.indexed_fields, "field", "fields")
                    } else {
                        format!(
                            "{} per nested row",
                            count(level.indexed_fields, "field", "fields")
                        )
                    },
                    "36",
                ),
                (kinds(level), "2"),
            ],
        })
        .collect();
    print_rows(out, pen, &rows)?;
    for map in cost.levels.iter().flat_map(|level| &level.maps) {
        writeln!(
            out,
            "  map {}: each key adds {} ({})",
            pen.bold(&map.path),
            count(map.fields_per_key, "field", "fields"),
            map.values
        )?;
    }
    let unindexed: usize = cost.levels.iter().map(|level| level.not_indexed).sum();
    if unindexed > 0 {
        writeln!(
            out,
            "  {} mapped with `index: false`, not indexed",
            count(unindexed, "field is", "fields are")
        )?;
    }
    let stored: usize = cost.levels.iter().map(|level| level.stored_only).sum();
    if stored > 0 {
        writeln!(
            out,
            "  {} stored only, not indexed",
            count(stored, "field is", "fields are")
        )?;
    }
    let optional: usize = cost
        .levels
        .iter()
        .map(|level| level.subfields_optional)
        .sum();
    let droppable: usize = cost
        .levels
        .iter()
        .map(|level| level.subfields_droppable)
        .sum();
    let joins: usize = cost.levels.iter().map(|level| level.joins).sum();
    if optional > 0 {
        writeln!(
            out,
            "  `subfields: false` drops {} from {}",
            count(droppable, "subfield", "subfields"),
            count(optional, "string field", "string fields")
        )?;
    }
    if joins > 0 {
        writeln!(
            out,
            "  `indexed: false` on a join stores it unindexed: {} indexed",
            count(joins, "join is", "joins are")
        )?;
    }
    if optional + joins > 0 {
        writeln!(out, "  {}", pen.dim(OPT_OUTS_PAGE))?;
    }
    Ok(())
}

/// One line per index of what its mapping costs on `sinks`, largest first:
/// its indexed fields, how many are strings and their subfields, and its
/// `nested` fields and maps.
pub(crate) fn cost_overview(
    out: &mut impl Write,
    pen: Pen,
    sinks: &[String],
    costs: &[(String, &MappingCost)],
) -> Result<()> {
    section(
        out,
        pen,
        &format!("Indexing cost, largest first  ({})", sink_list(sinks)),
    )?;
    let mut costs: Vec<&(String, &MappingCost)> = costs.iter().collect();
    costs.sort_by(|(a, a_cost), (b, b_cost)| {
        b_cost
            .indexed_fields
            .cmp(&a_cost.indexed_fields)
            .then_with(|| a.cmp(b))
    });
    let rows: Vec<Row> = costs
        .iter()
        .map(|(index, cost)| {
            let strings: usize = cost
                .levels
                .iter()
                .map(|level| level.text.total() + level.keyword.total())
                .sum();
            let subfields: usize = cost.levels.iter().map(|level| level.subfields).sum();
            let maps: usize = cost.levels.iter().map(|level| level.maps.len()).sum();
            let mut levels = vec![count(
                cost.levels.len().saturating_sub(1),
                "nested field",
                "nested fields",
            )];
            if maps > 0 {
                levels.push(count(maps, "map", "maps"));
            }
            Row {
                depth: 0,
                name: index.clone(),
                cells: vec![
                    (count(cost.indexed_fields, "field", "fields"), "36"),
                    (
                        format!(
                            "{} + {}",
                            count(strings, "string", "strings"),
                            count(subfields, "subfield", "subfields")
                        ),
                        "2",
                    ),
                    (levels.join(", "), "2"),
                ],
            }
        })
        .collect();
    print_rows(out, pen, &rows)?;
    writeln!(
        out,
        "  `flusso show mapping <index>` breaks one index down; `subfields: false` and \
         `indexed: false` shrink a mapping"
    )?;
    writeln!(out, "  {}", pen.dim(OPT_OUTS_PAGE))?;
    Ok(())
}

/// `sink primary`, `sinks primary, backup`.
fn sink_list(sinks: &[String]) -> String {
    let noun = if sinks.len() == 1 { "sink" } else { "sinks" };
    format!("{noun} {}", sinks.join(", "))
}

/// A level's fields by kind, the kinds it has none of left out.
fn kinds(level: &LevelCost) -> String {
    let strings = |name: &str, fields: StringFields| {
        (fields.total() > 0).then(|| {
            if fields.with_subfields > 0 {
                format!(
                    "{name} {} ({} with subfields)",
                    fields.total(),
                    fields.with_subfields
                )
            } else {
                format!("{name} {}", fields.total())
            }
        })
    };
    let plain = |name: &str, n: usize| (n > 0).then(|| format!("{name} {n}"));
    [
        strings("text", level.text),
        strings("keyword", level.keyword),
        plain("number", level.numbers),
        plain("date", level.dates),
        plain("boolean", level.booleans),
        plain("geo", level.geo),
        plain("other", level.other),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ")
}

/// The disagreements found checking the declared schema against the database,
/// warnings first and errors last, so what fails is at the bottom. Errors are
/// red, warnings yellow. Prints nothing when there are none.
pub(crate) fn diagnostics(
    out: &mut impl Write,
    pen: Pen,
    diagnostics: &[Diagnostic],
) -> Result<()> {
    if diagnostics.is_empty() {
        return Ok(());
    }
    section(out, pen, "Database validation")?;
    diagnostic_lines(out, pen, diagnostics)
}

/// The disagreements found with no database (`check --offline`), warnings
/// first and errors last. Prints nothing when there are none.
pub(crate) fn offline_diagnostics(
    out: &mut impl Write,
    pen: Pen,
    diagnostics: &[Diagnostic],
) -> Result<()> {
    if diagnostics.is_empty() {
        return Ok(());
    }
    section(out, pen, "Schema validation")?;
    diagnostic_lines(out, pen, diagnostics)
}

fn diagnostic_lines(out: &mut impl Write, pen: Pen, diagnostics: &[Diagnostic]) -> Result<()> {
    let warnings = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Warning);
    let errors = diagnostics.iter().filter(|d| d.severity == Severity::Error);
    for d in warnings.chain(errors) {
        let (label, code) = match d.severity {
            Severity::Error => ("error", "1;31"),
            Severity::Warning => ("warning", "1;33"),
        };
        writeln!(
            out,
            "  {} {}  {}",
            pen.paint(code, &format!("[{label}]")),
            pen.bold(&format!("{}.{}", d.index, d.dotted_path())),
            d.message,
        )?;
    }
    Ok(())
}

/// The gaps in capture `flusso run` won't close, one `[error]` line each,
/// under a heading; the sections that hold their SQL follow them.
pub(crate) fn gaps(out: &mut impl Write, pen: Pen, gaps: &[crate::gaps::Gap]) -> Result<()> {
    if gaps.is_empty() {
        return Ok(());
    }
    section(out, pen, "Capture gaps")?;
    for gap in gaps {
        writeln!(
            out,
            "  {} {}  {}",
            pen.paint("1;31", "[error]"),
            pen.bold(&gap.table.to_string()),
            gap.message,
        )?;
    }
    Ok(())
}

/// Where the lock stands, when that is no problem: one line, `✓` when it is
/// current, a note when there is none or nothing to compare it with.
pub(crate) fn lock(
    out: &mut impl Write,
    pen: Pen,
    at: &crate::lock::LockAt<'_>,
    state: &crate::lock::LockState,
) -> Result<()> {
    match state {
        crate::lock::LockState::Current | crate::lock::LockState::Rewritten { .. } => {
            passed(out, pen, &state.message(at))
        }
        state if state.is_error() => Ok(()),
        state => note(out, pen, &state.message(at)),
    }
}

/// A lock `check` fails on, as an `[error]` line of its own section.
pub(crate) fn lock_error(
    out: &mut impl Write,
    pen: Pen,
    at: &crate::lock::LockAt<'_>,
    state: &crate::lock::LockState,
) -> Result<()> {
    if !state.is_error() {
        return Ok(());
    }
    section(out, pen, "Lock")?;
    writeln!(
        out,
        "  {} {}  {}",
        pen.paint("1;31", "[error]"),
        pen.bold(&at.lock.display().to_string()),
        state.message(at),
    )?;
    Ok(())
}

/// What `flusso check` concluded: the counts, and whether it passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Summary {
    pub(crate) errors: usize,
    pub(crate) warnings: usize,
    /// Run with `--offline`: the database checks were not run.
    pub(crate) offline: bool,
    /// The source server refusal `flusso run` would stop with, which fails
    /// the check too.
    pub(crate) server_refused: bool,
}

impl Summary {
    /// The summary of `diagnostics`, `others` (gaps, a lock `check` fails on
    /// and sinks sharing a cluster, each an error) and `other_warnings` (a
    /// sink not checked), `offline` or not, with the server refused or not.
    pub(crate) fn of(
        diagnostics: &[Diagnostic],
        others: usize,
        other_warnings: usize,
        offline: bool,
        server_refused: bool,
    ) -> Self {
        let count = |severity: Severity| {
            diagnostics
                .iter()
                .filter(|d| d.severity == severity)
                .count()
        };
        Self {
            errors: count(Severity::Error) + others,
            warnings: count(Severity::Warning) + other_warnings,
            offline,
            server_refused,
        }
    }

    /// Whether the check passed: no error, and the server accepted.
    pub(crate) fn passed(&self) -> bool {
        self.errors == 0 && !self.server_refused
    }

    /// The last line of the report, with its `✓` or `✗`.
    pub(crate) fn line(&self) -> String {
        let plural = |n: usize, one: &str| {
            if n == 1 {
                format!("{n} {one}")
            } else {
                format!("{n} {one}s")
            }
        };
        let counts = format!(
            "{}, {}",
            plural(self.errors, "error"),
            plural(self.warnings, "warning")
        );
        if self.server_refused {
            return format!("✗ check failed: flusso run would refuse the source server; {counts}");
        }
        if self.errors > 0 {
            return format!("✗ check failed: {counts}");
        }
        let passed = if self.offline {
            "offline checks passed"
        } else {
            "check passed"
        };
        let warned = if self.warnings > 0 {
            format!(" with {}", plural(self.warnings, "warning"))
        } else {
            String::new()
        };
        let not_run = if self.offline {
            "; database checks not run"
        } else {
            ""
        };
        format!("✓ {passed}{warned}{not_run}")
    }
}

/// The last line of a report, `summary`'s line painted: a failure bold red, a
/// pass with warnings yellow.
pub(crate) fn summary(out: &mut impl Write, pen: Pen, summary: &Summary) -> Result<()> {
    let line = summary.line();
    let painted = match line.strip_prefix("✓ ") {
        None => pen.paint("1;31", &line),
        Some(rest) if summary.warnings > 0 => {
            format!("{} {}", pen.green("✓"), pen.paint("1;33", rest))
        }
        Some(rest) => format!("{} {}", pen.green("✓"), pen.bold(rest)),
    };
    writeln!(out, "{painted}")?;
    Ok(())
}

fn flatten_resolved(fields: &[ResolvedField], depth: usize, rows: &mut Vec<Row>) {
    for field in fields {
        let nullability = if field.nullable {
            ("optional".to_owned(), "33")
        } else {
            ("required".to_owned(), "2")
        };
        rows.push(Row {
            depth,
            name: field.name.to_string(),
            cells: vec![(type_label(&field.mapping), "36"), nullability],
        });
        if field.mapping.indexed {
            flatten_resolved(&field.children, depth + 1, rows);
        }
    }
}

/// A field's mapping type, with a map's key type: `map<text>` for a map whose
/// every key is mapped as `text`. A stored-only field reads `object (not
/// indexed)`, the one property it maps to.
fn type_label(mapping: &config::Mapping) -> String {
    if !mapping.indexed {
        return "object (not indexed)".to_owned();
    }
    match &mapping.map_values {
        Some(values) => format!("map<{}>", values.mapping_type.name()),
        None => mapping.mapping_type.name().to_owned(),
    }
}

/// Print rows with dotted leaders aligning the description columns. The name
/// column is sized to the widest `indent + name`; each cell column to its widest
/// entry — so every column lines up regardless of nesting depth.
fn print_rows(out: &mut impl Write, pen: Pen, rows: &[Row]) -> Result<()> {
    let indent = |depth: usize| depth * 2;
    let name_w = rows
        .iter()
        .map(|r| indent(r.depth) + r.name.chars().count())
        .max()
        .unwrap_or(0);
    let cell_count = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
    let cell_w: Vec<usize> = (0..cell_count)
        .map(|i| {
            rows.iter()
                .filter_map(|r| r.cells.get(i))
                .map(|(t, _)| t.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();

    for row in rows {
        let pad = "  ".repeat(row.depth);
        let used = indent(row.depth) + row.name.chars().count();
        let dots = name_w + 3 - used;
        let leader = pen.dim(&format!(" {} ", ".".repeat(dots.max(2) - 2)));

        write!(out, "  {pad}{}{leader}", pen.bold(&row.name))?;
        for (i, (text, code)) in row.cells.iter().enumerate() {
            if i > 0 {
                write!(out, "  ")?;
            }
            write!(out, "{}", pen.paint(code, text))?;
            if i + 1 < row.cells.len() {
                let col = cell_w.get(i).copied().unwrap_or(0);
                write!(
                    out,
                    "{}",
                    " ".repeat(col.saturating_sub(text.chars().count()))
                )?;
            }
        }
        writeln!(out)?;
    }
    Ok(())
}

/// One port entry's options on a line, `key=value` pairs in key order, without
/// interpreting them: the adapter's description says which fields are secrets,
/// and those are shown as their variable name (`${VAR}`), or, given
/// literally, as `***` whole: a URL can carry a credential in any part.
fn describe_entry(port: Port, entry: &PortEntry) -> String {
    let secrets: Vec<String> = adapters::description(port, &entry.kind)
        .map(|d| d.secrets.clone())
        .unwrap_or_default();
    let mut parts = Vec::new();
    for (key, value) in &entry.options.0 {
        parts.push(format!("{key}={}", describe_value(value, key, &secrets)));
    }
    parts.join(" ")
}

/// `config` as JSON, with every literal secret masked whole as `***`, as the
/// human listing masks it. A secret read from the environment
/// (`{ env = "VAR" }`) names its variable.
pub(crate) fn redacted_config(config: &Config) -> Result<serde_json::Value> {
    let mut document = crate::plain_json::to_value(config)?;
    if let Some(source) = document.get_mut("source") {
        mask_secrets(source, Port::Source, &config.source.kind);
    }
    if let Some(stream) = document.get_mut("stream") {
        mask_secrets(stream, Port::Stream, &config.stream.kind);
    }
    for (name, entry) in &config.sinks {
        if let Some(sink) = document
            .get_mut("sinks")
            .and_then(|sinks| sinks.get_mut(name.as_ref()))
        {
            mask_secrets(sink, Port::Sink, &entry.kind);
        }
    }
    Ok(document)
}

fn mask_secrets(entry: &mut serde_json::Value, port: Port, kind: &str) {
    let secrets: Vec<String> = adapters::description(port, kind)
        .map(|d| d.secrets.clone())
        .unwrap_or_default();
    for path in secrets {
        let mut at = Some(&mut *entry);
        for key in path.split('.') {
            at = at.and_then(|value| value.get_mut(key));
        }
        if let Some(value) = at
            && let serde_json::Value::String(text) = value
        {
            *text = "***".to_owned();
        }
    }
}

fn describe_value(value: &OptionValue, path: &str, secrets: &[String]) -> String {
    let secret = secrets.iter().any(|s| s == path);
    match value {
        OptionValue::Map(map) => {
            if secret && let Some(var) = map.get("env").and_then(OptionValue::as_str) {
                return format!("${{{var}}}");
            }
            let inner: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{k}={}", describe_value(v, &format!("{path}.{k}"), secrets)))
                .collect();
            format!("{{{}}}", inner.join(" "))
        }
        OptionValue::String(_) if secret => "***".to_owned(),
        OptionValue::String(text) => text.clone(),
        OptionValue::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(|v| describe_value(v, path, secrets))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        OptionValue::Bool(b) => b.to_string(),
        OptionValue::Integer(i) => i.to_string(),
        OptionValue::Float(f) => f.to_string(),
        OptionValue::Null => "null".to_owned(),
    }
}

fn describe_soft_delete(sd: &SoftDelete) -> String {
    match sd {
        SoftDelete::Column(c) => format!("column \"{}\"", c.column),
        SoftDelete::Field(f) => format!("field \"{}\"", f.field),
    }
}

/// ANSI escapes have zero display width, so a `{:<width}` pad over a *colored*
/// string under-pads. This returns the extra width the escapes occupy, to add
/// back into the format width when the painted string is padded.
fn pen_pad(pen: Pen, text: &str) -> usize {
    pen.bold(text).chars().count() - text.chars().count()
}

#[cfg(test)]
mod tests {
    use config::{FlussoType, Mapping};

    use super::{Pen, coverage, pre_image, type_label};

    fn gap(table: &str, kept: Option<&str>) -> source::PreImageGap {
        source::PreImageGap {
            table: source::QualifiedTable::new(
                config::DatabaseSchema::try_new("public").unwrap(),
                config::TableName::try_new(table).unwrap(),
            ),
            missing: Vec::new(),
            missing_key: Vec::new(),
            manageable: true,
            blockers: Vec::new(),
            remediation: format!("ALTER TABLE {table} REPLICA IDENTITY FULL;"),
            kept: kept.map(str::to_owned),
        }
    }

    #[test]
    fn a_kept_table_says_why_and_prints_no_sql() {
        let report = source::PreImageReport {
            gaps: Vec::new(),
            partial: vec![gap("teams", None), gap("orders", Some("on an index"))],
        };
        let mut out = Vec::new();
        pre_image(&mut out, Pen { color: false }, &report, false).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains(
                "orders  → kept as is (on an index); updates to this table always rebuild"
            )
        );
        assert!(out.contains("ALTER TABLE teams"));
        assert!(!out.contains("ALTER TABLE orders"), "{out}");
    }

    #[test]
    fn a_partition_without_the_primary_key_says_a_delete_stays_and_prints_its_sql() {
        let report = source::PreImageReport {
            gaps: vec![source::PreImageGap {
                missing_key: vec![config::ColumnName::try_new("id").unwrap()],
                manageable: false,
                ..gap("logs", None)
            }],
            partial: Vec::new(),
        };
        let mut out = Vec::new();
        pre_image(&mut out, Pen { color: false }, &report, true).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("logs (primary key id)"), "{out}");
        assert!(
            out.contains(
                "live writes can land under other ids and a delete can leave its document in the \
                 index"
            ),
            "{out}"
        );
        assert!(!out.contains("re-parenting"), "{out}");
        assert!(out.contains("ALTER TABLE logs"), "{out}");
    }

    #[test]
    fn a_publication_line_reads_well_for_one_table_and_for_none() {
        let line = |present: usize| {
            let table = source::QualifiedTable::new(
                config::DatabaseSchema::try_new("public").unwrap(),
                config::TableName::try_new("users").unwrap(),
            );
            let report = source::CoverageReport {
                satisfied: true,
                present: vec![table; present],
                missing: Vec::new(),
                misrouted: Vec::new(),
                manageable: true,
                blockers: Vec::new(),
                remediation: Vec::new(),
            };
            let mut out = Vec::new();
            coverage(&mut out, Pen { color: false }, &report, true).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(
            line(1),
            "✓ publication covers the one table the indexes read\n"
        );
        assert_eq!(
            line(3),
            "✓ publication covers all 3 tables the indexes read\n"
        );
        assert_eq!(line(0), "✓ publication: the indexes read no table\n");
    }

    /// A gap the role could close is printed in full only while management is
    /// off; with it on, the section is one line (`check::tests`).
    #[test]
    fn a_gap_the_role_could_close_with_management_off_prints_its_sql() {
        let users = source::QualifiedTable::new(
            config::DatabaseSchema::try_new("public").unwrap(),
            config::TableName::try_new("users").unwrap(),
        );
        let report = source::CoverageReport {
            satisfied: false,
            present: Vec::new(),
            missing: vec![users],
            misrouted: Vec::new(),
            manageable: true,
            blockers: Vec::new(),
            remediation: vec!["ALTER PUBLICATION flusso ADD TABLE public.users;".to_owned()],
        };
        let mut out = Vec::new();
        coverage(&mut out, Pen { color: false }, &report, false).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("automatic management is disabled"), "{out}");
        assert!(
            out.contains("ALTER PUBLICATION flusso ADD TABLE public.users;"),
            "{out}"
        );
        assert!(!out.contains("will be fixed automatically"), "{out}");
    }

    #[test]
    fn a_map_reads_as_its_key_type() {
        let mut map = Mapping::of_type(&FlussoType::Json);
        map.map_values = Some(Box::new(Mapping::of_type(&FlussoType::Text)));
        assert_eq!(type_label(&map), "map<text>");
        assert_eq!(type_label(&Mapping::of_type(&FlussoType::Long)), "long");
    }

    #[test]
    fn a_stored_only_field_reads_as_an_unindexed_object() {
        let mut stored = Mapping::of_type(&FlussoType::Json);
        stored.indexed = false;
        assert_eq!(type_label(&stored), "object (not indexed)");
    }
}
