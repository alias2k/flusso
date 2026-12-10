import { Moon, Sun } from "lucide-react";
import { useEffect, useState } from "react";
import { Button } from "@flusso/ui/components/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@flusso/ui/components/select";
import { cn } from "@flusso/ui/cn";
import { applyTheme, storedTheme, type Theme } from "@flusso/ui/theme";
import { LANGS, useT } from "../i18n";
import { useInstance, type Monitor } from "../monitor";
import { hrefOf } from "../route";
import { LEVEL_KEY } from "../model/health";
import { HealthDot } from "./HealthDot";

const THEME_KEY = "flusso-dashboard.theme";

/// The rail: every configured instance with its health, and the page's theme and language. From
/// `md` up it is a column left of the page; on a phone a bar above it (the title, then the
/// instances in one row that scrolls sideways beside the controls), so the page keeps the screen's
/// width. Both read in the order the elements come, so Tab follows what is seen.
export function Rail({ monitor, names, selected }: { monitor: Monitor; names: string[]; selected: string }) {
  const { t } = useT();
  return (
    <nav
      aria-label={t("rail.instances")}
      className="flex shrink-0 flex-wrap items-center border-b border-border bg-card md:w-44 md:flex-col md:flex-nowrap md:items-stretch md:border-r md:border-b-0 lg:w-56"
    >
      <div className="w-full px-4 py-3 text-sm font-semibold md:border-b md:border-border">{t("app.title")}</div>
      <div className="hidden px-4 pt-3 pb-1 text-2xs tracking-caps-wide text-muted-foreground uppercase md:block">
        {t("rail.instances")}
      </div>
      <ul className="flex min-w-0 flex-1 gap-1 overflow-x-auto px-2 py-2 md:flex-col md:gap-0 md:overflow-y-auto md:pt-0">
        {names.map((name) => (
          <RailItem key={name} monitor={monitor} name={name} current={name === selected} />
        ))}
      </ul>
      <div className="flex items-center gap-2 p-2 md:border-t md:border-border">
        <ThemeToggle />
        <LanguagePicker />
      </div>
    </nav>
  );
}

function RailItem({ monitor, name, current }: { monitor: Monitor; name: string; current: boolean }) {
  const { t } = useT();
  const level = useInstance(monitor, name)?.health.level ?? "unknown";
  return (
    <li className="shrink-0 md:shrink">
      <a
        href={hrefOf(name)}
        aria-current={current ? "page" : undefined}
        title={t(LEVEL_KEY[level])}
        className={cn(
          "flex items-center gap-2 rounded-md px-2 py-1.5 text-sm hover:bg-row-hover",
          current && "bg-accent font-medium",
        )}
      >
        <HealthDot level={level} />
        <span className="truncate">{name}</span>
        <span className="sr-only">{t(LEVEL_KEY[level])}</span>
      </a>
    </li>
  );
}

function ThemeToggle() {
  const { t } = useT();
  const [theme, setTheme] = useState<Theme>(() => storedTheme(THEME_KEY));
  useEffect(() => applyTheme(theme, THEME_KEY), [theme]);
  return (
    <Button
      variant="ghost"
      size="icon-sm"
      aria-label={t("rail.toggleTheme")}
      title={t("rail.toggleTheme")}
      onClick={() => setTheme(theme === "dark" ? "light" : "dark")}
    >
      {theme === "dark" ? <Sun /> : <Moon />}
    </Button>
  );
}

function LanguagePicker() {
  const { t, lang, setLang } = useT();
  return (
    <Select value={lang} onValueChange={setLang}>
      <SelectTrigger size="sm" aria-label={t("rail.language")} className="flex-1">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {Object.entries(LANGS).map(([code, label]) => (
          <SelectItem key={code} value={code}>
            {label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}
