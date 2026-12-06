# rt — local core (M1), Wi-Fi remote access (M2), Claude Code states (M3)

A small background daemon owns your shell sessions. Terminal windows are just screens attached
to it, so sessions survive closing a window, and a phone or a browser on the same Wi-Fi can attach
too. There is no tmux-style UI: one window = one session, and scrolling, selection and tabs stay
Terminal.app's.

## Install

```sh
cd rt
cargo build --release
./target/release/rt install        # copies the binary to ~/.rt/bin/rt (nothing else changes)
~/.rt/bin/rt enable                # local toggle on (only matters once a profile runs `rt shell`)
```

Upgrading from an older `rt` whose daemon is still running: a new protocol version is refused by the old
daemon, and new windows fall back to a plain shell (with a message) until it exits. Close the rt windows
(or end their sessions with `rt kill`), and the next window starts the new daemon.

## Try it safely in Terminal.app (separate profile)

1. Terminal > Settings > Profiles > select **Basic** > ⚙︎ (bottom) > **Duplicate Profile**, name it **Basic (rt)**.
2. In **Basic (rt)** > **Shell** tab:
   - *Startup* > tick **Run command**: `/Users/<you>/.rt/bin/rt shell`, and **untick "Run inside shell"**.
   - *Ask before closing* > "Only if there are processes other than the login shell and:" > add **`rt`**
     (rt keeps busy sessions alive when a window closes, so nothing is lost).
3. Open a window with Shell > New Window > **Basic (rt)**. It should look exactly like a normal window.
4. Once you're happy, select **Basic (rt)** and click **Default** to use it for every new window.

## Everyday use

| Command | What it does |
|---|---|
| `rt ls` | List sessions (id, name, attached windows or "detached", remote viewers, size, running program, age, folder) |
| `rt attach [ID\|NAME]` | Re-attach a session in this window (default: the most recent one without a window) |
| `rt new [-n NAME]` | Start a named session in the current terminal |
| `rt kill ID\|NAME` | End a session |
| `rt screen ID\|NAME` | Print a session's visible screen as plain text |
| `rt send ID\|NAME TEXT` | Type into a session (`\r` Enter, `\e` Esc, `\t`, `\n`, `\xNN`) |
| `rt status` | Local toggle, daemon, sessions, remote access |
| `rt enable` / `rt disable` | New windows inside rt / plain shells (existing sessions keep running) |

