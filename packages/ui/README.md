# @flusso/ui

The UI library flusso's web apps share: the designer (`apps/design/frontend`) and the dashboard (`apps/dashboard/frontend`).
Private, never published, consumed as TypeScript source through the npm workspace at the repository root (no build step).

| Import                         | What it is                                                                                                                                                  |
| ------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `@flusso/ui/components/<atom>` | The shadcn atoms (`button`, `dialog`, `select`, `tooltip`, …), tuned to the flusso palette.                                                                 |
| `@flusso/ui/cn`                | `cn(...)`: class names merged, Tailwind conflicts resolved (the last wins).                                                                                 |
| `@flusso/ui/i18n`              | `I18nProvider` (the app's languages and catalogs; a missing key falls back to the base catalog) and `useT()` → `t("ns.key", vars?)`, ICU `plural`/`select`. |
| `@flusso/ui/theme`             | `storedTheme(key)` / `applyTheme(theme, key)`: the dark-first theme switch on `html[data-theme]`.                                                           |
| `@flusso/ui/theme.css`         | The palette (scales, semantic tokens), shadcn's tokens mapped onto it as `@theme inline`, the `dark:` variant, app-wide basics.                             |
| `@flusso/ui/check-i18n`        | `checkI18n(...)`: the translation check every app runs in CI.                                                                                               |
| `@flusso/ui/palette`           | `themeVariables(...)`, `readThemeColours(...)`, `oklchToHex(...)`: a stylesheet's palette resolved as a browser would, for an app's palette tests.          |

## Using it from an app

Add `"@flusso/ui": "*"` to the app's dependencies, add the app to the root `package.json`'s `workspaces`, then in its stylesheet:

```css
@import "tailwindcss";
@import "@flusso/ui/theme.css";
```

Give the app its own catalogs (each app owns its namespaces) and wrap it in `I18nProvider`.
The `config` object may be built inline, but each catalog object must keep its identity across renders (import it from a module, don't build it while rendering): `t`, and with it every `useT()` consumer, is rebuilt when the active or base catalog changes identity.
The package holds no strings and nothing app-specific; an app's own tokens go in its own `@theme inline` block.

## Colours

The palette has three layers:

1. **Scales**: `--<hue>-<step>`, 50–950, in `oklch()`. Tailwind v3's (`slate`, `emerald`, `red`, …) plus `neutral` (flusso's blue-grey) and `gold` (the dark warn). Primitives: only a token definition names one.
2. **Semantic tokens**: `--bg`, `--panel`, `--row-hover`, `--accent-surface`, `--danger-border`, `--warn-surface`, …, one step per theme. Components name only these.
3. **Tailwind colours**: `bg-card`, `border-danger-border`, `text-faint-foreground`, … over the tokens. Tailwind's own colours are switched off.

No colour is made by transparency: no `bg-muted/50`, no `rgba()`, `hsla()` or `color-mix()`, no `opacity` to tint text. A whole element faded for a state (disabled, stale) may use `opacity`, with a `colours: state fade` comment on the same line. The comment covers its whole line, so keep one marked fade per line. A tint is its own step. The only see-through colours are `--overlay` and the `--shadow-*` shadows, defined in `theme.css` and nowhere else; a fade to `transparent` (a gradient) is defined there too.
`npm test` here checks both: `scripts/palette.test.mjs` pins every step and token, `scripts/check-colours.mjs` (also `npm run check:colours`) fails on a see-through colour in this package or any app, and on a `var(--x)` colour no stylesheet defines.

Rules for what goes here (rem not px, custom values as `@theme` tokens, colours) are in the repository's `CLAUDE.md`.

## Adding an atom

Run `npx shadcn@latest add <atom>` in `packages/ui`: `components.json` sends it to `src/components/`, importing `cn` from `@flusso/ui/cn` (the aliases resolve through this package's `tsconfig.json` paths).
