import { Moon, Sun } from "lucide-react";
import { useEffect, useState } from "react";
import { Button } from "@flusso/ui/components/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@flusso/ui/components/select";
import { cn } from "@flusso/ui/cn";
import { applyTheme, storedTheme, type Theme } from "@flusso/ui/theme";
import { LANGS, useT } from "../i18n";
import type { Monitor } from "../monitor";
import { InstanceLevel } from "./InstanceLevel";
import { InstanceMenu } from "./InstanceMenu";
import { PAGE_COLUMN } from "./grid";

const THEME_KEY = "flusso-dashboard.theme";

/// The bar above the page: whose page it is, then the page's theme and language. With several
/// instances the name opens the menu that switches them. A poll re-renders only the dots here whose
/// level it changes.
export function TopBar({ monitor, names, selected }: { monitor: Monitor; names: string[]; selected: string }) {
  return (
    <header className="scrollbar-gutter-stable shrink-0 overflow-hidden border-b border-border bg-card">
      <div className={cn(PAGE_COLUMN, "flex min-h-14 items-center gap-2 py-2")}>
        <span className="hidden font-semibold md:inline">flusso</span>
        <span aria-hidden className="hidden text-muted-foreground md:inline">
          /
        </span>
        <div className="flex min-w-0 flex-1 items-center gap-1">
          {names.length > 1 ? (
            <InstanceMenu monitor={monitor} names={names} selected={selected} />
          ) : (
            <span className="flex min-w-0 items-center gap-2 text-sm leading-tight font-medium">
              <InstanceLevel monitor={monitor} name={selected} />
              <span className="min-w-0 break-words">{selected}</span>
            </span>
          )}
        </div>
        <LanguagePicker />
        <ThemeToggle />
      </div>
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

/// Picks the page's language. On a phone the button shows its code, its name still read by a screen
/// reader.
function LanguagePicker() {
  const { t, lang, setLang } = useT();
  return (
    <Select value={lang} onValueChange={setLang}>
      <SelectTrigger size="sm" aria-label={t("bar.language")} className="relative shrink-0">
        <SelectValue>
          <span aria-hidden className="uppercase md:hidden">
            {lang}
          </span>
          <span className="sr-only md:not-sr-only">{LANGS[lang]}</span>
        </SelectValue>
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
