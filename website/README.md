# flusso-website

flusso's website: one page, in six languages, at the root of the project's GitHub Pages site. It's an Astro static build with hand-written CSS and small vanilla TypeScript modules, no framework.

It's an npm package of its own, outside the npm workspace at the repo root, with its own `package-lock.json`. That's deliberate: a dependency moved here never moves the designer's committed `dist/`.

## Commands

CI and the Pages workflow use Node 26. Run these in `website/`:

| Command             | What it does                                                                         |
| ------------------- | ------------------------------------------------------------------------------------ |
| `npm ci`            | install                                                                              |
| `npm run dev`       | dev server at `http://localhost:4321/flusso/` (`just site` from the repo root)       |
| `npm run build`     | static build into `dist/`, never committed (`just site-build`)                       |
| `npm run preview`   | serve the last build                                                                 |
| `npm run typecheck` | `astro check`: TypeScript, components, and every translation's keys                  |
| `npm test`          | the demos' models, and that every translation is complete and keeps its placeholders |
| `npm run format`    | Prettier (`format:check` is what CI runs)                                            |

CI's `website (types + tests + build)` job runs the format check, the type check, the tests, and the build.

## Layout

| Path                                | Holds                                                                                      |
| ----------------------------------- | ------------------------------------------------------------------------------------------ |
| `src/pages/[...locale]/index.astro` | the page, rendered once per language                                                       |
| `src/layouts/Base.astro`            | the document around it: head, fonts, language links                                        |
| `src/components/`                   | one component per section                                                                  |
| `src/scripts/`                      | the TypeScript a section runs in the browser; `motion.ts` and `theme.ts` are shared        |
| `src/i18n/`                         | `locales.ts` lists the languages, `locales/<language>/` holds one catalog file per section |
| `src/styles/`                       | `tokens.css` (colours, type, spacing) and `base.css`                                       |
| `src/links.ts`                      | every address the page links to, the manual's included                                     |
| `public/site-assets/`               | files served as they are                                                                   |

## Rules

- **TypeScript only.** Browser code lives in `src/scripts/` and loads from its component's `<script>`.
- **The page works without it.** Each component renders its starting state at build time.
- **Colours come from tokens.** A component names a variable from `tokens.css`, never a colour, so both themes stay in step.
- **Reduced motion gets the result, not the movement.** Ask `motion.ts` before animating, and run nothing off screen.
- **No text outside the catalogs.** Every visible or spoken string is a key in `src/i18n/locales/`. Code samples, file names and SQL aren't translated. A string may hold two marks, `` `code` `` and `*emphasis*`, rendered by `rich()`.
- **Every file but the pages goes under `site-assets/`.** The manual shares the root, and the publish step refuses a file both have.

## Where the facts come from

- **Benchmark numbers** are in `src/i18n/locales/*/soundings.ts` and `src/components/Soundings.astro`. Update every language together, from the published [benchmark history](https://alias2k.github.io/flusso/bench/).
- **Screenshots** are in `src/assets/`. Retake them when the designer or the dashboard changes what they show.
- **What flusso does** is the manual's to say. The page summarises it and links there; a change in behaviour that makes the summary wrong updates it too.

## Add a language

1. Add its code to `LOCALES`, and its own name to `LOCALE_NAMES`, in `src/i18n/locales.ts`.
2. Copy `src/i18n/locales/en/` to a folder named after the code, and translate it.
3. Import the folder in `src/i18n/index.ts`, and add it to `CATALOGS`.
4. Add the folder to the paths `.github/scripts/check-manual-links.sh` skips: it's no page of the manual.

`npm run typecheck` holds every language to the English catalog's shape, so a missing, extra or misspelt key fails. German runs about a third longer than English: check the page at 320 px before you call it done.

## How it's published

`.github/workflows/pages.yml` builds it from `main` on every deploy, and `.github/scripts/add-website.sh` lays it over the released manual. It takes over `index.html` and adds a folder per translation plus `site-assets/`. Every other page at the root is the manual's, whose first chapter stays at `introduction.html`. The script fails the deploy if any other file would be replaced.
