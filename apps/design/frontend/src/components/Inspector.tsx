import { ChevronDown, ChevronUp, Copy, Trash2, X } from "lucide-react";
import pluralize from "pluralize";
import { lazy, Suspense, useEffect, useRef, useState } from "react";
import {
  NUMERIC_TYPES,
  SCALAR_TYPES,
  SCRIPT_TYPES,
  api,
  type Aggregate,
  type AggregateKey,
  type AggregateOp,
  type Column,
  type ColumnPair,
  type ColumnShape,
  type ExpressionCheck,
  type Field,
  type FieldSource,
  type FlussoType,
  type Join,
  type JoinKind,
  type Script,
  type SoftDelete,
  type Through,
  type ViaHop,
} from "../api";
import { AGGREGATE_OPS, KIND_HELP, LEAF_TYPES, withAggregateOp } from "../fields";
import { useT, type Translate } from "../i18n";
import * as edit from "../model/edit";
import { fieldNameProblem } from "../model/names";
import { renameChips } from "../model/renameChips";
import { siblingNames } from "../model/selection";
import { RowIds } from "../model/rowIds";
import { errorsFor, retypeScript, scriptPath } from "../model/scripts";
import { useDesignStore } from "../store/design";
import { effectiveTable, fieldAtPath, joinOf, nodeFields, pathLabels } from "../model/tree";
import { useDesign } from "../state";
import { LABEL } from "../styles";
import { drasticTypeChange, typeClass } from "../theme";
import { Button } from "@flusso/ui/components/button";
import { cn } from "@flusso/ui/cn";
import { Hint } from "./Hint";
import { settleNameDraft, useNameDraft } from "./nameDraft";
import { useFieldNameRefusal, useRenameProblemText } from "./nameRefusal";
import { ValueTargetContext } from "./valueTarget";
import { Filters } from "./Filters";
import {
  AddButton,
  Block,
  Bridge,
  Check,
  ColumnPicker,
  Drawer,
  Field as Row,
  GenericInput,
  Num,
  RemoveButton,
  SectionTitle,
  Select,
  TablePicker,
  Text,
} from "./widgets";

/// The verb-agnostic view of an [`AggregateOp`]: which op it is, and the column
/// it reads (null for `count`/`exists`/`ids`, which read no column).
// CodeMirror loads with the first script field opened, not with the app.
const ScriptEditor = lazy(() => import("./ScriptEditor").then((m) => ({ default: m.ScriptEditor })));

function aggOpKind(op: AggregateOp): "count" | "exists" | "sum" | "avg" | "min" | "max" | "ids" {
  if (typeof op === "string") return op;
  if ("sum" in op) return "sum";
  if ("avg" in op) return "avg";
  if ("min" in op) return "min";
  if ("max" in op) return "max";
  return "ids";
}
function aggOpColumn(op: AggregateOp): string | null {
  if (typeof op === "string" || "ids" in op) return null;
  if ("sum" in op) return op.sum;
  if ("avg" in op) return op.avg;
  if ("min" in op) return op.min;
  return op.max;
}

/// Scalar-type options for the field TYPE dropdown: each carries its colour
/// family (so the list is colour-coded like the canvas) and a one-line
/// description shown under the label. Literal `t("typeDesc.*")` calls keep the
/// i18n checker able to see every key.
function scalarTypeOptions(t: Translate) {
  const desc: Record<string, string> = {
    text: t("typeDesc.text"),
    identifier: t("typeDesc.identifier"),
    keyword: t("typeDesc.keyword"),
    enum: t("typeDesc.enum"),
    uuid: t("typeDesc.uuid"),
    boolean: t("typeDesc.boolean"),
    short: t("typeDesc.short"),
    integer: t("typeDesc.integer"),
    long: t("typeDesc.long"),
    float: t("typeDesc.float"),
    double: t("typeDesc.double"),
    decimal: t("typeDesc.decimal"),
    date: t("typeDesc.date"),
    timestamp: t("typeDesc.timestamp"),
    binary: t("typeDesc.binary"),
    json: t("typeDesc.json"),
  };
  return SCALAR_TYPES.map((ty) => {
    const name = ty as string;
    return { label: name, value: name, description: desc[name], className: `font-mono ${typeClass(name)}` };
  });
}

function Breadcrumb() {
  const { schema, selection } = useDesign();
  if (!selection) return null;
  const root = schema.table || "(root)";
  let crumbs: string[];
  if (selection.kind === "field") {
    const field = nodeFields(schema, selection.path)[selection.index];
    crumbs = [root, ...pathLabels(schema, selection.path), field?.field ?? "?"];
  } else if (selection.kind === "node") crumbs = [root, ...pathLabels(schema, selection.path)];
  else crumbs = [root];
  return <div className="crumbs min-w-0 truncate text-2xs text-muted-foreground">{crumbs.join(" › ")}</div>;
}

// Delete/duplicate act on a node or field; the index root has neither, so only
// close shows for it.
function HeaderActions() {
  const { selection, apply, select } = useDesign();
  const { t } = useT();
  if (!selection) return null;
  const canModify = (selection.kind === "node" && selection.path.length > 0) || selection.kind === "field";
  const duplicate = () => {
    settleNameDraft();
    if (selection.kind === "node") {
      apply((s) => edit.duplicateNode(s, selection.path));
      select({ kind: "node", path: [...selection.path.slice(0, -1), selection.path[selection.path.length - 1] + 1] });
    } else if (selection.kind === "field") {
      apply((s) => edit.duplicateAt(s, selection.path, selection.index));
      select({ kind: "field", path: selection.path, index: selection.index + 1 });
    }
  };
  const remove = () => {
    settleNameDraft();
    if (selection.kind === "node") apply((s) => edit.removeNode(s, selection.path));
    else if (selection.kind === "field") apply((s) => edit.removeAt(s, selection.path, selection.index));
    select(null);
  };
  return (
    <div className="-my-1 -mr-1.5 flex shrink-0 items-center gap-0.5">
      {canModify && (
        <>
          <Hint label={t("inspector.delete")}>
            <Button
              variant="ghost"
              size="icon-sm"
              className="text-destructive hover:bg-danger-surface hover:text-destructive"
              aria-label={t("inspector.delete")}
              onClick={remove}
            >
              <Trash2 />
            </Button>
          </Hint>
          <Hint label={t("inspector.duplicate")}>
            <Button variant="ghost" size="icon-sm" aria-label={t("inspector.duplicate")} onClick={duplicate}>
              <Copy />
            </Button>
          </Hint>
        </>
      )}
      <Hint label={t("inspector.close")}>
        <Button variant="ghost" size="icon-sm" aria-label={t("inspector.close")} onClick={() => select(null)}>
          <X />
        </Button>
      </Hint>
    </div>
  );
}
/// snake_case / "spaced" → camelCase, the usual document-field convention.
const camel = (s: string) =>
  s.replace(/[_\s]+(.)/g, (_m, c: string) => c.toUpperCase()).replace(/^(.)/, (_m, c: string) => c.toLowerCase());
const pascal = (s: string) => {
  const c = camel(s);
  return c.charAt(0).toUpperCase() + c.slice(1);
};
/// Singularise / pluralise a table name for a suggested element name
/// (`orders → order`, `addresses → address`, `people → person`). Backed by
/// `pluralize`, so irregulars and uncountables (`series`, `status`) are correct.
const singular = (s: string) => pluralize.singular(s);
const plural = (s: string) => pluralize.plural(s);

/// One-click name suggestions for the document field, by what the field draws
/// from: a column offers itself + its camelCase; a join its table singular; an
/// aggregate an op-flavoured name. The row hides the current name in place.
function nameSuggestions(field: Field): string[] {
  const s = field.source;
  if ("column" in s) {
    const col = s.column.column;
    return [col, camel(col)];
  }
  if ("geo" in s) return ["location", "coordinates", camel(s.geo.lat)];
  if ("constant" in s) return [];
  if ("relation" in s) {
    if ("join" in s.relation) {
      const tbl = s.relation.join.table;
      const k = s.relation.join.kind;
      const many = "has_many" in k || "many_to_many" in k;
      // A to-many field reads best plural; a to-one, singular. Guarantee the
      // form even when the table itself is named the other way.
      const base = many ? plural(tbl) : singular(tbl);
      return [...new Set([camel(base), base, tbl])];
    }
    const agg = s.relation.aggregate;
    const op = aggOpKind(agg.op);
    const col = aggOpColumn(agg.op) ?? "";
    if (op === "count") return [`${camel(singular(agg.table))}Count`, `${camel(agg.table)}Count`];
    if (op === "ids") return [`${camel(singular(agg.table))}Ids`];
    if (op === "exists") return [`has${pascal(singular(agg.table))}`];
    return col ? [camel(col), `${camel(col)}${pascal(op)}`] : [];
  }
  return [];
}

