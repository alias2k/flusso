#!/usr/bin/env bash
# Lay the built website (website/, `npm run build`) over the assembled Pages
# site, whose root already holds the released manual (build-manuals.sh).
#
# The website may replace one file, the root index.html. mdBook writes the
# manual's first chapter there and at introduction.html, so the chapter stays
# reachable. Any other file on both sides would shadow a manual page, so it
# fails the run, before anything is copied.
#
# The website is built from main and the root manual from a release, so a link to
# a page only main has would be dead. Every page the website links to must be in
# the assembled site, or the run fails.
#
# Usage: .github/scripts/add-website.sh <site-dir> <website-dist>
set -euo pipefail

usage="usage: add-website.sh <site-dir> <website-dist>"
site="${1:?$usage}"
dist="${2:?$usage}"

fail() {
  echo "::error::$1" >&2
  exit 1
}

[ -d "$site" ] || fail "no site at $site; run build-manuals.sh first"
[ -f "$dist/index.html" ] || fail "no built website at $dist; run \`npm run build\` in website/ first"
[ -f "$site/introduction.html" ] \
  || fail "$site has no introduction.html: replacing index.html would lose the manual's first chapter"

collisions=0
while IFS= read -r -d '' file; do
  path="${file#"$dist"/}"
  if [ "$path" = index.html ]; then
    continue
  fi
  if [ -e "$site/$path" ]; then
    echo "::error::the website's $path is already in the site" >&2
    collisions=$((collisions + 1))
  fi
done < <(find "$dist" -type f -print0)
[ "$collisions" -eq 0 ] || fail "$collisions file(s) of the website would replace a page of the site"

cp -R "$dist/." "$site/"
# /bench/ is folded in by a later step of pages.yml.
dead=0
while IFS= read -r path; do
  if [ ! -f "$site/$path" ] && [ ! -f "$site/${path%/}/index.html" ]; then
    echo "::error::the website links to /$path, which the site doesn't have" >&2
    dead=$((dead + 1))
  fi
done < <(find "$dist" -name '*.html' -exec grep -ohE 'href="/flusso/[^"#?]*' {} + \
  | sed 's|^href="/flusso/||' | sort -u | grep -v '^bench/')
[ "$dead" -eq 0 ] || fail "$dead link(s) of the website lead nowhere"

echo "website added at the root of $site"
