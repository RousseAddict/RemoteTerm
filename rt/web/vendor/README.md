# Vendored front-end libraries

Copied as-is from the npm registry (only the trailing `sourceMappingURL` comment removed); no npm install, no build step.

| File | Package | sha256 (as vendored) |
|---|---|---|
| `xterm.js` | @xterm/xterm 6.0.0 (2025-12-22, MIT) | `98d0973151aff299…` |
| `xterm.css` | @xterm/xterm 6.0.0 (2025-12-22, MIT) | `854a7c0fb70e8b1a…` |
| `addon-fit.js` | @xterm/addon-fit 0.11.0 (2025-12-22, MIT) | `4df3789fa7bff5d5…` |

Security review (2026-12-05): tarball integrity checked against the registry's sha512; no
dependencies; scanned for network/storage/eval APIs: no fetch/XHR/WebSocket/eval/new Function. Only benign
hits: an unused cookie-reading helper from VS Code's base library, `postMessage` to the page itself for
scheduling, and `window.open` for terminal hyperlinks behind a confirmation dialog.

## `safari12/`: what the server actually serves

xterm.js 6 is published as ES2021+, which iOS 12's WebKit (Safari 12.1, the iPhone 5s app) cannot
parse. `downlevel.sh` lowers the syntax of the two files above with esbuild `--target=safari12`
(no bundling, no new code but esbuild's class-field helper); missing APIs are polyfilled by
`../compat.js`. The originals stay here, unmodified, so the review above still applies to their
code. See `docs/IOS-APP.md` §3.

| File | From | sha256 |
|---|---|---|
| `safari12/xterm.js` | `xterm.js`, esbuild 0.25.12 | `6b9021e16eced19d…` |
| `safari12/addon-fit.js` | `addon-fit.js`, esbuild 0.25.12 | `75e9d8ddfc922028…` |

esbuild was not downloaded: the darwin-x64 0.25.12 binary already installed on this Mac was checked
byte-identical to the registry tarball (binary sha256 `bd09e65a6a1a903c…`, tarball sha512 matching the
registry's integrity) on 2026-12-06. Re-run `ESBUILD=… ./downlevel.sh` after updating xterm.js, then
`node ../safari12-check.mjs` (see its header).