export function Inspector() {
  const { selection, schema, indexName } = useDesign();
  // The index row's id, not its name: renaming the index must not re-mount the panel.
  const indexId = useDesignStore((s) => s.doc?.config.index?.find((e) => e.name === indexName)?.id) ?? indexName;
  const { t } = useT();
  if (!selection) return <div className="inspector empty">{t("inspector.selectPrompt")}</div>;
  if (selection.kind === "columns") return <ColumnsInspector path={selection.path} names={selection.names} />;
  // Keyed by the selected field, so selecting another one mounts a fresh panel
  // instead of handing this one's boxes (and what they hold) to that field.
  const key =
    selection.kind === "root"
      ? indexId
      : selection.kind === "node"
        ? `${indexId}/${fieldAtPath(schema, selection.path)?.uid ?? selection.path.join(".")}`
        : `${indexId}/${nodeFields(schema, selection.path)[selection.index]?.uid ?? `${selection.path.join(".")}:${selection.index}`}`;
  return (
    <>
      <div className="mb-2.5 flex items-center justify-between gap-2">
        <Breadcrumb />
        <HeaderActions />
      </div>
      {selection.kind === "root" ? (
        <RootInspector key={key} />
      ) : selection.kind === "node" ? (
        <NodeInspector key={key} path={selection.path} />
      ) : (
        <FieldInspector key={key} path={selection.path} index={selection.index} />
      )}
    </>
  );
}

/// The bulk panel shown when several rows are multi-selected on a node. Rows can
/// be catalog columns (which can be included/removed) or special fields
/// (aggregates/geo/map/custom…, which can only be removed). "Include" adds the
/// selected catalog columns that aren't in yet; "Remove" drops every selected
/// row that's present — one edit each.
function ColumnsInspector({ path, names }: { path: number[]; names: string[] }) {
  const { schema, apply, columnsFor, select } = useDesign();
  const { t } = useT();
  const table = effectiveTable(schema, path);
  const shape = new Map(columnsFor(table).map((c) => [c.name, c]));
  // Row identities currently present: an included catalog column by its source
  // column name, and every other field by its field name.
  const present = new Set(
    nodeFields(schema, path).map((f) =>
      "column" in f.source && typeof f.source.column.ty === "string" ? f.source.column.column : f.field,
    ),
  );
  const toInclude = names.filter((n) => shape.has(n) && !present.has(n));
  const toRemove = names.filter((n) => present.has(n));
  const includeAll = () =>
    apply((s) =>
      edit.includeColumns(
        s,
        path,
        toInclude.map((n) => ({
          name: n,
          ty: shape.get(n)?.suggested_type,
          nullable: shape.get(n)?.nullable,
          sqlType: shape.get(n)?.sql_type,
        })),
      ),
    );
  const removeAll = () => {
    apply((s) => edit.removeFields(s, path, names));
    select(null);
  };
  return (
    <div className="inspector">
      <div className="mb-2.5 flex items-center justify-between gap-2">
        <span className="text-sm font-semibold">{t("inspector.columnsSelected", { n: names.length })}</span>
        <Button variant="ghost" size="icon-sm" aria-label={t("inspector.close")} onClick={() => select(null)}>
          <X />
        </Button>
      </div>
      <div className="mb-3 flex flex-wrap gap-1">
        {names.map((n) => (
          <span
            key={n}
            className={cn(
              "rounded border px-1.5 py-0.5 font-mono text-2xs",
              present.has(n) ? "border-accent-border text-primary" : "border-border text-muted-foreground",
            )}
          >
            {n}
          </span>
        ))}
      </div>
      <div className="flex flex-col gap-1.5">
        <Button size="sm" disabled={!toInclude.length} onClick={includeAll}>
          {t("inspector.includeSelected", { n: toInclude.length })}
        </Button>
        <Button size="sm" variant="secondary" disabled={!toRemove.length} onClick={removeAll}>
          {t("inspector.removeSelected", { n: toRemove.length })}
        </Button>
      </div>
    </div>
  );
}

function RootInspector() {
  const { schema, apply, catalog, columnsFor } = useDesign();
  const { t } = useT();
  const tables = catalog?.catalog.tables.map((tbl) => tbl.name) ?? [];
  const junctions = new Set(catalog?.junctions.map((j) => j.table.table) ?? []);
  const colShapes = columnsFor(schema.table);
  return (
    <div className="inspector">
      <SectionTitle className="mt-0">{t("inspector.indexRoot")}</SectionTitle>
      <Block variant="src" title={t("inspector.fromDb")}>
        <Row label={t("inspector.rootTable")}>
          <TablePicker
            value={schema.table}
            tables={tables}
            junctions={junctions}
            onChange={(table) => apply((s) => edit.setRootMeta(s, { table }))}
          />
        </Row>
        <Row label={t("inspector.schema")}>
          <Text
            value={schema.db_schema}
            onChange={(db_schema) => apply((s) => edit.setRootMeta(s, { db_schema }))}
            placeholder="public"
          />
        </Row>
        <Row label="primary_key">
          <ColumnPicker
            value={schema.primary_key ?? ""}
            columns={colShapes}
            onChange={(pk) => apply((s) => edit.setRootMeta(s, { primary_key: pk || undefined }))}
          />
        </Row>
      </Block>
      <SoftDeleteEditor
        value={schema.soft_delete}
        onChange={(soft_delete) => apply((s) => ({ ...s, soft_delete }))}
        columns={colShapes}
      />
      <Drawer title={t("inspector.rootFilters")} count={(schema.filters ?? []).length}>
        <Filters
          value={schema.filters ?? []}
          onChange={(filters) => apply((s) => ({ ...s, filters }))}
          columns={colShapes}
        />
      </Drawer>
    </div>
  );
}

function NodeInspector({ path }: { path: number[] }) {
  const { schema, catalog, columnsFor, indexName } = useDesign();
  const applyTo = useDesignStore((s) => s.applyTo);
  const { t } = useT();
  const field = fieldAtPath(schema, path);
  if (!field) return null;
  const uid = field.uid;
  const setField = (f: Field) =>
    applyTo(indexName, (s) => (uid ? edit.updateField(s, uid, (now) => edit.rebase(field, f, now)) : s));

  if ("group" in field.source) {
    return (
      <div className="inspector">
        <SectionTitle className="mt-0">{t("inspector.objectGroup")}</SectionTitle>
        <div className="no-source">⊘ {t("inspector.groupHint")}</div>
        <Block variant="doc" title={t("inspector.inDoc")}>
          <NameField field={field} set={setField} />
          <EmitToggle field={field} set={setField} />
        </Block>
      </div>
    );
  }

  const join = joinOf(field);
  if (!join) return null;
  const verb = joinVerb(join.kind);
  const tables = catalog?.catalog.tables.map((tbl) => tbl.name) ?? [];
  const junctions = new Set(catalog?.junctions.map((j) => j.table.table) ?? []);
  const relColShapes = columnsFor(join.table);
  const setJoin = (j: Join) => setField({ ...field, source: { relation: { join: j } } });
  const toMany = verb === "has_many" || verb === "many_to_many";

  // A belongs_to's optionality is owned by its FK column (on the parent table):
  // a nullable FK means the target may be absent. Surface it so the required
  // toggle is a guided choice, not a guess. Undefined when the column isn't in
  // the catalog (offline, or hand-typed).
  const btColumn = "belongs_to" in join.kind ? join.kind.belongs_to.column : undefined;
  const parentTable = effectiveTable(schema, path.slice(0, -1));
  const fkNullable = btColumn ? columnsFor(parentTable).find((c) => c.name === btColumn)?.nullable : undefined;

  return (
    <div className="inspector">
      <SectionTitle className="mt-0">
        {t("inspector.join")} · {verb}
      </SectionTitle>
      {KIND_HELP[verb] && <p className="kind-help">{t(KIND_HELP[verb])}</p>}
      <Block variant="src" title={t("inspector.relationship")}>
        <Row label={t("inspector.verb")}>
          <Select
            value={verb}
            options={["belongs_to", "has_one", "has_many", "many_to_many"]}
            onChange={(v) => setJoin({ ...join, kind: blankKind(v), on: v === "many_to_many" ? undefined : join.on })}
          />
        </Row>
        <Row label={t("inspector.table")}>
          <TablePicker
            value={join.table}
            tables={tables}
            junctions={junctions}
            onChange={(table) => setJoin({ ...join, table })}
          />
        </Row>
        <Row label="primary_key">
          <ColumnPicker
            value={join.primary_key}
            columns={relColShapes}
            onChange={(primary_key) => setJoin({ ...join, primary_key })}
          />
        </Row>
        {"belongs_to" in join.kind && (
          <Row label={t("inspector.btColumn")}>
            <ColumnPicker
              value={join.kind.belongs_to.column}
              columns={columnsFor(parentTable)}
              onChange={(c) => setJoin({ ...join, kind: { belongs_to: { column: c } } })}
            />
          </Row>
        )}
        {"has_one" in join.kind && (
          <Row label={t("inspector.fkOnTarget")}>
            <ColumnPicker
              value={join.kind.has_one.foreign_key}
              columns={relColShapes}
              onChange={(c) => setJoin({ ...join, kind: { has_one: { foreign_key: c } } })}
            />
          </Row>
        )}
        {"has_many" in join.kind && (
          <Row label={t("inspector.fkOnTarget")}>
            <ColumnPicker
              value={join.kind.has_many.foreign_key}
              columns={relColShapes}
              onChange={(c) => setJoin({ ...join, kind: { has_many: { foreign_key: c } } })}
            />
          </Row>
        )}
        {"many_to_many" in join.kind && (
          <ThroughEditor
            through={join.kind.many_to_many.through}
            tables={tables}
            junctions={junctions}
            onChange={(through) => setJoin({ ...join, kind: { many_to_many: { through } } })}
          />
        )}
      </Block>
      {verb !== "many_to_many" && (
        <OnEditor
          value={join.on ?? []}
          localColumns={columnsFor(parentTable)}
          relatedColumns={relColShapes}
          onChange={(on) => setJoin({ ...join, on })}
        />
      )}
      {!toMany && fkNullable === true && <Bridge>{t("inspector.fkNullable", { col: btColumn ?? "" })}</Bridge>}
      {!toMany && fkNullable === false && <Bridge>{t("inspector.fkNotNull", { col: btColumn ?? "" })}</Bridge>}
      <Block variant="doc" title={t("inspector.inDoc")}>
        <NameField field={field} set={setField} />
        <div className="nested-note">{t("inspector.nestedNote")}</div>
        {!toMany && (
          <Check
            value={!join.nullable}
            label={t("inspector.required")}
            onChange={(req) => setJoin({ ...join, nullable: !req })}
          />
        )}
        {verb !== "belongs_to" && (
          <OrderByEditor
            value={join.order_by ?? []}
            columns={relColShapes}
            onChange={(order_by) => setJoin({ ...join, order_by })}
          />
        )}
        {toMany && (
          <Row label="limit">
            <Num value={join.limit} onChange={(limit) => setJoin({ ...join, limit })} />
          </Row>
        )}
        <IndexedOptOut
          value={join.indexed ?? true}
          hasOptions={Object.keys(field.options ?? {}).length > 0}
          onChange={(on) => setJoin({ ...join, indexed: on ? undefined : false })}
        />
        <EmitToggle field={field} set={setField} />
      </Block>
      <Drawer title={t("inspector.filters")} count={(join.filters ?? []).length}>
        <Filters
          value={join.filters ?? []}
          columns={relColShapes}
          onChange={(filters) => setJoin({ ...join, filters })}
        />
      </Drawer>
      {"many_to_many" in join.kind && (
        <JunctionFilters
          through={join.kind.many_to_many.through}
          onChange={(through) => setJoin({ ...join, kind: { many_to_many: { through } } })}
        />
      )}
    </div>
  );
}

