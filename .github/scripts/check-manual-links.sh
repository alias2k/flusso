#!/usr/bin/env bash
# Every `alias2k.github.io/flusso/<path>` URL in the repo's markdown and Rust
# sources must resolve to a page in the freshly built book (docs/book), and a
# `#fragment` must be an element id on that page. The `/schemas/` tree (from
# release tags) and `/bench/` (from the `benchmarks` data branch) are assembled
# by pages.yml, not by mdbook, so they are skipped; so are the website's own
# paths (its translations and /site-assets/, from website/). Its index.html takes
# the root over from the manual's, so the bare root URL resolves either way.
#
# The site root serves the newest release's manual and /main/ serves main's
# (pages.yml). This checks against the book built from this checkout, so a
# link must exist here: a root link reaches readers through crates.io at
# release, when the root has caught up. A `/main/<path>` URL is checked
# against the same book, since that is the book /main/ will serve.
#
# Usage: .github/scripts/check-manual-links.sh [book-dir]   (default docs/book)
set -euo pipefail

book="${1:-docs/book}"
[ -d "$book" ] || { echo "no built book at $book — run \`mdbook build docs\` first" >&2; exit 2; }

fail=0
while IFS= read -r line; do
  file="${line%%:*}"
  url="${line#*:}"
  url="${url%.}"
  path="${url#https://alias2k.github.io/flusso}"
  path="${path#/}"
  case "$path" in schemas/*|bench|bench/*) continue ;; esac
  case "$path" in it|it/*|pl|pl/*|de|de/*|es|es/*|fr|fr/*|site-assets/*) continue ;; esac
  case "$path" in main|main/*) path="${path#main}"; path="${path#/}" ;; esac
  fragment=""
  case "$path" in *'#'*) fragment="${path#*#}"; path="${path%%#*}" ;; esac
  case "$path" in ""|*/) path="${path}index.html" ;; esac
  target="$book/$path"
  if [ ! -f "$target" ]; then
    echo "::error file=$file::$url → no such page in the built book ($target)"
    fail=1
    continue
  fi
  if [ -n "$fragment" ] && ! grep -q "id=\"$fragment\"" "$target"; then
    echo "::error file=$file::$url → no element with id \"$fragment\" on that page"
    fail=1
  fi
done < <(grep -rHoE --include='*.md' --include='*.rs' --include='*.toml' --include='*.yml' --include='*.yaml' \
           --exclude-dir=target --exclude-dir=node_modules --exclude-dir=book --exclude-dir=dist \
           'https://alias2k\.github\.io/flusso[A-Za-z0-9_./#-]*' . 2>/dev/null \
         | sed -E 's#^\./##' | sort -u)

if [ "$fail" -ne 0 ]; then
  echo "manual deep links are broken (see above)" >&2
  exit 1
fi
echo "manual deep links resolve"
