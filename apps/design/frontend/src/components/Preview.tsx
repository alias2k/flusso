import { useState } from "react";
import { ChevronDown, Database, Play } from "lucide-react";
import type { DiagnosticDto, DocumentNode, PreviewResponse, SampleResponse, ScriptErrorDto } from "../api";
import { useT } from "../i18n";
import { diagnosticPath, stopNote } from "../model/issues";
import { typeClass } from "../theme";
import { Button } from "@flusso/ui/components/button";
import { cn } from "@flusso/ui/cn";
import { CodeBlock } from "./CodeBlock";
import { Text } from "./widgets";

type Tab = "document" | "yaml" | "mapping" | "sample";

/// Row grid for the document tree: the name column flexes to its content (11rem
/// floor), so the type sits in a shared column right after the longest name in
/// its group instead of being pushed to the drawer's far edge.
const ROW = "grid grid-cols-[minmax(11rem,max-content)_1fr] items-center gap-x-5 rounded-md px-2 py-1";

/// One document field: a leaf renders its name with an adjacent coloured type
/// chip; a container (object / nested) renders a card — header band + children
/// inside the body — with a kind-coloured stripe down its full height: has_many
/// teal for `nested`, object slate for `object`, the same hues as the canvas
/// edges. Containment, not indentation, is what shows the nesting.
function Node({ node }: { node: DocumentNode }) {
  const { t } = useT();
  const suffix = `${node.array ? "[]" : ""}${node.nullable ? "?" : ""}`;
  const stored = node.indexed === false && (
    <span className="ml-2 rounded border border-border px-1 font-sans text-3xs text-muted-foreground">
      {t("preview.notIndexed")}
    </span>
  );
  const [open, setOpen] = useState(true);
  if (node.children) {
    const nested = node.type.startsWith("nested");
    return (
      <div
        className={cn(
          "my-1.5 overflow-hidden rounded-md border border-border border-l-2 bg-panel-soft",
          nested ? "border-l-kind-has_many" : "border-l-kind-object",
        )}
      >
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
          className={cn(ROW, "w-full cursor-pointer rounded-none bg-secondary py-1.5 text-left hover:bg-accent")}
        >
          <span className="flex items-center gap-2 whitespace-nowrap">
            <ChevronDown
              className={cn("size-3 shrink-0 text-muted-foreground transition-transform", !open && "-rotate-90")}
            />
            <span className="font-semibold text-foreground">{node.name}</span>
          </span>
          <span className="justify-self-start font-mono text-2xs whitespace-nowrap text-muted-foreground">
            {node.type}
            {suffix} · {node.children.length}
            {stored}
          </span>
        </button>
        {/* height-to-auto animation: the grid row interpolates 0fr ⇄ 1fr; the
            min-h-0 child is what lets the track actually clamp the content.
            The header/body divider rides inside the clipped content (border-t
            on the padded div, not border-b on the button) so it slides away
            with the body instead of popping. */}
        <div
          className={cn(
            "grid transition-[grid-template-rows] duration-200 ease-out motion-reduce:transition-none",
            open ? "grid-rows-[1fr]" : "grid-rows-[0fr]",
          )}
        >
          <div className="min-h-0 overflow-hidden">
            <div className="border-t border-border p-1">
              {node.children.map((c, i) => (
                <Node key={i} node={c} />
              ))}
            </div>
          </div>
        </div>
      </div>
    );
  }
  return (
    <div className={cn(ROW, "hover:bg-accent")}>
      <span className="flex items-center gap-2 whitespace-nowrap">
        <span className="w-3 shrink-0" />
        <span className="text-foreground">{node.name}</span>
      </span>
      <span
        className={cn(
          "justify-self-start rounded border border-type-border px-1.5 py-0.5 font-mono text-2xs whitespace-nowrap",
          typeClass(node.type),
        )}
      >
        {node.type}
        {suffix && <span className="text-muted-foreground">{suffix}</span>}
      </span>
      {stored}
    </div>
  );
}

