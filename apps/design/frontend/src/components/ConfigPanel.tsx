import { Fragment, type ReactNode, useState } from "react";
import { Copy, Plug, Plus, Search, Terminal } from "lucide-react";
import type { AdapterDescription, ConfigToml, IndexEntry } from "../api";
import { useT } from "../i18n";
import { LABEL } from "../styles";
import { Button } from "@flusso/ui/components/button";
import { cn } from "@flusso/ui/cn";
import { randomId } from "@flusso/ui/id";
import { useAdapters } from "../model/adapters";
import { defaultSchemaPath, indexName } from "../model/indexRows";
import { identifierProblem } from "../model/names";
import { reKeyIndexSinks as reKeyIndexSinksIn } from "../model/renames";
import { useDesignStore } from "../store/design";
import { settleNameDraft, useNameDraft } from "./nameDraft";
import { type NameKind, useNameRefusal, useRenameProblemText } from "./nameRefusal";
import { AdapterForm, KindBadge, KindToggle } from "./AdapterForm";
import { Check, Drawer, Field, Num, PanelTitle, RemoveButton, Select, Text } from "./widgets";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@flusso/ui/components/dialog";

type Sink = Record<string, unknown>;

/// The icon for a sink kind; adapters the designer doesn't know get a plug.
function kindIcon(kind: string): ReactNode {
  if (kind === "opensearch") return <Search className="size-3.5" />;
  if (kind === "stdout") return <Terminal className="size-3.5" />;
  return <Plug className="size-3.5" />;
}

/// Split a port entry into its `type` and the adapter's options.
function splitEntry(entry: Record<string, unknown> | undefined): { kind: string; options: Record<string, unknown> } {
  const { type, ...options } = entry ?? {};
  return { kind: typeof type === "string" ? type : "", options };
}

// Shared column track for the index table header + rows: name · schema file ·
// on_error · state · duplicate · remove. Every non-flex column is a fixed width
// (no `auto`) so the leftover space — and thus the two `fr` columns — resolves
// identically in the header grid and each row grid, keeping the labels aligned.
const INDEX_COLS = "grid grid-cols-[minmax(6rem,1fr)_minmax(9rem,1.6fr)_8.5rem_6rem_2rem_2rem] items-center gap-x-2";

/// An index or sink name input that applies the name, as flusso reads it, once
/// the box is left (or on Enter), so a rename settles once. It renames the row
/// or sink by its id, as it and its siblings are at that moment. A name flusso
/// would refuse (another index or sink has it, compared as flusso reads names;
/// or it isn't a valid name) is marked with the reason and never applied:
/// leaving the box keeps the old name. Save is refused while it shows. The
/// reason floats under the box and lets the pointer through, so showing or
/// hiding it moves nothing and a press on what it covers lands.
function NameField({
  kind,
  id,
  value,
  taken,
  className,
}: {
  kind: NameKind;
  /// The index row's id, or the sink's.
  id: string;
  value: string;
  taken: string[];
  className?: string;
}) {
  const { t } = useT();
  const refusal = useNameRefusal(kind);
  const problemText = useRenameProblemText(kind);
  const draft = useNameDraft({
    kind,
    row: value,
    refusal: (text) => refusal(text, taken),
    apply: (text) => {
      const store = useDesignStore.getState();
      return problemText(kind === "index" ? store.renameIndex(id, text) : store.renameSink(id, text), text);
    },
  });
  const reason = draft.refused;
  return (
    <span className="relative flex flex-col" title={reason ?? undefined}>
      <Text
        value={draft.text ?? value}
        invalid={!!reason}
        className={className}
        onChange={draft.change}
        onKeyDown={draft.keyDown}
        onBlur={draft.blur}
        placeholder={t("config.name")}
      />
      {reason && (
        <span className="pointer-events-none absolute top-full left-0 z-20 mt-0.5 w-64 rounded border border-danger-border bg-background px-1.5 py-0.5 text-2xs text-destructive shadow">
          {reason}
        </span>
      )}
    </span>
  );
}

