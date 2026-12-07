#!/bin/bash
# Rebuild vendor/safari12/ from the vendored files, for iOS 12 (the iPhone 5s app).
#
# xterm.js 6 is published as ES2021+ (optional chaining, ??, class static blocks...).
# iOS 12's WebKit (Safari 12.1) cannot even parse that, so the page would stay blank.
# esbuild lowers the syntax only: same code, same behaviour, no bundling, no new code
# except esbuild's tiny class-field helper. Missing *APIs* are polyfilled by compat.js.
#
# Nothing is downloaded: point ESBUILD at an esbuild binary you already trust.
#   ESBUILD=/path/to/esbuild ./downlevel.sh
# Verified 2026-12-06 with esbuild 0.25.12 (darwin-x64 binary sha256 bd09e65a6a1a903c…,
# identical to the registry tarball). Output hashes are recorded in README.md.
set -euo pipefail
cd "$(dirname "$0")"
: "${ESBUILD:?set ESBUILD to an esbuild binary}"
mkdir -p safari12
for f in xterm.js addon-fit.js; do
  "$ESBUILD" "$f" --target=safari12 --minify --log-level=warning --outfile="safari12/$f"
done
"$ESBUILD" --version
shasum -a 256 xterm.js addon-fit.js safari12/xterm.js safari12/addon-fit.js