/// The schema preview: what the current index compiles to, split into tabs —
/// the shaped Document tree, the `*.schema.yml` output, the OpenSearch mapping,
/// and a Sample document built from a live row. Fills its container (the drawer).
export function Preview({
  index,
  preview,
  left,
  diagnostics,
  onSample,
}: {
  /// The active index's row id (its name when it has none) — keys the sample,
  /// so it resets when another index is opened but survives a rename.
  index: string;
  preview: PreviewResponse | null;
  /// Paths of the incomplete pieces the preview leaves out (see `pruneIncomplete`).
  left: string[];
  diagnostics: DiagnosticDto[] | null;
  onSample?: (id?: string) => Promise<SampleResponse>;
}) {
  const { t } = useT();
  const [tab, setTab] = useState<Tab>("document");
  if (!preview) return <div className="p-4 text-sm text-muted-foreground">{t("preview.empty")}</div>;

  const diagCount = diagnostics?.length ?? 0;
  const tabs: { id: Tab; label: string; badge?: number }[] = [
    { id: "document", label: t("preview.document"), badge: diagCount || undefined },
    { id: "yaml", label: t("preview.tabYaml") },
    { id: "mapping", label: t("preview.tabMapping") },
    ...(onSample ? [{ id: "sample" as Tab, label: t("preview.tabSample") }] : []),
  ];

  return (
    // `data-vaul-no-drag` + `select-text`: the preview is mostly text the user
    // wants to select, so opt the whole panel out of Vaul's pointer-drag (a
    // right-drawer drag is horizontal — indistinguishable from a text
    // selection, so it was dismissing the drawer) and re-enable selection,
    // which Vaul otherwise suppresses with `user-select: none`.
    <div className="flex min-h-0 flex-1 flex-col select-text" data-vaul-no-drag>
      {!preview.parse_ok && (
        <div className="banner error mx-3 mt-3">
          {preview.differs_at !== undefined ? (
            <strong>{t("preview.differsAt", { field: preview.differs_at })}</strong>
          ) : (
            <>
              <strong>{t("preview.parseError")}</strong> {preview.parse_error}
            </>
          )}
        </div>
      )}
      {left.length > 0 && (
        <div className="mx-3 mt-3 rounded-md border border-warn-border bg-warn-surface px-3 py-2 text-xs text-warn">
          {t("preview.leftOut", { list: left.join(", ") })}
        </div>
      )}

      <div className="flex gap-1 border-b border-border px-3 pt-2">
        {tabs.map((tb) => (
          <button
            key={tb.id}
            type="button"
            onClick={() => setTab(tb.id)}
            className={cn(
              "-mb-px flex cursor-pointer items-center gap-1.5 rounded-sm border-b-2 px-2.5 py-1.5 text-xs transition-colors outline-none focus-visible:ring-2 focus-visible:ring-focus",
              tab === tb.id
                ? "border-primary text-foreground"
                : "border-transparent text-muted-foreground hover:text-foreground",
            )}
          >
            {tb.label}
            {tb.badge ? (
              <span className="rounded-full bg-warn-surface-strong px-1.5 text-3xs font-semibold text-warn tabular-nums">
                {tb.badge}
              </span>
            ) : null}
          </button>
        ))}
      </div>

      <div className="min-h-0 flex-1 overflow-auto p-3">
        {tab === "document" && (
          <>
            {diagCount > 0 && (
              <div className="mb-3 rounded-md border border-warn-border bg-warn-surface p-2">
                {diagnostics?.map((d, i) => (
                  <div
                    key={i}
                    className={cn(
                      "py-0.5 text-sm",
                      d.severity === "error" ? "text-destructive" : d.severity === "warning" ? "text-warn" : "",
                    )}
                  >
                    <span className="font-mono text-muted-foreground">
                      {d.index}.{diagnosticPath(d)}
                    </span>{" "}
                    {d.message}
                    {stopNote(d.kind, t) ? <span className="font-semibold"> {stopNote(d.kind, t)}</span> : null}
                  </div>
                ))}
              </div>
            )}
            <div className="text-sm">
              {preview.preview.document.map((n, i) => (
                <Node key={i} node={n} />
              ))}
            </div>
          </>
        )}

        {tab === "yaml" && <CodeBlock text={preview.yaml} lang="yaml" />}

        {tab === "mapping" && <CodeBlock text={JSON.stringify(preview.preview.mapping, null, 2)} lang="json" />}

        {/* Kept mounted (hidden) so a fetched sample survives tab switches;
            keyed by the index's row id so it resets when you switch indexes,
            not when you rename one. */}
        {onSample && (
          <div className={cn(tab !== "sample" && "hidden")}>
            <SampleDoc key={index} onSample={onSample} />
          </div>
        )}
      </div>
    </div>
  );
}