export function ConfigPanel({
  config,
  onChange,
  onDuplicate,
  onAddIndex,
}: {
  config: ConfigToml;
  onChange: (c: ConfigToml) => void;
  onDuplicate: (i: number) => void;
  /// Open the New index wizard: an index is added with its schema.
  onAddIndex: () => void;
}) {
  const { t } = useT();
  const adapters = useAdapters() ?? [];
  const index = config.index ?? [];
  const sinks = (config.sinks ?? {}) as Record<string, Sink>;
  const [pendingRemove, setPendingRemove] = useState<number | null>(null);
  const sourceAdapters = adapters.filter((a) => a.port === "source");
  const streamAdapters = adapters.filter((a) => a.port === "stream");
  const sinkAdapters = adapters.filter((a) => a.port === "sink");
  const source = splitEntry(config.source);
  const stream = splitEntry(config.stream);
  const sourceDescription = sourceAdapters.find((a) => a.kind === source.kind);
  const streamDescription = streamAdapters.find((a) => a.kind === (stream.kind || "channel"));

  const setEntry = (i: number, e: IndexEntry) => {
    const next = index.slice();
    next[i] = e;
    onChange({ ...config, index: next });
  };
  const reKeyIndexSinks = (from: string, to: string | undefined) => reKeyIndexSinksIn(config, from, to);
  // A sink switched to an adapter that takes no per-index options drops them
  // too: the drawer would no longer show them, and they would fail the build.
  const changeSink = (name: string, sink: Sink) => {
    const kind = splitEntry(sink).kind;
    const takesIndexOptions = sinkAdapters.find((a) => a.kind === kind)?.index_schema;
    const keep = kind === splitEntry(sinks[name]).kind || takesIndexOptions;
    onChange({ ...config, sinks: { ...sinks, [name]: sink }, index: keep ? index : reKeyIndexSinks(name, undefined) });
  };
  const removeSink = (name: string) => {
    const next = { ...sinks };
    delete next[name];
    const sinkIds = { ...config.sinkIds };
    delete sinkIds[name];
    onChange({ ...config, sinks: next, sinkIds, index: reKeyIndexSinks(name, undefined) });
  };
  const sinksWithIndexOptions = Object.entries(sinks).flatMap(([name, sink]) => {
    const description = sinkAdapters.find((a) => a.kind === splitEntry(sink).kind);
    return description?.index_schema
      ? [{ name, description: { ...description, schema: description.index_schema, secrets: [] } }]
      : [];
  });
  const setIndexSink = (i: number, e: IndexEntry, sink: string, options: Record<string, unknown>) => {
    const next = { ...e.sinks };
    if (Object.keys(options).length) next[sink] = options;
    else delete next[sink];
    setEntry(i, { ...e, sinks: Object.keys(next).length ? next : undefined });
  };
  return (
    <div className="config-panel max-w-3xl">
      <PanelTitle>{t("sidebar.deployment")}</PanelTitle>

      <div className="mb-5 flex flex-wrap items-end gap-x-4 gap-y-1 rounded-lg border border-border bg-secondary px-3 py-2">
        <div className="w-40">
          <Field label={t("config.indexPrefix")}>
            <Text
              value={config.prefix ?? ""}
              onChange={(prefix) => onChange({ ...config, prefix })}
              placeholder={t("config.none")}
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="on_error">
            <Select
              value={((config.on_error as string) ?? "stop") as "stop" | "skip"}
              options={["stop", "skip"]}
              onChange={(v) => onChange({ ...config, on_error: v })}
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="batch.max_changes">
            <Num
              value={config.batch?.max_changes}
              onChange={(v) => onChange({ ...config, batch: { ...config.batch, max_changes: v } })}
              placeholder="256"
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="batch.max_delay_ms">
            <Num
              value={config.batch?.max_delay_ms}
              onChange={(v) => onChange({ ...config, batch: { ...config.batch, max_delay_ms: v } })}
              placeholder="50"
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="concurrency.writes">
            <Num
              value={config.concurrency?.writes}
              onChange={(v) => onChange({ ...config, concurrency: { ...config.concurrency, writes: v } })}
              placeholder="4"
              min={1}
              max={64}
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="concurrency.backfill_writes">
            <Num
              value={config.concurrency?.backfill_writes}
              onChange={(v) => onChange({ ...config, concurrency: { ...config.concurrency, backfill_writes: v } })}
              placeholder={
                config.concurrency?.writes == null ? t("config.automatic") : String(config.concurrency.writes)
              }
              min={config.concurrency?.writes ?? 4}
              max={64}
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="concurrency.backfill_write_mib">
            <Num
              value={config.concurrency?.backfill_write_mib}
              onChange={(v) => onChange({ ...config, concurrency: { ...config.concurrency, backfill_write_mib: v } })}
              placeholder={t("config.automatic")}
              min={0}
              max={1024}
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="concurrency.builds">
            <Num
              value={config.concurrency?.builds}
              onChange={(v) => onChange({ ...config, concurrency: { ...config.concurrency, builds: v } })}
              placeholder="4"
              min={1}
              max={32}
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="concurrency.max_built_mib">
            <Num
              value={config.concurrency?.max_built_mib}
              onChange={(v) => onChange({ ...config, concurrency: { ...config.concurrency, max_built_mib: v } })}
              placeholder="512"
              min={16}
              max={1048576}
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="concurrency.index_budget_share">
            <Num
              value={config.concurrency?.index_budget_share}
              onChange={(v) => onChange({ ...config, concurrency: { ...config.concurrency, index_budget_share: v } })}
              placeholder="0.5"
              above={0}
              max={1}
              step="any"
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="concurrency.max_waiting_per_index">
            <Num
              value={config.concurrency?.max_waiting_per_index}
              onChange={(v) =>
                onChange({ ...config, concurrency: { ...config.concurrency, max_waiting_per_index: v } })
              }
              placeholder="512"
              min={1}
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="concurrency.max_waiting">
            <Num
              value={config.concurrency?.max_waiting}
              onChange={(v) => onChange({ ...config, concurrency: { ...config.concurrency, max_waiting: v } })}
              placeholder="2048"
              min={1}
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="concurrency.max_pending_documents">
            <Num
              value={config.concurrency?.max_pending_documents}
              onChange={(v) =>
                onChange({ ...config, concurrency: { ...config.concurrency, max_pending_documents: v } })
              }
              placeholder="1000000"
              min={1}
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="backoff.initial_ms">
            <Num
              value={config.backoff?.initial_ms}
              onChange={(v) => onChange({ ...config, backoff: { ...config.backoff, initial_ms: v } })}
              placeholder="1000"
              min={1}
            />
          </Field>
        </div>
        <div className="w-28">
          <Field label="backoff.max_ms">
            <Num
              value={config.backoff?.max_ms}
              onChange={(v) => onChange({ ...config, backoff: { ...config.backoff, max_ms: v } })}
              placeholder="60000"
              min={1}
            />
          </Field>
        </div>
        <div className="w-44">
          <Field label="public_address">
            <Text
              value={(config.server?.public_address as string) ?? ""}
              onChange={(v) => onChange({ ...config, server: { ...config.server, public_address: v || undefined } })}
              placeholder="127.0.0.1:9464"
            />
          </Field>
        </div>
        <div className="w-44">
          <Field label="private_address">
            <Text
              value={(config.server?.private_address as string) ?? ""}
              onChange={(v) => onChange({ ...config, server: { ...config.server, private_address: v || undefined } })}
              placeholder="127.0.0.1:9465"
            />
          </Field>
        </div>
      </div>

      <Stage
        step={1}
        tone="bg-kind-root"
        title={t("config.source")}
        hint={source.kind || t("config.loadingAdapters")}
        lead
      >
        <div className="rounded-lg border border-l-2 border-border border-l-kind-root bg-secondary p-3">
          <div className="mb-2 flex items-center gap-2">
            {sourceAdapters.length > 1 ? (
              <KindToggle
                kinds={sourceAdapters.map((a) => a.kind)}
                value={source.kind}
                onChange={(kind) => onChange({ ...config, source: { type: kind } })}
                icon={kindIcon}
              />
            ) : (
              <KindBadge kind={source.kind} />
            )}
          </div>
          {sourceDescription && (
            <AdapterForm
              description={sourceDescription}
              value={source.options}
              onChange={(options) => onChange({ ...config, source: { type: source.kind, ...options } })}
            />
          )}
        </div>
        <Drawer title={t("config.stream")} count={Object.keys(stream.options).length || undefined}>
          <div className="rounded-lg border border-border bg-secondary p-3">
            <div className="mb-2 flex items-center gap-2">
              {streamAdapters.length > 1 ? (
                <KindToggle
                  kinds={streamAdapters.map((a) => a.kind)}
                  value={stream.kind || "channel"}
                  onChange={(kind) => onChange({ ...config, stream: { type: kind } })}
                  icon={kindIcon}
                />
              ) : (
                <KindBadge kind={stream.kind || "channel"} />
              )}
              <span className="text-2xs text-muted-foreground">{t("config.streamHint")}</span>
            </div>
            {streamDescription && (
              <AdapterForm
                description={streamDescription}
                value={stream.options}
                onChange={(options) =>
                  onChange({
                    ...config,
                    stream: Object.keys(options).length ? { type: streamDescription.kind, ...options } : undefined,
                  })
                }
              />
            )}
          </div>
        </Drawer>
      </Stage>

      <Stage step={2} tone="bg-accent2" title={t("sidebar.indexes")} hint={t("config.stageIndexesHint")}>
        <div className="overflow-hidden rounded-lg border border-l-2 border-border border-l-accent2">
          <div className={cn(INDEX_COLS, "bg-secondary px-3 py-1.5")}>
            <span className={LABEL}>{t("config.name")}</span>
            <span className={LABEL}>{t("config.schemaFile")}</span>
            <span className={LABEL}>{t("config.onError")}</span>
            <span className={LABEL}>{t("config.state")}</span>
            <span />
            <span />
          </div>
          {index.map((e, i) => {
            const suggestion = e.name ? defaultSchemaPath(e.name) : "";
            // Existing files + the name-derived suggestion, offered as datalist
            // autocomplete on an editable path field (not a fixed picker).
            const schemaList = Array.from(new Set([suggestion, ...index.map((x) => x.schema)].filter(Boolean)));
            return (
              <Fragment key={e.id ?? i}>
                <div className={cn(INDEX_COLS, "px-3 py-1.5")}>
                  <NameField
                    kind="index"
                    id={e.id ?? ""}
                    value={e.name}
                    taken={index.filter((_, j) => j !== i).map((x) => indexName(x.name))}
                  />
                  <Text
                    value={e.schema}
                    onChange={(schema) => setEntry(i, { ...e, schema })}
                    list={schemaList}
                    placeholder={suggestion || "x.schema.yml"}
                  />
                  <Select
                    value={(e.on_error as string) ?? "default"}
                    options={[
                      // "default" = inherit the deployment-wide policy — say which
                      // one, so the row reads without cross-checking the runbar.
                      { value: "default", label: `default · ${(config.on_error as string) ?? "stop"}` },
                      { value: "stop", label: "stop" },
                      { value: "skip", label: "skip" },
                    ]}
                    onChange={(v) => setEntry(i, { ...e, on_error: v === "default" ? undefined : v })}
                  />
                  <button
                    type="button"
                    aria-pressed={e.enabled}
                    onClick={() => setEntry(i, { ...e, enabled: !e.enabled })}
                    className={cn(
                      "inline-flex cursor-pointer items-center gap-1.5 justify-self-start rounded-md border px-2 py-1 text-2xs font-medium transition-colors",
                      e.enabled
                        ? "border-accent-border bg-accent-surface text-primary hover:bg-accent-surface-strong hover:text-accent-on-surface"
                        : "border-border text-muted-foreground hover:text-foreground",
                    )}
                  >
                    <span className={cn("size-1.5 rounded-full", e.enabled ? "bg-primary" : "bg-muted-foreground")} />
                    {e.enabled ? t("config.enabled") : t("config.disabled")}
                  </button>
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    className="shrink-0 text-muted-foreground hover:text-foreground"
                    title={t("config.duplicate")}
                    aria-label={t("config.duplicate")}
                    onClick={() => {
                      settleNameDraft();
                      onDuplicate(i);
                    }}
                  >
                    <Copy />
                  </Button>
                  <RemoveButton
                    label={t("common.remove")}
                    onClick={() => {
                      settleNameDraft();
                      setPendingRemove(i);
                    }}
                  />
                </div>
                {sinksWithIndexOptions.length > 0 && (
                  <div className="px-3 pb-2">
                    <Drawer title={t("config.sinkOptions")} count={Object.keys(e.sinks ?? {}).length || undefined}>
                      <p className="mb-2 text-2xs text-muted-foreground">{t("config.sinkOptionsHint")}</p>
                      {sinksWithIndexOptions.map(({ name, description }) => (
                        <div key={config.sinkIds?.[name] ?? name} className="mb-2 last:mb-0">
                          <div className="mb-1 flex items-center gap-1.5 font-mono text-2xs text-foreground">
                            {kindIcon(description.kind)}
                            {name}
                          </div>
                          <AdapterForm
                            description={description}
                            value={e.sinks?.[name] ?? {}}
                            onChange={(options) => setIndexSink(i, e, name, options)}
                          />
                        </div>
                      ))}
                    </Drawer>
                  </div>
                )}
              </Fragment>
            );
          })}
        </div>
        <AddDashed label={t("config.index")} onClick={onAddIndex} />
      </Stage>

      <Stage step={3} tone="bg-primary" title={t("config.sinks")} hint={t("config.stageSinksHint")}>
        {Object.entries(sinks).map(([name, sink]) => (
          <SinkEditor
            key={config.sinkIds?.[name] ?? name}
            id={config.sinkIds?.[name] ?? name}
            name={name}
            sink={sink}
            adapters={sinkAdapters}
            taken={Object.keys(sinks).filter((n) => n !== name)}
            onChange={(s) => changeSink(name, s)}
            onRemove={() => {
              settleNameDraft();
              removeSink(name);
            }}
          />
        ))}
        <AddDashed
          label={t("config.sink")}
          onClick={() => {
            const first = sinkAdapters[0];
            const name = freeSinkName(Object.keys(sinks));
            onChange({
              ...config,
              sinks: { ...sinks, [name]: first ? { type: first.kind, ...first.example } : {} },
              sinkIds: { ...config.sinkIds, [name]: randomId() },
            });
          }}
        />
      </Stage>

      <Dialog open={pendingRemove !== null} onOpenChange={(o) => !o && setPendingRemove(null)}>
        <DialogContent showCloseButton={false} className="sm:max-w-md">
          <DialogHeader>
            <DialogTitle>{t("config.removeIndexTitle")}</DialogTitle>
            <DialogDescription>
              {pendingRemove !== null
                ? t("config.removeIndex", {
                    name: index[pendingRemove]?.name ?? "",
                    path: index[pendingRemove]?.schema ?? "",
                  })
                : ""}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" size="sm" onClick={() => setPendingRemove(null)}>
              {t("common.cancel")}
            </Button>
            <Button
              variant="destructive"
              size="sm"
              onClick={() => {
                onChange({ ...config, index: index.filter((_, j) => j !== pendingRemove) });
                setPendingRemove(null);
              }}
            >
              {t("common.remove")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

/// The first of `sink1`, `sink2`, … no sink has, as flusso reads names.
function freeSinkName(taken: string[]): string {
  for (let n = 1; ; n++) {
    const name = `sink${n}`;
    if (!identifierProblem(name, taken)) return name;
  }
}

/// The prominent full-width dashed "add a row" button under a stage's list.
function AddDashed({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="mt-1.5 flex w-full cursor-pointer items-center justify-center gap-1.5 rounded-lg border border-dashed border-border py-2 text-sm font-medium text-primary transition-colors hover:border-accent-border hover:bg-accent-surface"
    >
      <Plus className="size-4" />
      {label}
    </button>
  );
}

/// A numbered stage in the deployment pipeline (Source → Indexes → Sinks). The
/// `tone` is a background utility for the step badge (a node-kind hue), tying
/// the stage to the flow's colour language.
function Stage({
  step,
  tone,
  title,
  hint,
  lead,
  children,
}: {
  step: number;
  tone: string;
  title: string;
  hint: string;
  lead?: boolean;
  children: ReactNode;
}) {
  return (
    <section className={cn("flow-stage", !lead && "mt-6")}>
      <div className="mb-2 flex items-center gap-2">
        <span className={cn("grid size-5 place-items-center rounded-full text-2xs font-bold text-background", tone)}>
          {step}
        </span>
        <span className="text-2xs font-bold uppercase tracking-caps-wide text-slate">{title}</span>
        <span className="text-2xs text-muted-foreground">· {hint}</span>
      </div>
      {children}
    </section>
  );
}

/// Edits one sink: its name, its kind (one toggle per registered sink adapter),
/// and that adapter's options, rendered from the adapter's own declaration.
function SinkEditor({
  name,
  sink,
  adapters,
  id,
  taken,
  onChange,
  onRemove,
}: {
  /// The sink's id: what a rename addresses.
  id: string;
  name: string;
  sink: Sink;
  adapters: AdapterDescription[];
  taken: string[];
  onChange: (s: Sink) => void;
  onRemove: () => void;
}) {
  const { t } = useT();
  const { kind, options: entry } = splitEntry(sink);
  // `backfill` is the one universal sink key: it belongs to the sink engine, not
  // to the adapter, so it never reaches the adapter form.
  const { backfill: rawBackfill, ...options } = entry;
  const backfill = rawBackfill !== false;
  const withBackfill = (next: Record<string, unknown>, on: boolean) => (on ? next : { ...next, backfill: false });
  const description = adapters.find((a) => a.kind === kind);

  return (
    <div
      className={cn(
        "sink-editor my-1.5 rounded-lg border border-l-2 border-border bg-secondary p-2.5",
        description ? "border-l-primary" : "border-l-slate",
      )}
    >
      <div className="sink-head flex items-start gap-2.5">
        <NameField kind="sink" id={id} value={name} taken={taken} className="w-40 font-semibold" />
        <KindToggle
          kinds={adapters.map((a) => a.kind)}
          value={kind}
          onChange={(next) => {
            const target = adapters.find((a) => a.kind === next);
            onChange(withBackfill({ type: next, ...(target?.example ?? {}) }, backfill));
          }}
          icon={kindIcon}
        />
        <div className="flex-1" />
        <RemoveButton label={t("common.remove")} onClick={onRemove} />
      </div>
      <div className="mt-2">
        {description ? (
          <AdapterForm
            description={description}
            value={options}
            onChange={(next) => onChange(withBackfill({ type: kind, ...next }, backfill))}
          />
        ) : (
          <span className="text-2xs text-warn">{t("config.unknownAdapter", { kind })}</span>
        )}
      </div>
      <div className="mt-2 flex items-center gap-2">
        <Check
          value={backfill}
          onChange={(on) => onChange(withBackfill({ type: kind, ...options }, on))}
          label={t("config.backfill")}
        />
        <span className="text-2xs text-muted-foreground">{t("config.backfillHint")}</span>
      </div>
    </div>
  );
}
