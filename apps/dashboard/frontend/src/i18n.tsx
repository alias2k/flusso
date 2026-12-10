import type { ReactNode } from "react";
import { I18nProvider as Provider, type I18nConfig } from "@flusso/ui/i18n";
import { en } from "./locales/en";
import { it } from "./locales/it";

export { useT, type Translate } from "@flusso/ui/i18n";

/// The languages the dashboard ships, by BCP-47 code. `en` is the base catalog; other languages
/// fall back to it for any missing key.
export const LANGS: Record<string, string> = { en: "English", it: "Italiano" };

const config: I18nConfig = { languages: LANGS, catalogs: { en, it }, base: "en", storageKey: "flusso-dashboard.lang" };

/// The shared translator, over the dashboard's catalogs.
export function I18nProvider({ children }: { children: ReactNode }) {
  return <Provider config={config}>{children}</Provider>;
}
