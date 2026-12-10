import { Moon, Sun } from "lucide-react";
import { useEffect, useState } from "react";
import { Button } from "@flusso/ui/components/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@flusso/ui/components/select";
import { applyTheme, storedTheme, type Theme } from "@flusso/ui/theme";
import { LANGS, useT } from "../i18n";
import type { Monitor } from "../monitor";
import { InstanceLevel } from "./InstanceLevel";
import { InstanceMenu } from "./InstanceMenu";

const THEME_KEY = "flusso-dashboard.theme";

/// The bar above the page: whose page it is, then the page's theme and language. With several
/// instances the name opens the menu that switches them. A poll re-renders only the dots here whose
/// level it changes.
export function TopBar({ monitor, names, selected }: { monitor: Monitor; names: string[]; selected: string }) {
  return (
    <header className="flex h-14 shrink-0 items-center gap-2 border-b border-border bg-card px-4 lg:px-6">
      <span className="hidden font-semibold md:inline">flusso</span>
      <span aria-hidden className="hidden text-muted-foreground md:inline">
        /
      </span>
      <div className="flex min-w-0 flex-1 items-center gap-1">
        {names.length > 1 ? (
          <InstanceMenu monitor={monitor} names={names} selected={selected} />
        ) : (
          <span className="flex min-w-0 items-center gap-2 text-sm font-medium" title={selected}>
            <InstanceLevel monitor={monitor} name={selected} />
            <span className="truncate">{selected}</span>
          </span>
        )}
      </div>
      <LanguagePicker />
      <ThemeToggle />
    </header>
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
      aria-label={t("bar.toggleTheme")}
      title={t("bar.toggleTheme")}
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
      <SelectTrigger size="sm" aria-label={t("bar.language")} className="shrink-0">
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
