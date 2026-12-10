#!/usr/bin/env node
// Guards the designer's translations (the shared checker, over the designer's
// sources and catalogs). Run in CI (designer-frontend job) and via
// `npm run check:i18n`.

import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { checkI18n } from "@flusso/ui/check-i18n";

const src = join(dirname(fileURLToPath(import.meta.url)), "..", "src");

process.exit(
  checkI18n({
    sources: [src],
    locales: join(src, "locales"),
    // KIND_HELP looks its keys up by field kind.
    indirect: [/["'](kindHelp\.[a-z_]+)["']/g],
  }),
);