function FieldInspector({ path, index }: { path: number[]; index: number }) {
  const { schema, catalog, columnsFor, indexName } = useDesign();
  const applyTo = useDesignStore((s) => s.applyTo);
  const { t } = useT();
  const field = nodeFields(schema, path)[index];
  if (!field) return null;
  const table = effectiveTable(schema, path);
  const colShapes = columnsFor(table);
  const tables = catalog?.catalog.tables.map((tbl) => tbl.name) ?? [];
  const junctions = new Set(catalog?.junctions.map((j) => j.table.table) ?? []);
  // Addressed by uid, not by position or name: an edit (a typed value read
  // late) still lands on this field after it was renamed or moved, and on
  // nothing once it was removed.
  const uid = field.uid;
  const set = (f: Field) =>
    applyTo(indexName, (s) => (uid ? edit.updateField(s, uid, (now) => edit.rebase(field, f, now)) : s));
  const target = {
    id: `${indexName}/${uid ?? ""}`,
    label: [indexName, ...pathLabels(schema, path), field.field].join("."),
  };
  const s = field.source;

  // The bound source column, when known — drives the source-guided required/
  // default rule (its nullability) and the type suggestion. Undefined when the
  // column isn't in the catalog (offline, or a hand-typed name).
  const boundColumn = "column" in s ? s.column.column : undefined;
  const srcCol = boundColumn ? columnsFor(table).find((c) => c.name === boundColumn) : undefined;
  const srcNullable = srcCol?.nullable;

  const helpKind = fieldHelpKind(s);
  return (
    <ValueTargetContext.Provider value={target}>
      <div className="inspector">
        <SectionTitle className="mt-0 truncate">
          {t("inspector.field")} · {field.field}
        </SectionTitle>
        {KIND_HELP[helpKind] && <p className="kind-help">{t(KIND_HELP[helpKind])}</p>}
        {"column" in s && typeof s.column.ty === "string" && (
          <ScalarBody
            field={field}
            column={s.column}
            srcNullable={srcNullable}
            suggested={srcCol?.suggested_type}
            sqlType={srcCol?.sql_type}
            set={set}
          />
        )}
        {"column" in s && typeof s.column.ty !== "string" && "map" in s.column.ty && (
          <MapBody field={field} column={s.column} columns={colShapes} srcNullable={srcNullable} set={set} />
        )}
        {"column" in s && typeof s.column.ty !== "string" && "custom" in s.column.ty && (
          <CustomBody field={field} column={s.column} columns={colShapes} srcNullable={srcNullable} set={set} />
        )}
        {"geo" in s && <GeoBody field={field} set={set} columns={colShapes} />}
        {"constant" in s && <ConstantBody field={field} set={set} value={s.constant} />}
        {"script" in s && (
          <ScriptBody field={field} script={s.script} errorPath={scriptPath(schema, path, index)} set={set} />
        )}
        {"relation" in s && "aggregate" in s.relation && (
          <AggregateBody
            field={field}
            agg={s.relation.aggregate}
            parentTable={table}
            tables={tables}
            junctions={junctions}
            set={set}
          />
        )}

        <EmitToggle field={field} set={set} />
        <OptionsEditor field={field} set={set} />
      </div>
    </ValueTargetContext.Provider>
  );
}

/// The input-only switch every field has: off, the field is fetched so scripts
/// can read it, then stripped from the document and the mapping.
function EmitToggle({ field, set }: { field: Field; set: (f: Field) => void }) {
  const { t } = useT();
  return (
    <OptOut
      value={field.emit ?? true}
      label={t("inspector.emit")}
      on={t("inspector.emitOn")}
      off={t("inspector.emitOff")}
      onChange={(on) => set({ ...field, emit: on ? undefined : false })}
    />
  );
}

/// A script field: what it returns, and the Rhai source that computes it from
/// the built document. Compile errors from the live preview are listed under
/// the editor and underlined in it.
function ScriptBody({
  field,
  script,
  errorPath,
  set,
}: {
  field: Field;
  script: Script;
  errorPath: string;
  set: (f: Field) => void;
}) {
  const { t } = useT();
  const preview = useDesignStore((s) => s.preview);
  const errors = errorsFor(preview?.script_errors, errorPath);
  const setScript = (next: Script) => set({ ...field, source: { script: next } });
  const options = scalarTypeOptions(t).filter((o) => SCRIPT_TYPES.includes(o.value as FlussoType));
  return (
    <Block variant="doc" title={t("inspector.inDoc")}>
      <NameField field={field} set={set} />
      <Row label={t("inspector.type")}>
        <Select
          value={script.ty as string}
          options={options}
          onChange={(ty) => setScript(retypeScript(script, ty as FlussoType))}
          className={`font-mono ${typeClass(script.ty as string)}`}
        />
      </Row>
      <div className="check-row my-1.5 flex flex-wrap gap-4">
        <Check
          value={!script.nullable}
          label={t("inspector.required")}
          onChange={(req) => setScript({ ...script, nullable: !req })}
        />
        <Check
          value={script.array ?? false}
          label={t("inspector.scriptArray")}
          onChange={(on) => setScript({ ...script, array: on ? true : undefined })}
        />
      </div>
      {script.ty === "enum" && (
        <VariantsEditor
          variants={script.enum_order ?? []}
          onChange={(enum_order) => setScript({ ...script, enum_order })}
        />
      )}
      {edit.SUBFIELD_TYPES.includes(script.ty) && (
        <OptOut
          value={script.subfields ?? true}
          label={t("inspector.subfields")}
          on={t("inspector.subfieldsOn")}
          off={t("inspector.subfieldsOff")}
          onChange={(on) => setScript({ ...script, subfields: on ? undefined : false })}
        />
      )}
      <Row label={t("inspector.script")}>
        <p className="-mt-0.5 mb-1 text-2xs leading-snug text-muted-foreground">{t("inspector.scriptHint")}</p>
        <Suspense fallback={<div className="min-h-24 rounded-md border border-border" />}>
          <ScriptEditor
            value={script.source}
            errors={errors}
            label={t("inspector.script")}
            onChange={(source) => setScript({ ...script, source })}
          />
        </Suspense>
      </Row>
      {!script.source.trim() && (
        <p className="error-hint mt-0.5 mb-1.5 text-xs text-destructive">{t("inspector.scriptEmpty")}</p>
      )}
      {errors.map((e, i) => (
        <p key={i} className="error-hint mt-0.5 mb-1.5 font-mono text-xs text-destructive">
          {e.line ? `${e.line}:${e.column ?? 1} ` : ""}
          {e.message}
        </p>
      ))}
    </Block>
  );
}

// --- leaf bodies ---