/// Fetches a real document built from one live row — exactly what the sink would
/// write — on demand, so you can sanity-check the schema against actual data.
function SampleDoc({ onSample }: { onSample: (id?: string) => Promise<SampleResponse> }) {
  const { t } = useT();
  const [result, setResult] = useState<SampleResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [rowId, setRowId] = useState("");

  const fetchSample = () => {
    setLoading(true);
    setError(null);
    onSample(rowId.trim() || undefined)
      .then(setResult)
      .catch((e) => setError(String(e)))
      .finally(() => setLoading(false));
  };

  const doc = result?.document;
  const errorText = error ?? (result && !result.db_reachable ? result.error : null);

  // Loaded: the built document, with refresh in the code corner and, when the
  // sample is synthetic or carries a note, a small caption above it.
  if (doc !== undefined && doc !== null && result?.db_reachable !== false) {
    const caption = Boolean(result?.synthetic) || Boolean(result?.note);
    return (
      <div>
        <RowPicker value={rowId} onChange={setRowId} onFetch={fetchSample} />
        {result?.script_failure && <ScriptFailure failure={result.script_failure} />}
        {(result?.printed ?? []).length > 0 && (
          <div className="mb-2 rounded-md border border-border bg-secondary p-2">
            <p className="mb-1 text-2xs uppercase tracking-caps text-muted-foreground">{t("preview.printed")}</p>
            {result?.printed?.map((line, i) => (
              <p key={i} className="font-mono text-xs">
                {line}
              </p>
            ))}
          </div>
        )}
        {caption && (
          <div className="mb-2 flex items-center gap-2 text-2xs text-muted-foreground">
            {result?.synthetic && <span className="badge object">{t("preview.example")}</span>}
            {result?.note && <span>{result.note}</span>}
          </div>
        )}
        <CodeBlock text={JSON.stringify(doc, null, 2)} lang="json" onRefresh={fetchSample} refreshing={loading} />
      </div>
    );
  }

  // Empty / error: a centred prompt with the primary "build" action.
  return (
    <div className="flex flex-col items-center gap-3 py-12 text-center">
      <span className="grid size-12 place-items-center rounded-full border border-border bg-secondary text-accent2">
        <Database className="size-5" />
      </span>
      <div>
        <p className="text-sm font-medium text-foreground">{t("preview.sampleTitle")}</p>
        <p className="mx-auto mt-1 max-w-xs text-xs text-muted-foreground">{t("preview.sampleHint")}</p>
      </div>
      {errorText && <p className="max-w-sm text-xs text-destructive">{errorText}</p>}
      {result?.note && !errorText && <p className="max-w-sm text-xs text-muted-foreground">{result.note}</p>}
      <RowPicker value={rowId} onChange={setRowId} onFetch={fetchSample} />
      <Button size="sm" className="gap-1.5" onClick={fetchSample} disabled={loading}>
        {loading ? <span className="spinner" /> : <Play className="size-3.5" />}
        {loading ? t("preview.building") : t("preview.fetch")}
      </Button>
    </div>
  );
}

/// Which root row to build: blank builds the first row.
function RowPicker({
  value,
  onChange,
  onFetch,
}: {
  value: string;
  onChange: (v: string) => void;
  onFetch: () => void;
}) {
  const { t } = useT();
  return (
    <div className="mb-2 flex w-full max-w-xs items-center gap-2">
      <span className="shrink-0 text-2xs text-muted-foreground">{t("preview.rowId")}</span>
      <Text
        value={value}
        onChange={onChange}
        placeholder={t("preview.rowIdPlaceholder")}
        className="font-mono text-xs"
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            onFetch();
          }
        }}
      />
    </div>
  );
}

/// A script that failed on the sample row: the field, the message, and the
/// script line with a caret under the column.
function ScriptFailure({ failure }: { failure: ScriptErrorDto }) {
  const { t } = useT();
  const gutter = String(failure.line ?? "");
  return (
    <div className="mb-2 rounded-md border border-danger-border bg-danger-surface p-2 text-xs">
      <p className="text-destructive">
        <strong>{t("preview.scriptFailed", { field: failure.field })}</strong> {failure.message}
      </p>
      {failure.excerpt !== undefined && (
        <pre className="mt-1 overflow-x-auto font-mono text-2xs leading-snug text-foreground">
          {`${gutter} | ${failure.excerpt}\n${" ".repeat(gutter.length)} | ${" ".repeat(Math.max((failure.column ?? 1) - 1, 0))}^`}
        </pre>
      )}
      <p className="mt-1 text-2xs text-muted-foreground">{t("preview.scriptFailedHint")}</p>
    </div>
  );
}
