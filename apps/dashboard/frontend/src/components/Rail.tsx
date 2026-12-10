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

/// The left rail: every configured instance with its health, and the page's theme and language.
export function Rail({ monitor, names, selected }: { monitor: Monitor; names: string[]; selected: string }) {
  const { t } = useT();
  return (
    <nav
      aria-label={t("rail.instances")}
      className="flex w-44 shrink-0 flex-col lg:w-56 border-r border-border bg-card"
    >
      <div className="border-b border-border px-4 py-3 text-sm font-semibold">{t("app.title")}</div>
      <div className="px-4 pt-3 pb-1 text-2xs tracking-caps-wide text-muted-foreground uppercase">
        {t("rail.instances")}
      </div>
      <ul className="flex-1 overflow-y-auto px-2 pb-2">
        {names.map((name) => (
          <RailItem key={name} monitor={monitor} name={name} current={name === selected} />
        ))}
      </ul>
      <div className="flex items-center gap-2 border-t border-border p-2">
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
    <li>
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