/// The document-field name plus one-click rename chips derived from the source
/// (see [`nameSuggestions`]). Goes first in every Document block. Like an
/// index or sink name box, the typed name is applied, trimmed as flusso reads a
/// field name, once the box is left (or on Enter), so a rename settles once. A
/// name another field at this level already reads as, or one flusso refuses,
/// is marked with the reason and never applied: leaving the box keeps the old
/// name, and Save is refused while it shows. A field that already shares its
/// name (a file written by hand) is marked too.
function NameField({ field }: { field: Field; set: (f: Field) => void }) {
  const { t } = useT();
  const { schema, indexName } = useDesign();
  const refusal = useFieldNameRefusal();
  const problemText = useRenameProblemText("field");
  const siblings = siblingNames(schema, field.uid);
  const rename = (text: string) =>
    field.uid ? problemText(useDesignStore.getState().renameField(indexName, field.uid, text), text) : null;
  const draft = useNameDraft({
    kind: "field",
    row: field.field,
    refusal: (text) => refusal(text, siblings),
    apply: rename,
  });
  const reason = draft.refused ?? refusal(field.field, siblings);
  const chips = renameChips(nameSuggestions(field), field.field, (n) => !!fieldNameProblem(n, siblings));
  const offered = chips.some((chip) => !chip.current);
  // The reason floats over the label above the box and lets the pointer
  // through, the chips' row has one height, and `renameChips` keeps each chip
  // in its place: applying or refusing a name moves no control, and a press
  // that leaves the box reaches what it was aimed at.
  return (
    <div className="field mb-2 flex flex-col gap-1">
      <span className={cn("field-label", LABEL)}>{t("inspector.fieldName")}</span>
      <div className="relative">
        <Text
          value={draft.text ?? field.field}
          invalid={reason !== null}
          onChange={draft.change}
          onKeyDown={draft.keyDown}
          onBlur={draft.blur}
        />
        {reason && (
          <p className="error-hint pointer-events-none absolute right-0 bottom-full left-0 z-20 mb-0.5 rounded border border-danger-border bg-background px-1.5 py-0.5 text-xs text-destructive shadow">
            {reason}
          </p>
        )}
      </div>
      <div className="rename-chips mt-1.5 flex h-5 flex-nowrap items-center gap-1.5 overflow-hidden">
        {chips.length > 0 && (
          <span
            className={cn("shrink-0 text-3xs uppercase tracking-caps text-muted-foreground", !offered && "invisible")}
          >
            {t("inspector.renameTo")}
          </span>
        )}
        {chips.map(({ name: n, current }) => (
          <button
            type="button"
            key={n}
            className={cn(
              "rchip shrink-0 cursor-pointer rounded-full border border-accent-border bg-accent-surface px-2 py-px font-mono text-2xs text-primary hover:bg-accent-surface-strong hover:text-accent-on-surface",
              current && "invisible",
            )}
            aria-hidden={current ? true : undefined}
            tabIndex={current ? -1 : undefined}
            onClick={() => {
              // The chip is what was pressed: it wins over the typed name.
              draft.drop();
              rename(n);
            }}
          >
            {n}
          </button>
        ))}
      </div>
    </div>
  );
}

/// The source-imposed nullability rule, as a [`Bridge`] — nothing when the
/// column's nullability is unknown (offline / hand-typed).
function NullBridge({ srcNullable }: { srcNullable?: boolean }) {
  const { t } = useT();
  if (srcNullable === false) return <Bridge>{t("inspector.bridgeNotNull")}</Bridge>;
  if (srcNullable === true) return <Bridge>{t("inspector.bridgeNullable")}</Bridge>;
  return null;
}

// The column is fixed by the catalog checkbox on the node; the Document block
// edits only what's *about* the field — its type, transforms, required/default.
function ScalarBody({
  field,
  column,
  srcNullable,
  suggested,
  sqlType,
  set,
}: {
  field: Field;
  column: Column;
  srcNullable?: boolean;
  suggested?: FlussoType;
  sqlType?: string;
  set: (f: Field) => void;
}) {
  const { t } = useT();
  const setCol = (c: Column) => set({ ...field, source: { column: c } });
  const has = (tr: "lowercase" | "trim") => (column.transforms ?? []).includes(tr);
  const toggle = (tr: "lowercase" | "trim", on: boolean) => {
    const next = new Set(column.transforms ?? []);
    if (on) next.add(tr);
    else next.delete(tr);
    setCol({ ...column, transforms: next.size ? [...next] : undefined });
  };
  // A soft nudge, not a rule: the SQL type only *suggests* a flusso type
  // (keyword vs text is a legitimate authoring choice), so this surfaces the
  // suggestion only when the current pick diverges from it.
  const showSuggestion = typeof suggested === "string" && suggested !== column.ty;
  return (
    <>
      <Block variant="src" title={t("inspector.fromDb")}>
        <SourceColumn name={column.column} sqlType={sqlType} suggested={suggested} srcNullable={srcNullable} />
      </Block>
      <NullBridge srcNullable={srcNullable} />
      <Block variant="doc" title={t("inspector.inDoc")}>
        <NameField field={field} set={set} />
        <Row label={t("inspector.type")}>
          <Select
            value={column.ty as string}
            options={scalarTypeOptions(t)}
            onChange={(ty) => set(edit.retypeField(field, column, ty as FlussoType))}
            className={`font-mono ${typeClass(column.ty as string)}`}
          />
        </Row>
        {showSuggestion && (
          <p className="nudge mt-1.5 text-2xs text-muted-foreground">
            <span className={`font-mono ${typeClass(suggested)}`}>{suggested}</span> {t("inspector.suggested")} ·{" "}
            <button
              type="button"
              className="cursor-pointer text-primary hover:underline"
              onClick={() => set(edit.retypeField(field, column, suggested))}
            >
              {t("inspector.use")}
            </button>
          </p>
        )}
        {typeof suggested === "string" && drasticTypeChange(suggested, column.ty as string) && (
          <p className="mt-1.5 flex items-start gap-1 text-2xs text-warn">
            <span aria-hidden>⚠</span>
            <span>{t("inspector.typeMismatch", { col: sqlType ?? suggested, ty: column.ty as string })}</span>
          </p>
        )}
        <ArrayToggle column={column} setCol={setCol} />
        {!(column.ty === "json" && column.array) && (
          <div className="check-row my-1.5 flex flex-wrap gap-4">
            <Check
              value={has("lowercase")}
              label={t("inspector.lowercase")}
              onChange={(on) => toggle("lowercase", on)}
            />
            <Check value={has("trim")} label={t("inspector.trim")} onChange={(on) => toggle("trim", on)} />
          </div>
        )}
        {column.ty === "enum" && (
          <VariantsEditor
            variants={column.enum_order ?? []}
            onChange={(enum_order) => setCol({ ...column, enum_order })}
          />
        )}
        {edit.SUBFIELD_TYPES.includes(column.ty) && (
          <OptOut
            value={column.subfields ?? true}
            label={t("inspector.subfields")}
            on={t("inspector.subfieldsOn")}
            off={t("inspector.subfieldsOff")}
            onChange={(on) => setCol({ ...column, subfields: on ? undefined : false })}
          />
        )}
        {column.ty === "json" && (
          <IndexedOptOut
            value={column.indexed ?? true}
            hasOptions={Object.keys(field.options ?? {}).length > 0}
            onChange={(on) => setCol({ ...column, indexed: on ? undefined : false })}
          />
        )}
        <RequiredDefault column={column} srcNullable={srcNullable} setCol={setCol} />
      </Block>
    </>
  );
}

/// The `array` switch of a column field: the column holds an array of the
/// field's type. Flipping it carries a `default` across when it can (a value
/// becomes a one-item list and back) and drops it otherwise, which the hint
/// says before the switch is turned off; turning it on for a `json` field drops
/// `transforms`, which a `json` array refuses.
function ArrayToggle({ column, setCol }: { column: Column; setCol: (c: Column) => void }) {
  const { t } = useT();
  const on = column.array ?? false;
  const dropsDefault =
    on &&
    column.default !== undefined &&
    column.default !== "Null" &&
    edit.defaultAcrossArray(column.default, false) === undefined;
  return (
    <>
      <Check
        value={on}
        label={t("inspector.columnArray")}
        onChange={(next) => {
          const changed: Column = { ...column, array: next ? true : undefined };
          const carried = edit.defaultAcrossArray(column.default, next);
          if (carried === undefined) delete changed.default;
          else changed.default = carried;
          if (next && column.ty === "json") delete changed.transforms;
          setCol(changed);
        }}
      />
      <p className="hint">{on ? t("inspector.columnArrayOn") : t("inspector.columnArrayOff")}</p>
      {dropsDefault && <p className="hint">{t("inspector.columnArrayDropsDefault")}</p>}
    </>
  );
}

/// A checkbox for an on-by-default flag, with a hint naming what each state means.
function OptOut({
  value,
  label,
  on,
  off,
  onChange,
}: {
  value: boolean;
  label: string;
  on: string;
  off: string;
  onChange: (on: boolean) => void;
}) {
  return (
    <>
      <Check value={value} label={label} onChange={onChange} />
      <p className="hint">{value ? on : off}</p>
    </>
  );
}

/// The `indexed` toggle shared by a `json` field and a join. A field that is not
/// indexed cannot take mapping `options`, so it says so when both are set.
function IndexedOptOut({
  value,
  hasOptions,
  onChange,
}: {
  value: boolean;
  hasOptions: boolean;
  onChange: (on: boolean) => void;
}) {
  const { t } = useT();
  return (
    <>
      <OptOut
        value={value}
        label={t("inspector.indexed")}
        on={t("inspector.indexedOn")}
        off={t("inspector.indexedOff")}
        onChange={onChange}
      />
      {!value && hasOptions && (
        <p className="error-hint mt-0.5 mb-1.5 text-xs text-destructive">{t("inspector.indexedOptions")}</p>
      )}
    </>
  );
}

