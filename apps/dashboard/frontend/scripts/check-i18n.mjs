#!/usr/bin/env node
// Guards the dashboard's translations (the shared checker, over the dashboard's sources and
// catalogs). Run in CI (the dashboard job) and via `npm run check:i18n`.

import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { checkI18n } from "@flusso/ui/check-i18n";

const src = join(dirname(fileURLToPath(import.meta.url)), "..", "src");

process.exit(
  checkI18n({
    sources: [src],
    locales: join(src, "locales"),
    // The health problems and their group titles, level names, flusso's state words, units,
    // chart lines, the exemptions, the operations' errors and the instance menu's rows are looked up by key, not by a literal
    // t("…").
    indirect: [/["']((?:health|groups|level|phase|lane|unit|chart|state|op|exemption|menu)\.[a-zA-Z]+)["']/g],
  }),
);
