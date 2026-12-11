import { Check, Copy, RefreshCw, TextSelect } from "lucide-react";
import { Fragment, useEffect, useRef, useState } from "react";
import { useT } from "../i18n";
import { copyText } from "@flusso/ui/clipboard";
import { jsonLine, yamlLine } from "./highlight";
import { Tooltip, TooltipContent, TooltipTrigger } from "@flusso/ui/components/tooltip";

/// Shared style for the small corner action buttons over a code block.
const CORNER =
  "grid size-7 cursor-pointer place-items-center rounded-md border border-border bg-secondary text-muted-foreground backdrop-blur transition-colors hover:text-foreground disabled:opacity-50"; // colours: state fade

/// A highlighted code block reusing the `pre.yaml` surface, with copy (and an
/// optional refresh) pinned to its top-right corner. Lines are joined by
/// newlines (preserved by `white-space: pre`), so blank lines survive.
export function CodeBlock({
  text,
  lang,
  onRefresh,
  refreshing,
}: {
  text: string;
  lang: "yaml" | "json";
  onRefresh?: () => void;
  refreshing?: boolean;
}) {
  const { t } = useT();
  const [copy, setCopy] = useState<"idle" | "copied" | "failed">("idle");
  useEffect(() => {
    if (copy === "idle") return;
    const timer = setTimeout(() => setCopy("idle"), copy === "failed" ? 6000 : 1500);
    return () => clearTimeout(timer);
  }, [copy]);
  const preRef = useRef<HTMLPreElement>(null);
  const render = lang === "yaml" ? yamlLine : jsonLine;
  const selectAll = () => {
    const el = preRef.current;
    const sel = window.getSelection();
    if (!el || !sel) return;
    const range = document.createRange();
    range.selectNodeContents(el);
    sel.removeAllRanges();
    sel.addRange(range);
  };
  const copyAll = async () => setCopy((await copyText(text)) ? "copied" : "failed");
  return (
    <div className="relative">
      <div className="absolute top-2 right-2 z-10 flex items-center gap-1.5">
        {copy === "failed" && (
          <span
            role="alert"
            className="rounded-md border border-warn-border bg-warn-surface px-2 py-1 text-xs text-warn"
          >
            {t("preview.copyFailed")}
          </span>
        )}
        {onRefresh && (
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                aria-label={t("preview.refresh")}
                onClick={onRefresh}
                disabled={refreshing}
                className={CORNER}
              >
                {refreshing ? <span className="spinner" /> : <RefreshCw className="size-3.5" />}
              </button>
            </TooltipTrigger>
            <TooltipContent side="top">{t("preview.refresh")}</TooltipContent>
          </Tooltip>
        )}
        <Tooltip>
          <TooltipTrigger asChild>
            <button type="button" aria-label={t("preview.selectAll")} onClick={selectAll} className={CORNER}>
              <TextSelect className="size-3.5" />
            </button>
          </TooltipTrigger>
          <TooltipContent side="top">{t("preview.selectAll")}</TooltipContent>
        </Tooltip>
        <Tooltip>
          <TooltipTrigger asChild>
            <button type="button" aria-label={t("preview.copy")} onClick={() => void copyAll()} className={CORNER}>
              {copy === "copied" ? <Check className="size-3.5 text-primary" /> : <Copy className="size-3.5" />}
            </button>
          </TooltipTrigger>
          <TooltipContent side="top">{copy === "copied" ? t("preview.copied") : t("preview.copy")}</TooltipContent>
        </Tooltip>
      </div>
      <pre ref={preRef} className="yaml cursor-text">
        {text.split("\n").map((line, i) => (
          <Fragment key={i}>
            {render(line)}
            {"\n"}
          </Fragment>
        ))}
      </pre>
    </div>
  );
}