/// The ordered variant list for an `enum` field. Order is rank: the field sorts
/// by this order instead of alphabetically. Empty (all removed) is a plain
/// keyword-like enum. Add, remove, reorder (↑/↓), and rename inline; a stored
/// value not in the list sorts after the declared ones.
function VariantsEditor({
  variants,
  onChange,
}: {
  variants: string[];
  onChange: (next: string[] | undefined) => void;
}) {
  const { t } = useT();
  const [draft, setDraft] = useState("");

  const commit = (next: string[]) => onChange(next.length ? next : undefined);
  const add = () => {
    const v = draft.trim();
    if (!v || variants.includes(v)) return;
    commit([...variants, v]);
    setDraft("");
  };
  const rename = (i: number, v: string) => commit(variants.map((x, j) => (j === i ? v : x)));
  const remove = (i: number) => commit(variants.filter((_, j) => j !== i));
  const move = (i: number, delta: number) => {
    const j = i + delta;
    if (j < 0 || j >= variants.length) return;
    const next = [...variants];
    [next[i], next[j]] = [next[j], next[i]];
    commit(next);
  };

  return (
    <Row label={t("inspector.variants")}>
      <p className="-mt-0.5 mb-1 text-2xs leading-snug text-muted-foreground">{t("inspector.variantsHint")}</p>
      {variants.length > 0 && (
        <ul className="mb-1 flex flex-col gap-1">
          {variants.map((v, i) => (
            <li key={i} className="flex items-center gap-1">
              <span className="w-4 shrink-0 text-right font-mono text-2xs text-muted-foreground">{i}</span>
              <Text value={v} onChange={(next) => rename(i, next)} className="font-mono" />
              <Button
                variant="ghost"
                size="icon-sm"
                className="shrink-0 text-muted-foreground"
                aria-label={t("inspector.variantUp")}
                disabled={i === 0}
                onClick={() => move(i, -1)}
              >
                <ChevronUp />
              </Button>
              <Button
                variant="ghost"
                size="icon-sm"
                className="shrink-0 text-muted-foreground"
                aria-label={t("inspector.variantDown")}
                disabled={i === variants.length - 1}
                onClick={() => move(i, 1)}
              >
                <ChevronDown />
              </Button>
              <RemoveButton label={t("inspector.variantRemove")} onClick={() => remove(i)} />
            </li>
          ))}
        </ul>
      )}
      <div className="flex items-center gap-1">
        <Text
          value={draft}
          onChange={setDraft}
          placeholder={t("inspector.variantsAdd")}
          className="font-mono"
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              add();
            }
          }}
        />
        <AddButton label={t("inspector.add")} disabled={!draft.trim()} onClick={add} />
      </div>
    </Row>
  );
}

/// A compact, read-only line of facts about the bound source column — its
/// name, SQL type, and nullability — so the panel actually says what the field
/// draws from. Omits what it doesn't know (offline / hand-typed name).
function SourceColumn({
  name,
  sqlType,
  suggested,
  srcNullable,
}: {
  name: string;
  sqlType?: string;
  suggested?: FlussoType;
  srcNullable?: boolean;
}) {
  const { t } = useT();
  const tag = "rounded border border-border bg-secondary px-1.5 text-2xs leading-[1.125rem]";
  // Colour the SQL-type chip by the family its column maps to (the suggested
  // flusso type), so it reads the same hue as the type everywhere else.
  const sqlFamily = typeClass((suggested ?? sqlType ?? "") as string);
  return (
    <div className="src-col mb-2 flex flex-wrap items-center gap-1.5">
      <span className="font-mono text-xs text-foreground">{name}</span>
      {sqlType && <span className={`${tag} ${sqlFamily}`}>{sqlType}</span>}
      {srcNullable === false && (
        <span className={`${tag} border-accent-border text-primary`}>{t("inspector.colNotNull")}</span>
      )}
      {srcNullable === true && <span className={`${tag} text-muted-foreground`}>{t("inspector.colNullable")}</span>}
    </div>
  );
}

/// The source-guided **required** + **default** pair. A column's nullability is
/// determined by the database, so this constrains the choice rather than leaving
/// it free:
/// - a **NOT NULL** source column is required by default; you may relax it to
///   optional, and need no default;
/// - a **nullable** source column is optional by default; you may mark it
///   required, but then a `default` is mandatory (else the document field could
///   be missing). The default input is flagged invalid until one is set.
///
/// When the column isn't in the catalog (offline, or a hand-typed name) the
/// source nullability is unknown and both stay freely editable.
function RequiredDefault({
  column,
  srcNullable,
  setCol,
}: {
  column: Column;
  srcNullable?: boolean;
  setCol: (c: Column) => void;
}) {
  const { t } = useT();
  const required = !column.nullable;
  const mustDefault = srcNullable === true && required;
  const defaultMissing = mustDefault && column.default === undefined;
  // A default only matters when it's mandatory (nullable column made required)
  // or one's already set — otherwise it's noise (NOT NULL always has a value;
  // an optional column just passes nulls through).
  const showDefault = mustDefault || column.default !== undefined;
  // Required is "from source" only when it matches a NOT NULL column's default.
  const fromSource = srcNullable === false && required;
  return (
    <>
      <div className="req-check my-2 flex items-center gap-2">
        <Check
          value={required}
          label={t("inspector.required")}
          onChange={(req) => setCol({ ...column, nullable: !req })}
        />
        {fromSource && <span className="text-2xs text-primary">🔒 {t("inspector.fromSource")}</span>}
      </div>
      {showDefault && (
        <>
          <Row label={mustDefault ? t("inspector.defaultRequired") : t("inspector.defaultOptional")}>
            <GenericInput
              slot={column.array ? (column.ty === "json" ? "json_array_default" : "array_default") : "default"}
              invalid={defaultMissing}
              value={column.default}
              onChange={(def) => setCol({ ...column, default: def === "Null" ? undefined : def })}
              placeholder={t("inspector.defaultPlaceholder")}
            />
          </Row>
          {mustDefault && (
            <p
              className={
                defaultMissing ? "error-hint mt-0.5 mb-1.5 text-xs text-destructive" : "text-2xs text-muted-foreground"
              }
            >
              {t("inspector.defaultError")}
            </p>
          )}
        </>
      )}
    </>
  );
}

/// Edit a field's arbitrary `options` (analyzer, boost, OpenSearch mapping
/// knobs…) as key → JSON-value rows.
function OptionsEditor({ field, set }: { field: Field; set: (f: Field) => void }) {
  const { t } = useT();
  const options = field.options ?? {};
  const entries = Object.entries(options);
  // Rows are keyed by a row id, not by their key: renaming a key keeps the row
  // (and the focus in its key box), and a value read after the rename still
  // lands under the key the row has by then.
  const [rows] = useState(() => new RowIds());
  rows.keep(entries.map(([k]) => k));
  const setOpt = (key: string, value: unknown) => set({ ...field, options: { ...options, [key]: value } });
  const setRow = (id: string, value: unknown) => {
    const key = rows.key(id);
    if (key !== undefined) setOpt(key, value);
  };
  const renameOpt = (oldKey: string, newKey: string) => {
    rows.rename(oldKey, newKey);
    const next: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(options)) next[k === oldKey ? newKey : k] = v;
    set({ ...field, options: next });
  };
  const removeOpt = (key: string) => {
    const next = { ...options };
    delete next[key];
    set({ ...field, options: Object.keys(next).length ? next : undefined });
  };
  // Quick-adds for the common OpenSearch mapping knobs; numeric ones seed a
  // number, the rest a string — both valid GenericValues, so adding never errors.
  const KNOBS: { key: string; seed: unknown }[] = [
    { key: "analyzer", seed: { String: "" } },
    { key: "search_analyzer", seed: { String: "" } },
    { key: "boost", seed: { BigInt: 1 } },
    { key: "null_value", seed: { String: "" } },
    { key: "copy_to", seed: { String: "" } },
    { key: "scaling_factor", seed: { BigInt: 100 } },
  ];
  const available = KNOBS.filter((k) => !(k.key in options));
  let fresh = entries.length + 1;
  while (`option${fresh}` in options) fresh += 1;
  return (
    <Drawer title={t("inspector.advanced")} count={entries.length}>
      <p className="mb-2.5 text-2xs leading-relaxed text-muted-foreground">{t("inspector.optionsHelp")}</p>
      {available.length > 0 && (
        <div className="knobs mb-2.5 flex flex-wrap gap-1.5">
          {available.map((k) => (
            <button
              type="button"
              key={k.key}
              className="knob cursor-pointer rounded-full border border-border bg-secondary px-2 py-0.5 font-mono text-2xs text-slate before:text-muted-foreground before:content-['+_'] hover:border-slate hover:text-foreground"
              onClick={() => setOpt(k.key, k.seed)}
            >
              {k.key}
            </button>
          ))}
        </div>
      )}
      {entries.map(([k, v]) => {
        const id = rows.id(k);
        return (
          <OptionRow
            key={id}
            rowId={id}
            optionKey={k}
            value={v}
            taken={(nk) => nk !== k && nk in options}
            onRename={(nk) => renameOpt(k, nk)}
            onValue={(nv) => setRow(id, nv ?? { String: "" })}
            onRemove={() => removeOpt(k)}
          />
        );
      })}
      <AddButton label={t("inspector.option")} onClick={() => setOpt(`option${fresh}`, { String: "" })} />
    </Drawer>
  );
}

