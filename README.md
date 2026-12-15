# RemoteTerm

Keep your Mac's terminal sessions alive when you close the window, and follow or answer
Claude Code from your phone on the same Wi-Fi.

`rt` is one small Rust binary. A background daemon owns your shell sessions; Terminal.app windows
are just screens attached to them. Turn on remote access and a phone or a browser on your network
can attach too: a list of what each Claude is doing, its pending question or permission request
as buttons, its conversation, and the full terminal when you need it.

<p align="center">
  <img src="docs/screenshots/home.png" width="200" alt="Sessions list: Claude sessions sorted by who needs you, then plain terminals">
  <img src="docs/screenshots/peek.png" width="200" alt="Answering a permission request from the phone">
  <img src="docs/screenshots/agent.png" width="200" alt="Agent tab: Claude's conversation and steps, read from its transcript">
  <img src="docs/screenshots/terminal.png" width="200" alt="The real terminal, with a key bar for Esc, arrows, Claude's menu numbers">
</p>

<p align="center">
  <img src="docs/screenshots/wide.png" width="820" alt="On a wide screen, the conversation and the terminal side by side">
</p>

## What you get

- **Sessions that outlive their window.** Close a window while something runs (Claude, a build,
  vim) and the session keeps going; `rt attach` brings it back. No tmux-style UI: scrolling,
  selection and tabs stay your terminal's own.
- **Your terminals on your phone** (off by default). `rt remote on --for 2h` opens a page on your
  local network; scan the QR code once to pair a device. Key bar, dictation-friendly compose box,
  swipe to scroll back. The session resizes to the smallest screen in front and gives the Mac its
  size back when the phone locks.
- **Claude Code supervision.** With `rt claude install`, every Claude started in an rt session
  reports through hooks: *needs you* (permission, question, plan), *working* (with the current
  step), *done* (with its last reply), *ready*. From the phone you can:
  - approve or refuse with Claude's own options, reply, stop it, switch its permission mode;
  - read its conversation as a timeline (edits with their diff, commands with their output);
  - send it a photo, run a slash command or a skill, browse its past conversations;
  - get an alert when it needs you or finishes a long turn.
- **An optional iPhone app** (`ios/`): a ~70 KB Objective-C wrapper of the same page, for iOS 12.2
  and later (it was made for an iPhone 5s). It adds QR pairing from its own camera, notifications for
  a few minutes after you leave it, and a native browser for a session's files. It is sideloaded,
  not on the App Store: see [docs/IOS-APP.md](docs/IOS-APP.md).

## Requirements

- macOS (built and used on macOS 11 Big Sur, Intel). It uses macOS-only APIs, so it doesn't build
  on Linux as is.
- Rust 1.85 or later (edition 2024) to build.
- Terminal.app or iTerm2, with a profile that starts `rt shell` (below).
- Optional: Claude Code, a phone or tablet on the same network, Xcode 13 for the iPhone app.

## Quick start

```sh
git clone https://github.com/RousseAddict/RemoteTerm.git
cd RemoteTerm/rt
cargo build --release
./target/release/rt install   # copies the binary to ~/.rt/bin/rt, nothing else
~/.rt/bin/rt enable           # prints the command for your terminal profile
```

1. In Terminal.app, duplicate your profile (e.g. **Basic** → **Basic (rt)**), set *Shell › Run
   command* to the `…/.rt/bin/rt shell` line that `rt enable` printed, and untick *Run inside
   shell*. Open a window with it: it looks like any other window. Make it the default when you're
   happy.
2. For Claude Code: `rt claude install` (adds rt's hook to `~/.claude/settings.json`, keeps a
   backup; `rt claude uninstall` removes exactly that).
3. For the phone: `rt remote on --for 2h`, then scan the QR code with the phone's camera. Next
   time, just open the address (or add it to the home screen).

Everyday commands: `rt ls`, `rt attach`, `rt kill`, `rt status`, `rt remote off`, `rt disable`.
The full reference (every command, the page, Claude support, files, behaviour) is in
[rt/README.md](rt/README.md).

## How it works

```
 Terminal window ── rt shell ──┐   Unix socket, local only
                               ▼
 claude / zsh / vim ◄─ PTY ─► rt daemon ── screen model, session states
        │                      ▲
        └─ hooks ── rt hook ───┘
                               ▲
          rt remote serve ─────┘   separate process, only while remote access is on
                │ HTTP + WebSocket, local network, paired devices only
                ▼
   page in a browser (xterm.js)   ·   iPhone app (the same page in a WKWebView)
```

- The daemon keeps a screen model of each session (vt100), so a window or a phone that attaches
  gets the current screen at once. It starts with the first rt window and exits when no session is
  left.
- Claude's state comes from its hooks; a few seconds after the last event, rt double-checks the
  screen (a choice menu, the busy spinner), because hooks don't report everything.
- The Agent tab reads Claude's transcript (`~/.claude/projects/…`) in the remote server process,
  never in the daemon.

## Security

- Remote access is **off by default**; when off, no port is open. `rt remote off` closes it and
  disconnects every device; an optional time limit turns it off by itself.
- Served only to this Mac and to devices on the same Wi-Fi/Ethernet subnet. **Plain HTTP, not
  encrypted**: use it on your home network, not on public Wi-Fi. There is no access from outside
  your network.
- Each device pairs with a one-time code (QR or typed, 5 wrong codes cancel it), then holds a random
  256-bit token. Host and Origin are checked on every request, so other websites and DNS rebinding
  can't reach it.
- The session daemon never touches the network. The hook sends rt a summary of each step, and the
  full pending request only while Claude waits for you; never tool output. Everything a device does
  is logged in `~/.rt/audit.log`.
- Commands that delete or overwrite (`rm -rf`, force-push, `curl | sh`…) need a second tap, and an
  answer is typed only if the same menu is still on screen.

## Repository

| Path | |
|---|---|
| [`rt/`](rt) | The `rt` binary: daemon, client, remote server, Claude hook ([reference](rt/README.md)) |
| [`rt/web/`](rt/web) | The page served to phones and browsers (vanilla JS, built into the binary) |
| [`ios/`](ios) | The iPhone app (Objective-C, no dependencies) |
| [`docs/IOS-APP.md`](docs/IOS-APP.md) | The app's design, build and install |

Dependencies: `libc`, `vt100`, `qrcodegen` (Rust); xterm.js 6 and its fit addon, vendored in
`rt/web/vendor/` with their MIT licenses. No npm, no build step for the page.

## Development

```sh
cd rt
cargo test                                          # unit and end-to-end tests (real PTYs)
RT_WEB_DIR=$PWD/web rt remote serve --port 7690     # serve the page from disk while editing it
ACORN=/path/to/acorn/dist/acorn.js node web/safari12-check.mjs   # the page must still run on iOS 12
```

More in [rt/README.md › Development](rt/README.md#development).

## Status

A personal project, used every day on one Mac with Claude Code 2.1. Claude Code's hooks, transcript
and screen are not a stable interface, so a new Claude Code version can need small updates here.
Not affiliated with Anthropic.

## License

[MIT](LICENSE). The vendored xterm.js and its fit addon keep their own MIT licenses
([`rt/web/vendor/`](rt/web/vendor)).
