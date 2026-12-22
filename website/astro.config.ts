import { defineConfig, fontProviders } from "astro/config";
import { LOCALES, DEFAULT_LOCALE } from "./src/i18n/locales";

const LATIN =
  "U+0000-00FF,U+0131,U+0152-0153,U+02BB-02BC,U+02C6,U+02DA,U+02DC,U+0304,U+0308,U+0329,U+2000-206F,U+20AC,U+2122,U+2191,U+2193,U+2212,U+2215,U+FEFF,U+FFFD";
const LATIN_EXT =
  "U+0100-02BA,U+02BD-02C5,U+02C7-02CC,U+02CE-02D7,U+02DD-02FF,U+1E00-1E9F,U+1EF2-1EFF,U+2020,U+20A0-20AB,U+20AD-20C0,U+2113";

/** One variable face split by script, so a page downloads the extended Latin file only when its language needs it. */
function face(family: string) {
  return [
    { subset: "latin", range: LATIN },
    { subset: "latin-ext", range: LATIN_EXT },
  ].map(({ subset, range }) => ({
    src: [`./node_modules/@fontsource-variable/${family}/files/${family}-${subset}-wght-normal.woff2`] as [string],
    weight: "300 800",
    style: "normal",
    unicodeRange: [range] as [string],
  }));
}

export default defineConfig({
  site: "https://alias2k.github.io",
  base: "/flusso",
  trailingSlash: "ignore",
  // The manual is served from the same root, so every file but the pages sits under one folder of its own.
  build: { assets: "site-assets", inlineStylesheets: "always" },
  i18n: {
    locales: [...LOCALES],
    defaultLocale: DEFAULT_LOCALE,
    routing: { prefixDefaultLocale: false },
  },
  prefetch: false,
  devToolbar: { enabled: false },
  fonts: [
    {
      provider: fontProviders.local(),
      name: "Funnel Sans",
      cssVariable: "--font-sans",
      fallbacks: ["system-ui", "sans-serif"],
      options: { variants: face("funnel-sans") as never },
    },
    {
      provider: fontProviders.local(),
      name: "Funnel Display",
      cssVariable: "--font-display",
      fallbacks: ["system-ui", "sans-serif"],
      options: { variants: face("funnel-display") as never },
    },
    {
      provider: fontProviders.local(),
      name: "Commit Mono",
      cssVariable: "--font-mono",
      fallbacks: ["ui-monospace", "monospace"],
      options: {
        variants: [
          {
            src: ["./node_modules/@fontsource/commit-mono/files/commit-mono-latin-400-normal.woff2"],
            weight: "400",
            style: "normal",
          },
        ],
      },
    },
  ],
});