/// One option: its key and its value. A key that is empty or another option's
/// stays in the box, marked, and never reaches the model (it would merge two
/// options); leaving the box shows the option's key again.
function OptionRow({
  rowId,
  optionKey,
  value,
  taken,
  onRename,
  onValue,
  onRemove,
}: {
  rowId: string;
  optionKey: string;
  value: unknown;
  taken: (key: string) => boolean;
  onRename: (key: string) => void;
  onValue: (value: unknown) => void;
  onRemove: () => void;
}) {
  const { t } = useT();
  const [refused, setRefused] = useState<string | null>(null);
  const rename = (nk: string) => {
    if (nk === "" || taken(nk)) return setRefused(nk);
    setRefused(null);
    if (nk !== optionKey) onRename(nk);
  };
  return (
    <div className="opt-row mb-1.5">
      <div className="grid grid-cols-[1fr_1fr_auto] items-center gap-1.5">
        <Text
          value={refused ?? optionKey}
          invalid={refused !== null}
          onChange={rename}
          onBlur={() => setRefused(null)}
          placeholder={t("inspector.optKey")}
        />
        <GenericInput
          slot="option"
          optionKey={optionKey}
          row={rowId}
          value={value}
          emptyTo={{ String: "" }}
          onChange={onValue}
          placeholder={t("inspector.optValue")}
        />
        <RemoveButton label={t("common.remove")} onClick={onRemove} />
      </div>
      {refused !== null && (
        <p className="error-hint mt-0.5 text-xs text-destructive" role="alert">
          {refused === "" ? t("inspector.optKeyEmpty") : t("inspector.optKeyTaken", { key: refused })}
        </p>
      )}
    </div>
  );
}

function MapBody({
  field,
  column,
  columns,
  srcNullable,
  set,
}: {
  field: Field;
  column: Column;
  columns: ColumnShape[];
  srcNullable?: boolean;
  set: (f: Field) => void;
}) {
  const { t } = useT();
  const ty = column.ty as { map: { values: FlussoType } };
  const setCol = (c: Column) => set({ ...field, source: { column: c } });
  return (
    <>
      <Block variant="src" title={t("inspector.fromDb")}>
        <Row label={t("inspector.columnJson")}>
          <ColumnPicker value={column.column} columns={columns} onChange={(c) => setCol({ ...column, column: c })} />
        </Row>
      </Block>
      <NullBridge srcNullable={srcNullable} />
      <Block variant="doc" title={t("inspector.inDoc")}>
        <NameField field={field} set={set} />
        <Row label={t("inspector.values")}>
          <Select
            value={ty.map.values as string}
            options={LEAF_TYPES as string[]}
            onChange={(v) => setCol({ ...column, ty: { map: { values: v as FlussoType } } })}
          />
        </Row>
        <RequiredDefault column={column} srcNullable={srcNullable} setCol={setCol} />
      </Block>
    </>
  );
}

function CustomBody({
  field,
  column,
  columns,
  srcNullable,
  set,
}: {
  field: Field;
  column: Column;
  columns: ColumnShape[];
  srcNullable?: boolean;
  set: (f: Field) => void;
}) {
  const { t } = useT();
  const ty = column.ty as { custom: { postgres: string[]; opensearch: string } };
  const setCol = (c: Column) => set({ ...field, source: { column: c } });
  return (
    <>
      <Block variant="src" title={t("inspector.fromDb")}>
        <Row label={t("common.column")}>
          <ColumnPicker value={column.column} columns={columns} onChange={(c) => setCol({ ...column, column: c })} />
        </Row>
        <Row label={t("inspector.pgTypes")}>
          <Text
            value={ty.custom.postgres.join(", ")}
            onChange={(text) =>
              setCol({
                ...column,
                ty: {
                  custom: {
                    ...ty.custom,
                    postgres: text
                      .split(",")
                      .map((x) => x.trim())
                      .filter(Boolean),
                  },
                },
              })
            }
          />
        </Row>
      </Block>
      <NullBridge srcNullable={srcNullable} />
      <Block variant="doc" title={t("inspector.inDoc")}>
        <NameField field={field} set={set} />
        <Row label={t("inspector.osType")}>
          <Text
            value={ty.custom.opensearch}
            onChange={(o) => setCol({ ...column, ty: { custom: { ...ty.custom, opensearch: o } } })}
          />
        </Row>
        <ArrayToggle column={column} setCol={setCol} />
        <RequiredDefault column={column} srcNullable={srcNullable} setCol={setCol} />
      </Block>
    </>
  );
}

function ConstantBody({ field, value, set }: { field: Field; value: unknown; set: (f: Field) => void }) {
  const { t } = useT();
  return (
    <>
      <div className="no-source">⊘ {t("inspector.noSource")}</div>
      <Block variant="doc" title={t("inspector.inDoc")}>
        <NameField field={field} set={set} />
        <Row label={t("inspector.valueJson")}>
          <GenericInput
            slot="constant"
            value={value}
            emptyTo="Null"
            onChange={(constant) => set({ ...field, source: { constant: constant ?? "Null" } })}
          />
        </Row>
      </Block>
    </>
  );
}

function GeoBody({ field, set, columns }: { field: Field; set: (f: Field) => void; columns: ColumnShape[] }) {
  const { t } = useT();
  if (!("geo" in field.source)) return null;
  const geo = field.source.geo;
  return (
    <>
      <Block variant="src" title={t("inspector.fromDb")}>
        <Row label={t("inspector.latColumn")}>
          <ColumnPicker
            value={geo.lat}
            columns={columns}
            onChange={(lat) => set({ ...field, source: { geo: { ...geo, lat } } })}
          />
        </Row>
        <Row label={t("inspector.lonColumn")}>
          <ColumnPicker
            value={geo.lon}
            columns={columns}
            onChange={(lon) => set({ ...field, source: { geo: { ...geo, lon } } })}
          />
        </Row>
      </Block>
      <Bridge>{t("inspector.geoHint")}</Bridge>
      <Block variant="doc" title={t("inspector.inDoc")}>
        <NameField field={field} set={set} />
        <Check
          value={!geo.nullable}
          label={t("inspector.required")}
          onChange={(req) => set({ ...field, source: { geo: { ...geo, nullable: !req } } })}
        />
      </Block>
    </>
  );
}

function AggregateBody({
  field,
  agg,
  parentTable,
  tables,
  junctions,
  set,
}: {
  field: Field;
  agg: Aggregate;
  parentTable: string;
  tables: string[];
  junctions?: ReadonlySet<string>;
  set: (f: Field) => void;
}) {
  const { columnsFor } = useDesign();
  const { t } = useT();
  const setAgg = (a: Aggregate) => set({ ...field, source: { relation: { aggregate: a } } });
  const op = agg.op;
  const opCol = aggOpColumn(op);
  const kind = aggOpKind(op);
  const aggColShapes = columnsFor(agg.table);
  return (
    <>
      <Block variant="src" title={t("inspector.aggFrom")}>
        <Row label={t("inspector.aggOp")}>
          <Select value={kind} options={[...AGGREGATE_OPS]} onChange={(v) => setAgg(withAggregateOp(agg, v))} />
        </Row>
        <Row label={t("inspector.relatedTable")}>
          <TablePicker
            value={agg.table}
            tables={tables}
            junctions={junctions}
            onChange={(table) => setAgg({ ...agg, table })}
          />
        </Row>
        {opCol !== null && (
          <AggregateInput
            value={opCol}
            table={agg.table}
            columns={aggColShapes}
            onChange={(c) =>
              setAgg({ ...agg, op: withAggColumn(kind, c), value_type: inputValueType(c, agg.value_type) })
            }
          />
        )}
        <AggregateKeyEditor
          value={agg.key}
          tables={tables}
          junctions={junctions}
          columns={aggColShapes}
          onChange={(key) =>
            setAgg({
              ...agg,
              key,
              distinct: "through" in key ? agg.distinct : undefined,
              on: "through" in key ? undefined : agg.on,
            })
          }
        />
        {"through" in agg.key && (
          <>
            <Check
              value={agg.distinct ?? false}
              label={t("inspector.distinct")}
              onChange={(distinct) => setAgg({ ...agg, distinct: distinct || undefined })}
            />
            <p className="hint">{agg.distinct ? t("inspector.distinctOn") : t("inspector.distinctOff")}</p>
          </>
        )}
      </Block>
      <Block variant="doc" title={t("inspector.inDoc")}>
        <NameField field={field} set={set} />
        {(kind === "sum" || kind === "min" || kind === "max") && (
          <Row label="value_type">
            <Select
              value={(agg.value_type as string) ?? "integer"}
              options={(opCol !== null && !isPlainColumn(opCol) ? NUMERIC_TYPES : SCALAR_TYPES) as string[]}
              onChange={(v) => setAgg({ ...agg, value_type: v as FlussoType })}
            />
          </Row>
        )}
        {kind === "ids" && typeof op !== "string" && "ids" in op && (
          <Row label="element_type">
            <Select
              value={op.ids.element_type as string}
              options={SCALAR_TYPES as string[]}
              onChange={(v) => setAgg({ ...agg, op: { ids: { element_type: v as FlussoType } } })}
            />
          </Row>
        )}
        {kind === "count" && <p className="hint">{t("inspector.countResult")}</p>}
        {kind === "exists" && <p className="hint">{t("inspector.existsResult")}</p>}
        {kind === "avg" && <p className="hint">{t("inspector.avgResult")}</p>}
      </Block>
      <ViaEditor
        value={agg.via ?? []}
        parentTable={parentTable}
        tables={tables}
        junctions={junctions}
        onChange={(via) => {
          // The aggregate's own `on` pairs take `local` from the last hop (or the
          // parent): when that table changes, their `local` columns name another table.
          const before = agg.via?.[agg.via.length - 1]?.table ?? parentTable;
          const after = via[via.length - 1]?.table ?? parentTable;
          setAgg({ ...agg, via: via.length ? via : undefined, on: before === after ? agg.on : undefined });
        }}
      />
      {"direct" in agg.key && (
        <OnEditor
          value={agg.on ?? []}
          localColumns={columnsFor(agg.via?.[agg.via.length - 1]?.table ?? parentTable)}
          relatedColumns={aggColShapes}
          onChange={(on) => setAgg({ ...agg, on })}
        />
      )}
      <Drawer title={t("inspector.filters")} count={(agg.filters ?? []).length}>
        <Filters
          value={agg.filters ?? []}
          columns={columnsFor(agg.table)}
          onChange={(filters) => setAgg({ ...agg, filters })}
        />
      </Drawer>
      {"through" in agg.key && (
        <JunctionFilters through={agg.key.through} onChange={(through) => setAgg({ ...agg, key: { through } })} />
      )}
    </>
  );
}

