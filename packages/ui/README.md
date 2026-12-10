# @flusso/ui

The UI library flusso's web apps share: the designer (`apps/design/frontend`) today, the dashboard next.
Private, never published, consumed as TypeScript source through the npm workspace at the repository root (no build step).

| Import                         | What it is                                                                                                                                                  |
| ------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `@flusso/ui/components/<atom>` | The shadcn atoms (`button`, `dialog`, `select`, `tooltip`, …), tuned to the flusso palette.                                                                 |
| `@flusso/ui/cn`                | `cn(...)`: class names merged, Tailwind conflicts resolved (the last wins).                                                                                 |
| `@flusso/ui/i18n`              | `I18nProvider` (the app's languages and catalogs; a missing key falls back to the base catalog) and `useT()` → `t("ns.key", vars?)`, ICU `plural`/`select`. |
| `@flusso/ui/theme`             | `storedTheme(key)` / `applyTheme(theme, key)`: the dark-first theme switch on `html[data-theme]`.                                                           |
| `@flusso/ui/theme.css`         | The palette, shadcn's tokens mapped onto it as `@theme inline`, the `dark:` variant, app-wide basics.                                                       |
| `@flusso/ui/check-i18n`        | `checkI18n(...)`: the translation check every app runs in CI.                                                                                               |

## Using it from an app

Add `"@flusso/ui": "*"` to the app's dependencies, add the app to the root `package.json`'s `workspaces`, then in its stylesheet:

```css
@import "tailwindcss";
@import "@flusso/ui/theme.css";
```

Give the app its own catalogs (each app owns its namespaces) and wrap it in `I18nProvider`.
The package holds no strings and nothing app-specific; an app's own tokens go in its own `@theme inline` block.

Rules for what goes here (rem not px, custom values as `@theme` tokens) are in the repository's `CLAUDE.md`.
