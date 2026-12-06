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