/// What a `sum`/`avg`/`min`/`max` folds: a column picked from the aggregated
/// table, or arithmetic over its columns. An expression is checked by the
/// loader's own parser (`/api/expression`) and reaches the model only once it
/// parses, so the preview never sees a half-typed one.
function AggregateInput({
  value,
  table,
  columns,
  onChange,
}: {
  value: string;
  table: string;
  columns: ColumnShape[];
  onChange: (input: string) => void;
}) {
  const { t } = useT();
  const [mode, setMode] = useState<"column" | "expression">(isColumnName(value) ? "column" : "expression");
  const [draft, setDraft] = useState(value);
  const [seen, setSeen] = useState(value);
  const [check, setCheck] = useState<ExpressionCheck | null>(null);
  const pending = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const ticket = useRef(0);
  const committed = useRef(value);
  // A check still in flight belongs to the aggregate as it was typed against: an
  // outside change or unmount voids it, or its `onChange` would write that old
  // aggregate back.
  const cancel = () => {
    clearTimeout(pending.current);
    ticket.current += 1;
  };
  useEffect(() => {
    if (value !== committed.current) {
      committed.current = value;
      cancel();
    }
  }, [value]);
  useEffect(() => cancel, []);
  if (value !== seen) {
    setSeen(value);
    setDraft(value);
    setCheck(null);
  }
  const type = (input: string) => {
    setDraft(input);
    cancel();
    const mine = ticket.current;
    pending.current = setTimeout(() => {
      void api
        .expression(input)
        .then((result) => {
          if (mine !== ticket.current) return;
          setCheck(result);
          if (!result.error) {
            committed.current = input;
            setSeen(input);
            onChange(input);
          }
        })
        .catch(() => undefined);
    }, CHECK_DELAY_MS);
  };
  const known = new Set(columns.map((c) => c.name));
  const unknown = columns.length ? (check?.columns ?? []).filter((c) => !known.has(c)) : [];
  return (
    <>
      <Row label={t("inspector.aggInput")}>
        <Select
          value={mode}
          options={[
            { value: "column", label: t("inspector.aggInputColumn") },
            { value: "expression", label: t("inspector.aggInputExpression") },
          ]}
          onChange={setMode}
        />
      </Row>
      {mode === "column" ? (
        <Row label={t("inspector.aggColumn")}>
          <ColumnPicker value={value} columns={columns} onChange={onChange} />
        </Row>
      ) : (
        <Row label={t("inspector.aggExpression")}>
          <Text
            value={draft}
            onChange={type}
            placeholder={t("inspector.aggExpressionPlaceholder")}
            invalid={Boolean(check?.error)}
            className="font-mono"
          />
        </Row>
      )}
      {mode === "expression" && check?.error && (
        <p className="mt-1.5 flex items-start gap-1 text-2xs text-warn" role="alert">
          <span aria-hidden>⚠</span>
          <span>{expressionError(t, check.error)}</span>
        </p>
      )}
      {mode === "expression" && unknown.length > 0 && (
        <p className="mt-1.5 flex items-start gap-1 text-2xs text-warn">
          <span aria-hidden>⚠</span>
          <span>{t("inspector.aggExpressionUnknown", { table, columns: unknown.join(", ") })}</span>
        </p>
      )}
      {mode === "expression" && <p className="hint">{t("inspector.aggExpressionHint")}</p>}
    </>
  );
}

/// How long typing pauses before an expression is checked.
const CHECK_DELAY_MS = 250;

/// A plain column, not an expression: the loader takes any scalar `value_type`
/// for one, but only a numeric one over arithmetic.
function isPlainColumn(input: string): boolean {
  const name = input.trim();
  return name !== "" && !(name.charAt(0) >= "0" && name.charAt(0) <= "9") && isColumnName(name);
}

/// The `value_type` to keep once the input changes: an expression snaps a
/// non-numeric one to `double`.
function inputValueType(input: string, current: FlussoType | undefined): FlussoType | undefined {
  if (current === undefined || isPlainColumn(input) || NUMERIC_TYPES.includes(current)) return current;
  return "double";
}

/// Whether `input` is a lone name (letters, digits, `_`): the column view shows
/// it, anything else opens in the expression view. Only picks the initial
/// view; the server's parser decides what is valid.
function isColumnName(input: string): boolean {
  return [...input.trim()].every(
    (c) => c === "_" || (c >= "0" && c <= "9") || (c.toLowerCase() >= "a" && c.toLowerCase() <= "z"),
  );
}

/// A parse error in the user's language: literal keys, so the i18n check sees
/// every one.
function expressionError(t: Translate, error: NonNullable<ExpressionCheck["error"]>): string {
  const at = { position: error.position, detail: error.detail ?? "" };
  switch (error.code) {
    case "empty":
      return t("inspector.exprEmpty", at);
    case "unexpected_character":
      return t("inspector.exprUnexpectedCharacter", at);
    case "incomplete_number":
      return t("inspector.exprIncompleteNumber", at);
    case "invalid_column":
      return t("inspector.exprInvalidColumn", at);
    case "expected_operand":
      return t("inspector.exprExpectedOperand", at);
    case "expected_operator":
      return t("inspector.exprExpectedOperator", at);
    case "unclosed_parenthesis":
      return t("inspector.exprUnclosedParenthesis", at);
    case "unmatched_parenthesis":
      return t("inspector.exprUnmatchedParenthesis", at);
    case "too_deep":
      return t("inspector.exprTooDeep", at);
  }
}

/// The tables an aggregate passes through between its parent and its table,
/// in order from the parent. Each hop names its table and the foreign key on it
/// that points at the table before; the aggregate's own key then points at the
/// last hop.
function ViaEditor({
  value,
  parentTable,
  tables,
  junctions,
  onChange,
}: {
  value: ViaHop[];
  parentTable: string;
  tables: string[];
  junctions?: ReadonlySet<string>;
  onChange: (via: ViaHop[]) => void;
}) {
  const { t } = useT();
  const { columnsFor } = useDesign();
  const set = (i: number, hop: ViaHop) => onChange(value.map((h, j) => (j === i ? hop : h)));
  return (
    <Drawer title={t("inspector.via")} count={value.length} defaultOpen={value.length > 0}>
      <p className="hint">{t("inspector.viaHint")}</p>
      {value.map((hop, i) => (
        <div className="my-2 rounded-md border border-border p-2" key={i}>
          <div className="flex flex-wrap items-end gap-2">
            <Row label={t("inspector.viaHop", { n: i + 1 })}>
              <TablePicker
                value={hop.table}
                tables={tables}
                junctions={junctions}
                onChange={(table) =>
                  set(i, table === hop.table ? hop : { ...hop, table, filters: undefined, on: undefined })
                }
              />
            </Row>
            <Row label="foreign_key">
              <ColumnPicker
                value={hop.foreign_key}
                columns={columnsFor(hop.table)}
                onChange={(foreign_key) => set(i, { ...hop, foreign_key })}
              />
            </Row>
            <RemoveButton label={t("common.remove")} onClick={() => onChange(value.filter((_, j) => j !== i))} />
          </div>
          <Filters
            value={hop.filters ?? []}
            columns={columnsFor(hop.table)}
            onChange={(filters) => set(i, { ...hop, filters: filters?.length ? filters : undefined })}
          />
          <OnPairs
            value={hop.on ?? []}
            localColumns={columnsFor(value[i - 1]?.table ?? parentTable)}
            relatedColumns={columnsFor(hop.table)}
            onChange={(on) => set(i, { ...hop, on })}
          />
        </div>
      ))}
      <AddButton label={t("inspector.viaAdd")} onClick={() => onChange([...value, { table: "", foreign_key: "" }])} />
    </Drawer>
  );
}

