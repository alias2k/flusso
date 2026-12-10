import { useT } from "../i18n";
import type { Word } from "../model/matrix";

/// A state word, translated, or raw beside a translated "unknown".
export function WordText({ word, className }: { word: Word; className?: string }) {
  const { t } = useT();
  if ("key" in word) return <span className={className}>{t(word.key)}</span>;
  return (
    <span className={className}>
      <code>{word.unknown}</code> <span className="text-warn">({t("header.unknown")})</span>
    </span>
  );
}
