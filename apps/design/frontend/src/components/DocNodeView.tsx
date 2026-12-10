import { Handle, Position, type NodeProps } from "@xyflow/react";
import { useCallback, useRef, useState, type ReactNode } from "react";
import { ChevronDownIcon } from "lucide-react";
import { SCALAR_TYPES, type ColumnShape, type DiagnosticDto, type FlussoType } from "../api";
import { KIND_HELP } from "../fields";
import { fieldIncomplete, nameIncomplete } from "../model/complete";
import * as edit from "../model/edit";
import { suggestRelations, type RelationSuggestion } from "../model/relations";
import { fieldAtPath, namePath, nodeFields, type DocNode, type LeafField } from "../model/tree";
import { useT } from "../i18n";
import { useDesign } from "../state";
import { errorsFor, scriptPath } from "../model/scripts";
import { useDesignStore } from "../store/design";
import { kindColorClass, typeClass } from "../theme";
import { Hint } from "./Hint";
import { Icon } from "./Icon";
import { Select, Text } from "./widgets";
import { Checkbox } from "@flusso/ui/components/checkbox";
import {
  Command,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@flusso/ui/components/command";
import { Popover, PopoverContent, PopoverTrigger } from "@flusso/ui/components/popover";
import { cn } from "@flusso/ui/cn";
import { sqlName, trimmed } from "../model/names";
import { siblingNames } from "../model/selection";
import { keepsNameDraft, settleNameDraft, useNameDraft } from "./nameDraft";
import { useFieldNameRefusal, useRenameProblemText, useSqlNameRefusal } from "./nameRefusal";

const FIELD_KINDS = ["object", "geo", "map", "custom", "constant", "script"] as const;
const AGG_KINDS = ["count", "exists", "sum", "avg", "min", "max", "ids"] as const;
const JOIN_KINDS = ["belongs_to", "has_one", "has_many", "many_to_many"] as const;
// Order the FK-suggestion groups by how the document usually reads: the tables
// this one points at first, then its back-references, then the m2m sets.
const REL_VERB_ORDER = ["belongs_to", "has_many", "many_to_many"] as const;

export function DocNodeView({ data, selected }: NodeProps) {
  const node = (data as { node: DocNode }).node;
  const { catalog, schema, indexName, apply, select, selection, columnsFor, diagnostics, collapsed, toggleCollapsed } =
    useDesign();
  const { t } = useT();
  const cols = columnsFor(node.table);
  const fields = nodeFields(schema, node.path);
  const [filter, setFilter] = useState("");
  const isCollapsed = collapsed.has(node.id);
  const matches = (name: string) => name.toLowerCase().includes(filter.toLowerCase());

  // Inline rename of a nested node's field name (the root has no field, so it's
  // not renamable here). Renames the node's field by its uid (the node id),
  // like the Inspector's box; Escape cancels, empty/unchanged is a no-op, and a
  // name the Inspector would refuse (another field here has it, or flusso
  // can't read it) is marked with its reason floating under the header, kept
  // on Enter, and dropped when the box is left.
  const [renaming, setRenaming] = useState(false);
  const canRename = node.path.length > 0;
  const fieldRefusal = useFieldNameRefusal();
  const problemText = useRenameProblemText("field");
  const siblings = canRename ? siblingNames(schema, fieldAtPath(schema, node.path)?.uid) : [];
  const refuse = (text: string) => (trimmed(text) ? fieldRefusal(text, siblings) : null);
  const rename = useNameDraft({
    kind: "field",
    row: node.name ?? "",
    refusal: refuse,
    apply: (text) =>
      trimmed(text) ? problemText(useDesignStore.getState().renameField(indexName, node.id, text), text) : null,
  });
  const renameRefused = renaming && rename.text !== null ? rename.refused : null;
  const startRename = () => setRenaming(true);
  // Stable, so a re-render (the palette open over a pending name) doesn't take
  // the focus back.
  const focusOnMount = useCallback((el: HTMLInputElement | null) => el?.focus(), []);
  const pickRootTable = (t: string) => {
    if (!t) return;
    const pk = catalog?.catalog.tables.find((x) => x.name === t)?.primary_key[0];
    apply((s) => edit.setRootMeta(s, { table: t, primary_key: pk }));
  };

  // Field diagnostics carry their path from the root, so a row matches only its
  // own field, not a namesake at another depth or an index-level key (`filters`,
  // `soft_delete`, …), which the root node counts on its own badge. A join is a
  // node, not a row, so a finding on the join itself goes on its header. A node
  // shows a count badge, a row shows its message on hover.
  const here = namePath(schema, node.path);
  // A segment another field at its level shares carries the field's position
  // (`name#3`), so a finding on one of two namesakes badges only that one.
  const atIndex = (d: DiagnosticDto, depth: number, index: number | undefined) => {
    const position = d.positions?.[depth] ?? null;
    return position === null || position === (index ?? -1) + 1;
  };
  const fieldUnder = (d: DiagnosticDto, depth: number) =>
    d.anchor === "field" &&
    d.path.length === depth &&
    here.every((n, i) => d.path[i] === n && atIndex(d, i, node.path[i]));
  const rowDiagnostics = diagnostics.filter((d) => fieldUnder(d, here.length + 1));
  // A row's most severe finding colours it; its title lists every finding.
  const diagOf = (name: string, index: number): DiagnosticDto | undefined => {
    const mine = rowDiagnostics.filter((d) => d.field === name && atIndex(d, here.length, index));
    const first = mine.find((d) => d.severity === "error") ?? mine[0];
    return first && { ...first, message: mine.map((d) => d.message).join("\n") };
  };
  const keyIssues = node.path.length === 0 ? diagnostics.filter((d) => d.anchor === "index_key") : [];
  const selfIssues = node.path.length > 0 ? diagnostics.filter((d) => fieldUnder(d, here.length)) : [];
  const preview = useDesignStore((st) => st.preview);
  const nodeIssues = node.leaves.filter((l) => diagOf(l.name, l.index)).length;
  const self = fieldAtPath(schema, node.path);
  const selfIncomplete = node.path.length > 0 && fieldIncomplete(self ?? undefined);

  const includedByCol = new Map<string, LeafField>();
  for (const l of node.leaves) {
    if (l.column && (SCALAR_TYPES as string[]).includes(l.kind)) includedByCol.set(l.column, l);
  }
  // How many catalog columns are currently included — drives the master
  // (select-all) checkbox: all / none / indeterminate.
  const includedCount = cols.filter((c) => includedByCol.has(c.name)).length;
  const allIncluded = cols.length > 0 && includedCount === cols.length;
  // Leaves not represented by a catalog-column checkbox: special types, or a
  // scalar whose column isn't in the catalog (offline / typed by hand).
  const catalogCols = new Set(cols.map((c) => c.name));
  const extraLeaves = node.leaves.filter(
    (l) => !((SCALAR_TYPES as string[]).includes(l.kind) && l.column && catalogCols.has(l.column)),
  );

  const fieldSelected = (index: number) =>
    selection?.kind === "field" && selection.path.join(".") === node.path.join(".") && selection.index === index;

  const includeColumn = (c: ColumnShape) => {
    // The new scalar appends to the container, so its index is the current count.
    apply((s) => edit.toggleColumn(s, node.path, c.name, true, c.suggested_type ?? "keyword", c.nullable, c.sql_type));
    select({ kind: "field", path: node.path, index: fields.length });
  };
  const excludeColumn = (c: ColumnShape, inc: LeafField) => {
    if (fieldSelected(inc.index)) select(null);
    apply((s) => edit.toggleColumn(s, node.path, c.name, false));
  };

  const visibleCols = cols.filter((c) => matches(c.name));
  const visibleLeaves = extraLeaves.filter((l) => matches(l.name));

  // Multi-select rows (catalog columns *and* special/custom fields alike),
  // file-list style, keyed by name:
  //  · plain click — select this row (an existing field opens the Inspector; an
  //    excluded column starts a single-row selection). Sets the anchor.
  //  · Shift-click  — select the whole range between the anchor and this row.
  //  · Ctrl/Cmd-click — add/remove this row from the current selection.
  // A multi-selection drives the Inspector's bulk include/remove panel. `rowOrder`
  // is the on-screen order (columns then special leaves) so a range spans both.
  const rowOrder = [...visibleCols.map((c) => c.name), ...visibleLeaves.map((l) => l.name)];
  const anchorRow = useRef<string | null>(null);
  const rowsSelected =
    selection?.kind === "columns" && selection.path.join(".") === node.path.join(".") ? selection.names : [];
  const selectRow = (name: string, e: React.MouseEvent, fieldIndex?: number) => {
    if (e.shiftKey && anchorRow.current) {
      const a = rowOrder.indexOf(anchorRow.current);
      const b = rowOrder.indexOf(name);
      if (a >= 0 && b >= 0) {
        select({ kind: "columns", path: node.path, names: rowOrder.slice(Math.min(a, b), Math.max(a, b) + 1) });
        return; // anchor stays so the range can extend
      }
    }
    if (e.ctrlKey || e.metaKey) {
      const set = new Set(rowsSelected.length ? rowsSelected : anchorRow.current ? [anchorRow.current] : []);
      if (set.has(name)) set.delete(name);
      else set.add(name);
      select({ kind: "columns", path: node.path, names: [...set] });
      anchorRow.current = name;
      return;
    }
    anchorRow.current = name;
    if (fieldIndex !== undefined) select({ kind: "field", path: node.path, index: fieldIndex });
    else select({ kind: "columns", path: node.path, names: [name] });
  };
  // Modified clicks must reach the row, not React Flow's node multi-selection.
  const rowPointerDown = (e: React.PointerEvent) => {
    if (e.shiftKey || e.ctrlKey || e.metaKey) e.stopPropagation();
  };

  return (
    <div className={`flow-node kind-${node.kind}${selected ? " selected" : ""}`}>
      <Handle type="target" position={Position.Left} />
      <header
        className="relative"
        onClick={() => select(node.path.length ? { kind: "node", path: node.path } : { kind: "root" })}
      >
        {/* One line whatever the title or badge: the title shrinks to an
            ellipsis and the box covers its slot, so neither a long name nor
            editing one moves a row. */}
        <div className="node-head">
          <button
            className={`chevron${isCollapsed ? " collapsed" : ""}`}
            title={isCollapsed ? t("node.expand") : t("node.collapse")}
            onClick={(e) => {
              e.stopPropagation();
              toggleCollapsed(node.id);
            }}
          >
            <Icon name="chevron" size={12} />
          </button>
          <span className={`badge ${node.kind}`}>{node.kind}</span>
          {/* The box lies over the title, which keeps its place: editing never
            reflows the header, so a press that leaves the box lands where it
            was aimed. */}
          <span className="node-title-slot">
            <span
              className={cn("node-title", renaming && "invisible")}
              title={canRename ? `${node.name ?? ""}\n${t("node.renameHint")}` : (node.name ?? node.table)}
              onDoubleClick={
                canRename
                  ? (e) => {
                      e.stopPropagation();
                      startRename();
                    }
                  : undefined
              }
            >
              {node.name ?? node.table}
            </span>
            {renaming && (
              <input
                className={cn("node-title-edit", renameRefused && "invalid")}
                ref={focusOnMount}
                value={rename.text ?? node.name ?? ""}
                aria-label={t("node.renameField")}
                aria-invalid={renameRefused ? true : undefined}
                title={renameRefused ?? undefined}
                onChange={(e) => rename.change(e.target.value)}
                onClick={(e) => e.stopPropagation()}
                onBlur={(e) => {
                  rename.blur(e);
                  if (!keepsNameDraft(e.relatedTarget)) setRenaming(false);
                }}
                onKeyDown={(e) => {
                  // The page's shortcuts (the palette, Save) reach it, as from
                  // any other box; plain keys stay with the box, not the canvas.
                  if (!e.ctrlKey && !e.metaKey) e.stopPropagation();
                  if (e.key === "Enter") {
                    e.preventDefault();
                    // A refused name stays in the box with its reason; leaving
                    // the box drops it.
                    if (!renameRefused) {
                      rename.settle();
                      setRenaming(false);
                    }
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    rename.drop();
                    setRenaming(false);
                  } else rename.keyDown(e);
                }}
              />
            )}
          </span>
          {nodeIssues > 0 && (
            <span className="issue-badge" title={t("node.diagCount", { n: nodeIssues })}>
              {nodeIssues}
            </span>
          )}
          {selfIssues.length > 0 && (
            <span
              className={cn("issue-badge", selfIssues.every((d) => d.severity === "warning") && "warn")}
              title={[t("node.selfDiagCount", { n: selfIssues.length }), ...selfIssues.map((d) => d.message)].join(
                "\n",
              )}
            >
              {selfIssues.length}
            </span>
          )}
          {keyIssues.length > 0 && (
            <span
              className={cn("issue-badge", keyIssues.every((d) => d.severity === "warning") && "warn")}
              title={[
                t("node.keyDiagCount", { n: keyIssues.length }),
                ...keyIssues.map((d) => `${d.field}: ${d.message}`),
              ].join("\n")}
            >
              {keyIssues.length}
            </span>
          )}
          {selfIncomplete && (
            <span
              className="issue-badge warn"
              title={nameIncomplete(self ?? undefined) ? t("node.nameIncomplete") : t("node.joinIncomplete")}
            >
              !
            </span>
          )}
        </div>
        {node.path.length > 0 && (
          <button
            className="x"
            title={t("common.remove")}
            onClick={(e) => {
              e.stopPropagation();
              settleNameDraft();
              apply((s) => edit.removeNode(s, node.path));
              select(null);
            }}
          >
            <Icon name="close" size={13} />
          </button>
        )}
        <div className="node-sub">
          {node.table}
          {node.primaryKey ? ` · ${t("node.pk")}: ${node.primaryKey}` : ""}
          {node.leaves.length > 0 ? ` · ${t("node.fields", { n: node.leaves.length })}` : ""}
        </div>
        {renameRefused && (
          <div className="rename-refused pointer-events-none absolute top-full right-0 left-0 z-20 rounded-b border border-danger-border bg-background px-2 py-1 text-2xs text-destructive shadow">
            {renameRefused}
          </div>
        )}
      </header>

      {node.kind === "root" && !node.table ? (
        <div className="empty-state flex flex-col gap-2 p-3 text-2xs text-muted-foreground">
          <span>{t("node.pickRoot")}</span>
          {(catalog?.catalog.tables.length ?? 0) > 0 ? (
            <Select<string>
              value=""
              placeholder={t("node.chooseTable")}
              options={catalog?.catalog.tables.map((tbl) => tbl.name) ?? []}
              onChange={pickRootTable}
            />
          ) : (
            <RootTableInput onPick={pickRootTable} />
          )}
        </div>
      ) : (
        // Collapse animates height-to-auto via the 0fr ⇄ 1fr grid-row trick (same
        // as the preview's document tree); the body stays mounted, `inert` while
        // collapsed so the clipped inputs can't be tabbed into.
        <div
          className={cn(
            "grid transition-[grid-template-rows] duration-200 ease-out motion-reduce:transition-none",
            isCollapsed ? "grid-rows-[0fr]" : "grid-rows-[1fr]",
          )}
        >
          <div className="min-h-0 overflow-hidden" inert={isCollapsed}>
            <>
              {cols.length > 0 && (
                <div className="col-tools flex items-center gap-1.5 px-2 pt-2" onClick={(e) => e.stopPropagation()}>
                  <Text
                    className="col-filter flex-1"
                    value={filter}
                    onChange={setFilter}
                    placeholder={t("node.filterCols")}
                  />
                  <Hint label={allIncluded ? t("node.clearAll") : t("node.includeAll")} side="top">
                    <Checkbox
                      className="size-4"
                      aria-label={allIncluded ? t("node.clearAll") : t("node.includeAll")}
                      checked={allIncluded ? true : includedCount === 0 ? false : "indeterminate"}
                      onCheckedChange={() =>
                        apply((s) =>
                          allIncluded
                            ? edit.clearColumns(s, node.path)
                            : edit.includeColumns(
                                s,
                                node.path,
                                cols.map((c) => ({
                                  name: c.name,
                                  ty: c.suggested_type,
                                  nullable: c.nullable,
                                  sqlType: c.sql_type,
                                })),
                              ),
                        )
                      }
                    />
                  </Hint>
                </div>
              )}

              <div className="node-cols px-2 py-1.5">
                {visibleCols.map((c) => {
                  const inc = includedByCol.get(c.name);
                  const renamed = inc && inc.name !== c.name;
                  const diag = inc ? diagOf(inc.name, inc.index) : undefined;
                  // Required/default state, relative to the source column, so it
                  // reads at a glance: a dot = required (muted when it just mirrors a
                  // NOT NULL column, accent when it overrides a nullable one), and an
                  // `=` when a default fills the gap. No dot = optional.
                  const field = inc ? fields[inc.index] : undefined;
                  const col = field && "column" in field.source ? field.source.column : undefined;
                  const required = !!col && !col.nullable;
                  const override = required && c.nullable;
                  const hasDefault = col?.default !== undefined;
                  const rowSelected = rowsSelected.includes(c.name) || (inc !== undefined && fieldSelected(inc.index));
                  const incomplete = fieldIncomplete(field);
                  return (
                    <div
                      className={`col-row${inc ? " on" : ""}${rowSelected ? " sel" : ""}${diag ? ` diag-${diag.severity}` : ""}${incomplete ? " diag-warning" : ""}`}
                      key={c.name}
                      title={diag?.message ?? (incomplete ? t("node.incomplete") : undefined)}
                      onPointerDown={rowPointerDown}
                      onClick={(e) => selectRow(c.name, e, inc?.index)}
                    >
                      <Checkbox
                        checked={!!inc}
                        aria-label={c.name}
                        onPointerDown={(e) => e.stopPropagation()}
                        onClick={(e) => e.stopPropagation()}
                        onCheckedChange={(ch) => (ch === true ? includeColumn(c) : inc && excludeColumn(c, inc))}
                      />
                      <span className="col-name" title={renamed ? t("node.columnOf", { name: c.name }) : undefined}>
                        {inc ? inc.name : c.name}
                        {renamed ? <span className="col-from"> ← {c.name}</span> : null}
                      </span>
                      {required && (
                        <span
                          className={`col-req${override ? " override" : ""}`}
                          title={override ? t("node.reqOverride") : t("node.reqAligned")}
                        >
                          *
                        </span>
                      )}
                      {hasDefault && (
                        <span className="col-default" title={t("node.colDefault")}>
                          =
                        </span>
                      )}
                      {field?.emit === false && (
                        <span className="col-hidden text-2xs text-muted-foreground" title={t("node.inputOnly")}>
                          ⊘
                        </span>
                      )}
                      {(() => {
                        const label = inc ? (inc.ty as string) : typeLabel(c.suggested_type);
                        return <span className={`col-type ${typeClass(label)}`}>{label}</span>;
                      })()}
                    </div>
                  );
                })}

                {visibleLeaves.map((l) => {
                  const diag = diagOf(l.name, l.index);
                  const leaf = fields[l.index];
                  const incomplete = fieldIncomplete(leaf);
                  const scriptErrors = errorsFor(preview?.script_errors, scriptPath(schema, node.path, l.index));
                  const hidden = leaf?.emit === false;
                  const rowTitle =
                    diag?.message ??
                    scriptErrors[0]?.message ??
                    (incomplete ? t("node.incomplete") : hidden ? t("node.inputOnly") : undefined);
                  const leafSelected = rowsSelected.includes(l.name) || fieldSelected(l.index);
                  return (
                    <div
                      className={`col-row special${leafSelected ? " sel" : ""}${diag ? ` diag-${diag.severity}` : ""}${scriptErrors.length ? " diag-error" : ""}${incomplete ? " diag-warning" : ""}${hidden ? " opacity-60" : ""}`} // colours: state fade
                      key={`x${l.index}`}
                      title={rowTitle}
                      onPointerDown={rowPointerDown}
                      onClick={(e) => selectRow(l.name, e, l.index)}
                    >
                      <span className="leaf-kind">{l.kind}</span>
                      <span className="col-name">{l.name}</span>
                      <button
                        className="x"
                        title={t("common.remove")}
                        aria-label={t("common.remove")}
                        onClick={(e) => {
                          e.stopPropagation();
                          settleNameDraft();
                          apply((s) => edit.removeAt(s, node.path, l.index));
                        }}
                      >
                        <Icon name="close" size={13} />
                      </button>
                    </div>
                  );
                })}

                {cols.length === 0 && (
                  <ManualColumn onAdd={(name) => apply((s) => edit.toggleColumn(s, node.path, name, true))} />
                )}
              </div>

              <footer className="node-add flex flex-col gap-1.5 border-t border-border p-2">
                {catalog && (
                  <RelationPicker
                    suggestions={suggestRelations(catalog, node.table)}
                    onPick={(sg) => apply((s) => edit.addField(s, node.path, sg.build()))}
                  />
                )}
                <div className="add-menus flex gap-1.5">
                  <AddMenu
                    label={t("node.addJoin")}
                    kinds={JOIN_KINDS}
                    onPick={(k) => {
                      // addSpecial appends, so the new field's index is the current count;
                      // select it so the inspector opens on the (incomplete) new join.
                      apply((s) => edit.addSpecial(s, node.path, k));
                      select({ kind: "field", path: node.path, index: fields.length });
                    }}
                  />
                  <FieldMenu
                    onPick={(k) => {
                      apply((s) => edit.addSpecial(s, node.path, k));
                      select({ kind: "field", path: node.path, index: fields.length });
                    }}
                  />
                </div>
              </footer>
            </>
          </div>
        </div>
      )}

      <Handle type="source" position={Position.Right} />
    </div>
  );
}

function typeLabel(ty?: FlussoType): string {
  if (!ty) return "";
  return typeof ty === "string" ? ty : "object" in ty ? "?" : "map" in ty ? "map" : "custom";
}

/// A flat action menu (value stays `""`, each pick fires `onPick`). Used for
/// `+ join`, whose four relation kinds need no grouping or search.
function AddMenu({ label, kinds, onPick }: { label: string; kinds: readonly string[]; onPick: (k: string) => void }) {
  const { t } = useT();
  // Each kind carries its hue (relation kinds + geo) and a one-line description.
  const opts = kinds.map((k) => ({
    label: k,
    value: k,
    description: KIND_HELP[k] ? t(KIND_HELP[k]) : undefined,
    className: kindColorClass(k),
  }));
  return <Select<string> value="" placeholder={label} options={opts} onChange={onPick} className="add-menu flex-1" />;
}

interface MenuEntry {
  /// Unique within the menu; combined with the label as the cmdk search text.
  key: string;
  label: string;
  detail?: string;
  className?: string;
  onSelect: () => void;
}

interface MenuSection {
  heading: string;
  entries: MenuEntry[];
}

/// A searchable, grouped popover menu — the shared shell behind the footer's
/// suggestion pickers. The cmdk list is bounded and scrolls on its own, and the
/// Popover is `modal` + portalled: without `modal` the enclosing React Flow node
/// swallows the outside pointer-down before Radix's dismiss layer sees it (so it
/// wouldn't close on an outside click), and the portal keeps the wheel away from
/// React Flow's zoom.
function SearchMenu({
  trigger,
  placeholder,
  sections,
}: {
  trigger: ReactNode;
  placeholder: string;
  sections: MenuSection[];
}) {
  const { t } = useT();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const dismiss = (fn: () => void) => {
    fn();
    setOpen(false);
    setQuery("");
  };
  return (
    <Popover open={open} onOpenChange={setOpen} modal>
      <PopoverTrigger asChild>{trigger}</PopoverTrigger>
      <PopoverContent
        className="w-auto max-w-[92vw] min-w-(--radix-popover-trigger-width) p-0"
        onClick={(e) => e.stopPropagation()}
      >
        <Command>
          <CommandInput value={query} onValueChange={setQuery} placeholder={placeholder} />
          <CommandList className="max-h-80">
            <CommandEmpty>{t("common.noMatch")}</CommandEmpty>
            {sections.map((s) => (
              <CommandGroup key={s.heading} heading={s.heading}>
                {s.entries.map((e) => (
                  <CommandItem key={e.key} value={`${e.label} ${e.key}`} onSelect={() => dismiss(e.onSelect)}>
                    <div className="flex min-w-0 flex-col gap-0.5">
                      <span className={cn("truncate font-mono", e.className)}>{e.label}</span>
                      {e.detail && <span className="text-2xs text-muted-foreground">{e.detail}</span>}
                    </div>
                  </CommandItem>
                ))}
              </CommandGroup>
            ))}
          </CommandList>
        </Command>
      </PopoverContent>
    </Popover>
  );
}

/// The FK-relationship picker: a searchable, verb-grouped popover over every
/// suggested relation (`belongs_to`/`has_many`/`many_to_many`). Collapsing them
/// behind one trigger is what keeps a hub table's node from running off the
/// canvas.
function RelationPicker({
  suggestions,
  onPick,
}: {
  suggestions: RelationSuggestion[];
  onPick: (sg: RelationSuggestion) => void;
}) {
  const { t } = useT();
  if (suggestions.length === 0) return null;
  const sections = REL_VERB_ORDER.map((verb) => ({
    heading: verb,
    entries: suggestions
      .filter((s) => s.verb === verb)
      .map((sg) => ({
        key: sg.key,
        label: sg.target,
        detail: sg.detail,
        className: kindColorClass(sg.verb),
        onSelect: () => onPick(sg),
      })),
  })).filter((s) => s.entries.length > 0);
  return (
    <SearchMenu
      placeholder={t("node.searchRelations")}
      sections={sections}
      trigger={
        <button className="suggest flex w-full items-center gap-1.5" title={t("node.addRelationHint")}>
          <Icon name="plus" size={12} />
          {t("node.addRelation", { n: suggestions.length })}
        </button>
      }
    />
  );
}

/// The `+ field` picker: the special field + aggregate kinds, grouped and
/// searchable (same shell as the relation picker). Its trigger mirrors the
/// neutral `+ join` menu button beside it.
function FieldMenu({ onPick }: { onPick: (k: string) => void }) {
  const { t } = useT();
  const section = (heading: string, kinds: readonly string[]): MenuSection => ({
    heading,
    entries: kinds.map((k) => ({
      key: k,
      label: k,
      detail: KIND_HELP[k] ? t(KIND_HELP[k]) : undefined,
      className: kindColorClass(k),
      onSelect: () => onPick(k),
    })),
  });
  return (
    <SearchMenu
      placeholder={t("node.searchFields")}
      sections={[section(t("node.fieldGroup"), FIELD_KINDS), section(t("node.aggGroup"), AGG_KINDS)]}
      trigger={
        <button
          className="add-menu flex h-8 flex-1 cursor-pointer items-center justify-between gap-2 rounded-md border border-border bg-secondary px-2.5 py-1 text-sm whitespace-nowrap text-muted-foreground transition-colors outline-none hover:border-muted-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-focus"
          title={t("node.addField")}
        >
          {t("node.addField")}
          <ChevronDownIcon className="size-4 shrink-0 text-muted-foreground" />
        </button>
      }
    />
  );
}

/// Type a column name the catalog doesn't list (offline, or a view) and Enter to
/// add it, as flusso reads it (lowercased). A name flusso can't read is marked
/// and not added.
function ManualColumn({ onAdd }: { onAdd: (name: string) => void }) {
  const { t } = useT();
  const [name, setName] = useState("");
  const refusal = useSqlNameRefusal()(name);
  return (
    <SqlNameInput
      className="manual-col w-full text-xs"
      value={name}
      refusal={refusal}
      onChange={setName}
      placeholder={t("node.addColumn")}
      onEnter={() => {
        onAdd(sqlName(name));
        setName("");
      }}
    />
  );
}

/// The empty-state root-table entry (when the catalog has no tables to pick),
/// read as flusso reads a table name.
function RootTableInput({ onPick }: { onPick: (table: string) => void }) {
  const { t } = useT();
  const [name, setName] = useState("");
  const refusal = useSqlNameRefusal()(name);
  return (
    <SqlNameInput
      value={name}
      refusal={refusal}
      onChange={setName}
      placeholder={t("node.rootTableEnter")}
      onEnter={() => onPick(sqlName(name))}
    />
  );
}

/// A table or column name box committed with Enter, only when it holds a name
/// flusso reads; otherwise the reason shows under it.
function SqlNameInput({
  value,
  refusal,
  onChange,
  onEnter,
  placeholder,
  className,
}: {
  value: string;
  refusal: string | null;
  onChange: (v: string) => void;
  onEnter: () => void;
  placeholder: string;
  className?: string;
}) {
  return (
    <span className="flex flex-col gap-0.5">
      <Text
        className={className}
        value={value}
        invalid={!!refusal}
        onChange={onChange}
        placeholder={placeholder}
        onKeyDown={(e) => {
          if (e.key === "Enter" && sqlName(value) && !refusal) onEnter();
        }}
      />
      {refusal && <span className="text-2xs text-destructive">{refusal}</span>}
    </span>
  );
}