/// Extra column equalities on a hop, in their own drawer: each pair matches a
/// column of the table before the hop (`local`) to one of the hop's table
/// (`related`), on top of the key.
function OnEditor(props: {
  value: ColumnPair[];
  localColumns: ColumnShape[];
  relatedColumns: ColumnShape[];
  onChange: (on: ColumnPair[] | undefined) => void;
}) {
  const { t } = useT();
  return (
    <Drawer title={t("inspector.on")} count={props.value.length} defaultOpen={props.value.length > 0}>
      <p className="hint">{t("inspector.onHint")}</p>
      <OnPairs {...props} />
    </Drawer>
  );
}

/// The `on` pair rows and their add button, shared by a relation's drawer and
/// each `via` hop.
function OnPairs({
  value,
  localColumns,
  relatedColumns,
  onChange,
}: {
  value: ColumnPair[];
  localColumns: ColumnShape[];
  relatedColumns: ColumnShape[];
  onChange: (on: ColumnPair[] | undefined) => void;
}) {
  const { t } = useT();
  const set = (i: number, pair: ColumnPair) => onChange(value.map((p, j) => (j === i ? pair : p)));
  return (
    <div className="my-1.5">
      <div className={cn("mb-1", LABEL)}>on</div>
      {value.map((pair, i) => (
        <div className="my-1 flex items-center gap-1.5" key={i}>
          <ColumnPicker
            value={pair.local}
            columns={localColumns}
            onChange={(local) => set(i, { ...pair, local })}
            placeholder={t("inspector.onLocal")}
            className="min-w-0 flex-1"
          />
          <span aria-hidden="true">=</span>
          <ColumnPicker
            value={pair.related}
            columns={relatedColumns}
            onChange={(related) => set(i, { ...pair, related })}
            placeholder={t("inspector.onRelated")}
            className="min-w-0 flex-1"
          />
          <RemoveButton
            label={t("common.remove")}
            onClick={() => {
              const next = value.filter((_, j) => j !== i);
              onChange(next.length ? next : undefined);
            }}
          />
        </div>
      ))}
      <AddButton label={t("inspector.onAdd")} onClick={() => onChange([...value, { local: "", related: "" }])} />
    </div>
  );
}

function withAggColumn(kind: string, col: string): Aggregate["op"] {
  switch (kind) {
    case "sum":
      return { sum: col };
    case "avg":
      return { avg: col };
    case "min":
      return { min: col };
    default:
      return { max: col };
  }
}

// --- shared sub-editors ---

function AggregateKeyEditor({
  value,
  tables,
  junctions,
  columns,
  onChange,
}: {
  value: AggregateKey;
  tables: string[];
  junctions?: ReadonlySet<string>;
  columns: ColumnShape[];
  onChange: (k: AggregateKey) => void;
}) {
  const { t } = useT();
  const direct = "direct" in value;
  return (
    <div className="my-1.5 flex flex-wrap items-end gap-2">
      <Row label={t("inspector.optKey")}>
        <Select
          value={direct ? "direct" : "through"}
          options={["direct", "through"]}
          onChange={(k) =>
            onChange(k === "direct" ? { direct: "" } : { through: { table: "", left_key: "", right_key: "" } })
          }
        />
      </Row>
      {"direct" in value ? (
        <Row label="foreign_key">
          <ColumnPicker value={value.direct} columns={columns} onChange={(c) => onChange({ direct: c })} />
        </Row>
      ) : (
        <ThroughEditor
          through={value.through}
          tables={tables}
          junctions={junctions}
          onChange={(through) => onChange({ through })}
        />
      )}
    </div>
  );
}

function JunctionFilters({ through, onChange }: { through: Through; onChange: (t: Through) => void }) {
  const { t } = useT();
  const { columnsFor } = useDesign();
  return (
    <Drawer title={t("inspector.junctionFilters")} count={(through.filters ?? []).length}>
      <p className="hint">{t("inspector.junctionFiltersHint")}</p>
      <Filters
        value={through.filters ?? []}
        columns={columnsFor(through.table)}
        onChange={(filters) => onChange({ ...through, filters })}
      />
    </Drawer>
  );
}

function ThroughEditor({
  through,
  tables,
  junctions,
  onChange,
}: {
  through: Through;
  tables: string[];
  junctions?: ReadonlySet<string>;
  onChange: (t: Through) => void;
}) {
  const { t } = useT();
  const { columnsFor } = useDesign();
  const junctionCols = columnsFor(through.table);
  return (
    <div className="my-1.5 flex flex-wrap items-end gap-2">
      <Row label={t("inspector.junctionTable")}>
        <TablePicker
          value={through.table}
          tables={tables}
          junctions={junctions}
          onChange={(table) =>
            onChange({ ...through, table, filters: table === through.table ? through.filters : undefined })
          }
        />
      </Row>
      <Row label="left_key">
        <ColumnPicker
          value={through.left_key}
          columns={junctionCols}
          onChange={(left_key) => onChange({ ...through, left_key })}
        />
      </Row>
      <Row label="right_key">
        <ColumnPicker
          value={through.right_key}
          columns={junctionCols}
          onChange={(right_key) => onChange({ ...through, right_key })}
        />
      </Row>
    </div>
  );
}

function OrderByEditor({
  value,
  columns,
  onChange,
}: {
  value: { column: string; direction?: "asc" | "desc" }[];
  columns: ColumnShape[];
  onChange: (v: { column: string; direction?: "asc" | "desc" }[] | undefined) => void;
}) {
  const { t } = useT();
  const set = (i: number, ob: { column: string; direction?: "asc" | "desc" }) => {
    const next = value.slice();
    next[i] = ob;
    onChange(next);
  };
  return (
    <div className="my-1.5">
      <div className={cn("mb-1", LABEL)}>order_by</div>
      {value.map((ob, i) => (
        <div className="my-1 flex items-center gap-1.5" key={i}>
          <ColumnPicker
            value={ob.column}
            columns={columns}
            onChange={(column) => set(i, { ...ob, column })}
            placeholder={t("common.column")}
            className="min-w-0 flex-1"
          />
          <Select
            value={ob.direction ?? "asc"}
            options={["asc", "desc"]}
            onChange={(direction) => set(i, { ...ob, direction })}
            className="w-24"
          />
          <RemoveButton
            label={t("common.remove")}
            onClick={() => {
              const next = value.filter((_, j) => j !== i);
              onChange(next.length ? next : undefined);
            }}
          />
        </div>
      ))}
      <AddButton
        label="order_by"
        disabled={!columns.length}
        onClick={() => onChange([...value, { column: columns[0]?.name ?? "", direction: "asc" }])}
      />
    </div>
  );
}

function SoftDeleteEditor({
  value,
  onChange,
  columns,
}: {
  value: SoftDelete | undefined;
  onChange: (v: SoftDelete | undefined) => void;
  columns: ColumnShape[];
}) {
  const { t } = useT();
  const kind = value === undefined ? "none" : "field" in value ? "field" : "column";
  return (
    <div className="my-1.5 flex flex-wrap items-end gap-2">
      <Row label={t("inspector.softDelete")}>
        <Select
          value={kind}
          options={["none", "field", "column"]}
          onChange={(k) =>
            onChange(k === "none" ? undefined : k === "field" ? { field: { field: "" } } : { column: { column: "" } })
          }
        />
      </Row>
      {value && "field" in value && (
        <Text
          value={value.field.field}
          onChange={(f) => onChange({ field: { ...value.field, field: f } })}
          placeholder={t("inspector.documentField")}
        />
      )}
      {value && "column" in value && (
        <ColumnPicker
          value={value.column.column}
          columns={columns}
          onChange={(c) => onChange({ column: { ...value.column, column: c } })}
          placeholder={t("common.column")}
        />
      )}
    </div>
  );
}

function joinVerb(kind: JoinKind): "belongs_to" | "has_one" | "has_many" | "many_to_many" {
  if ("belongs_to" in kind) return "belongs_to";
  if ("has_one" in kind) return "has_one";
  if ("has_many" in kind) return "has_many";
  return "many_to_many";
}

/// The KIND_HELP key for a leaf field's source (empty for plain scalars).
function fieldHelpKind(s: FieldSource): string {
  if ("geo" in s) return "geo";
  if ("constant" in s) return "constant";
  if ("script" in s) return "script";
  if ("column" in s && typeof s.column.ty !== "string") return "map" in s.column.ty ? "map" : "custom";
  if ("relation" in s && "aggregate" in s.relation) return aggOpKind(s.relation.aggregate.op);
  return "";
}

function blankKind(verb: string): JoinKind {
  switch (verb) {
    case "belongs_to":
      return { belongs_to: { column: "" } };
    case "has_one":
      return { has_one: { foreign_key: "" } };
    case "has_many":
      return { has_many: { foreign_key: "" } };
    default:
      return { many_to_many: { through: { table: "", left_key: "", right_key: "" } } };
  }
}