Inside a session, `$RT_SESSION` holds its id (Claude Code's hooks use it to report to the right session).

## Remote access from the iPhone (same Wi-Fi)

Off by default. When off, **no network port is open**.

```sh
rt remote on --for 2h     # or without --for: stays on until `rt remote off`
```

It prints the address (`http://<your-mac>.local:7681`) and a **QR code** (about 30 lines tall: make the window
tall enough to show all of it). The first time, scan it with the
iPhone's Camera app: Safari opens the page and the phone is paired (the code works once, for 10 minutes).
From then on, just open the address (bookmark it, or *Share > Add to Home Screen*). No QR handy?
`rt remote pair` shows a new code you can type on the page.

| Command | What it does |
|---|---|
| `rt remote on [--for 30m\|2h\|1h30m]` | Start the server (Wi-Fi only) and show a pairing QR code |
| `rt remote off` | Close the port and disconnect every device. Sessions keep running |
| `rt remote pair` | New one-time pairing code + QR code |
| `rt remote devices` / `rt remote forget N\|all` | List paired devices / unpair one (disconnected right away) |
| `rt remote` | Status: on/off, address, connected devices, auto-off time |

**On the page**
- The list shows every session with what it's running (e.g. `claude`) and its folder. Tap one to attach,
  or **New session** to start a shell in your home folder.
- **Key bar**: `Esc`, `⏎`, arrows, `1` `2` `3` (Claude Code menus), `⇧Tab` (Claude's mode), `^C`, `Tab`,
  sticky `Ctrl`, `/`, `|`, `~`, `-`, `^D`, `^R`, `PgUp`/`PgDn`. Scroll the bar sideways for more.
- **Keyboard** button: opens the iPhone keyboard for direct typing, dictation included (rt sends only the
  changes, so dictation revising its own text doesn't duplicate words). Tapping the terminal doesn't open it,
  so reading and pressing keys never pops it up by accident.
- **Compose** button (pencil): a normal text box (autocorrect, dictation, paste). **Send** types the text then
  Enter, which is the comfortable way to write prompts to Claude.
- Swipe on the terminal to scroll back (in full-screen apps like vim, a swipe sends arrow keys).
- `⋯` menu: text size, forget this device.

**Screen size**: while the page is in front, the session uses the smallest screen (so the Mac window may
show a narrower session). When the phone locks or you switch app, the Mac gets its full size back. Closing the
Mac window of an idle shell still ends that session, even if a phone is watching it.

**Security (stage A, local)**: plain HTTP on your home Wi-Fi, **not encrypted**: don't use it on public
Wi-Fi. Only this Mac and devices on the same Wi-Fi/Ethernet subnet are served (not VPN/ZeroTier). Each device
pairs with a one-time code (5 wrong codes cancel it) and then holds a random 256-bit token. The page only
accepts its own host names (`*.local`, IP, `localhost`) and its own origin, so other websites and DNS-rebinding
tricks can't reach it. The server is a separate process (`rt remote serve`): the session daemon never touches
the network. While remote access is on, the Mac doesn't idle-sleep (`caffeinate -i`; closing the lid still
sleeps it). Encryption and access from anywhere come in M4.

## Claude Code: see and answer from the phone (M3)

```sh
rt claude install      # once: adds rt's hook to ~/.claude/settings.json (backup: settings.json.rt-backup)
```

Every Claude started afterwards inside an rt session reports what it's doing:

| State | Meaning | On the phone |
|---|---|---|
| **needs you** | Waiting for a permission, a question, or a plan approval | Amber card first in the list, banner + sound, `(1)` in the tab title |
| **working** | Busy with your request | Current action, e.g. `Bash: npm test`, `Edit: src/app.ts` |
| **done** | Finished its turn, waiting for your next prompt | Its last reply; banner + sound |
| **ready** | Started, nothing asked yet | |

- Tap the banner or the card: the session opens with an **approval bar** whose buttons are the options of
  Claude's own dialog (`1 · Yes`, `2 · Yes, and…`, `3 · No`, `Esc`), read from the screen.
- `rt ls` has a CLAUDE column (`NEEDS YOU 12s`, `working 2m`, `done 5m`); `rt status` says whether the hooks are installed.
- The list updates by itself within a second (the server pushes changes). Alerts only work while the page is
  open; lock-screen notifications come with HTTPS in M4.
- The hook (`rt hook`) prints nothing and always succeeds quickly; outside rt sessions or when rt isn't running
  it does nothing, so Claude behaves exactly as before. It sends rt only a summary (tool + file/command,
  prompt and reply snippets), never file contents or tool output, and nothing leaves the Mac except to your
  paired devices.
- Hooks don't report everything (answering **No** with Esc, an interrupted turn, Claude killed): a few seconds
  after the last event rt double-checks Claude's screen (its choice menu `❯ 1.`, its "esc to interrupt" status)
  and corrects the state.
- `rt claude uninstall` removes exactly what install added. Claude sessions started before `install`, or running
  under a daemon started before this version, don't report until restarted.

## Behaviour

- **Closing a window**: if the shell is idle at its prompt, the session ends (like a normal window). If a
  program is running (claude, vim, a build…), the session stays alive, *detached*; get it back with `rt attach`.
- **Re-attaching** redraws the current screen immediately (visible screen only; older history stays in the
  window that saw it).
- **Several screens on one session**: the session uses the smallest one in the foreground.
- **Never locked out**: if rt is disabled, missing or failing, `rt shell` starts a plain login shell instead.
- The daemon starts with the first rt window (or the first session started from the phone) and exits when
  no sessions are left.
- The daemon keeps each terminal at its size: macOS's bash 3.2 sometimes writes back a stale size right after
  a resize; rt notices within 0.3 s and restores it.
- **If your shell is macOS's old bash 3.2** (`/bin/bash`, `/bin/sh`): it can crash when the window is resized
  while it is busy (a bash bug: its resize handler isn't signal-safe; Terminal.app can trigger it too). rt
  resizes more often (a phone coming to the front or going to the background), so prefer zsh (the macOS default)
  or a recent bash. zsh, Claude Code and other programs aren't affected.

## Off switch / uninstall

- `rt remote off`: closes the network port. `rt disable`: new windows get plain shells right away.
- Uninstall: switch Terminal back to the **Basic** profile (or untick *Run command*), then `rm -rf ~/.rt`.

## Files

Everything lives in `~/.rt` (override with `RT_DIR`, which must stay short: Unix socket paths are limited to
~100 bytes): `bin/rt`, `enabled` (toggle), `daemon.sock` (private socket, `0600` in a `0700` folder),
`daemon.lock`, `daemon.log`, and for remote access `remote.lock`, `remote.state`, `remote.log`,
`remote.devices` (paired devices, `0600`), `remote.pair` (current code), `remote.until` (auto-off).

## Footprint (MacBook 12" 2017, macOS 11, release build)

| | Memory (RSS) |
|---|---|
| Daemon with 1 idle session | ~1 MB |
| 5 sessions, 5,000 lines of output each, 160×50 | ~2.4 MB |
| 20 sessions, same | ~7 MB |
| Remote server (only while on) | ~1 MB, one thread per connected page |

Binary: ~1.4 MB (the web page and xterm.js are built in). `rt hook` takes a few milliseconds per Claude event. Rust dependencies: `libc`, `vt100` (+ `vte`,
`memchr`, `arrayvec`, `itoa`, `unicode-width`), `qrcodegen`; front end: xterm.js 6.0.0 + fit addon, vendored in
`web/vendor/` (see its README). All security-reviewed on 2026-12-05.

## Development

- `RT_WEB_DIR=$PWD/web rt remote serve --port 7690` serves the page from disk (edit and reload, no rebuild).
- `cargo test` runs 38 tests (≈40 s; sessions use `/bin/dash`, see below): 19 unit tests (SHA-1/base64/WebSocket framing, JSON, host names, pairing
  codes, QR, hook summaries, choice-menu detection, settings install/uninstall), 9 end-to-end tests of the local
  core (real PTYs, resize, idle/busy window close, snapshots, lagging client), 4 of the Claude support (hook
  events → states, screen double-check, `rt hook` silent and harmless, `rt claude install/uninstall`), and 6 of
  remote access (on/off and port closed, the page and its headers, DNS rebinding refused, origin check, pairing
  incl. lockout, a phone-like client attaching, typing, resizing, background, `forget`, a session started from
  the phone, auto-off, Claude states pushed to the page).
- The tests run sessions with `/bin/dash`, not `/bin/sh` (bash 3.2 on macOS): bash crashed about once in 30 full
  runs when a test resized its window right after a command (crash reports in `~/Library/Logs/DiagnosticReports/`).
