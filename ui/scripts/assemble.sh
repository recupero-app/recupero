#!/bin/sh
# Assembles the site of the configuration UI: the renderer markdown-pages.js
# and the libraries it loads, from node_modules (installed with `npm ci` from
# package-lock.json), plus the content of site/. The Dockerfile runs it; the
# result is served by recupero-web from memory, with the compressed copies
# that precompress.mjs writes next to the text files.
#
#   scripts/assemble.sh <output directory>
set -eu

out=${1:?usage: assemble.sh <output directory>}
root=$(cd "$(dirname "$0")/.." && pwd)
renderer="$root/node_modules/markdown-pages"

if [ ! -f "$renderer/markdown-pages.js" ]; then
  echo "assemble.sh: $renderer/markdown-pages.js not found; run npm ci first" >&2
  exit 1
fi

mkdir -p "$out/assets/vendor"
cp "$renderer/markdown-pages.js" "$out/"
cp "$renderer/LICENSE" "$out/LICENSE-markdown-pages.txt"
# Only what the UI loads, each library with its licence; not the
# highlighter or the editor.
for lib in showdown dompurify showdown-forms; do
  cp -r "$renderer/assets/vendor/$lib" "$out/assets/vendor/"
done
cp -r "$root/site/." "$out/"
files=$(find "$out" -type f | wc -l | tr -d ' ')
# Compressed copies of the text files, served to clients that accept them.
node "$root/scripts/precompress.mjs" "$out"
echo "assembled $files files in $out, with compressed copies of the text files"
