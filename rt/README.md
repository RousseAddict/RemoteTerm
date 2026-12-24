# rt — reference

A small background daemon owns your shell sessions. Terminal windows are just screens attached
to it, so sessions survive closing a window, and a phone or a browser on the same Wi-Fi can attach
too. There is no tmux-style UI: one window = one session, and scrolling, selection and tabs stay
Terminal.app's.

## Install

```sh
cd rt
cargo build --release
./target/release/rt install        # copies the binary to ~/.rt/bin/rt (nothing else changes)
ln -s ~/.rt/bin/rt /usr/local/bin/rt   # optional: type `rt` anywhere (follows future installs)
rt enable                          # local toggle on (only matters once a profile runs `rt shell`)
```

Upgrading from an older `rt` whose daemon is still running: a new protocol version is refused by the old
daemon, and new windows fall back to a plain shell (with a message) until it exits. Close the rt windows
(or end their sessions with `rt kill`), and the next window starts the new daemon.

## Try it safely in Terminal.app (separate profile)

1. Terminal > Settings > Profiles > select **Basic** > ⚙︎ (bottom) > **Duplicate Profile**, name it **Basic (rt)**.
2. In **Basic (rt)** > **Shell** tab:
   - *Startup* > tick **Run command**: `/Users/<you>/.rt/bin/rt shell` (`rt enable` prints the exact path), and **untick "Run inside shell"**.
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

While it's on, `rt remote on --for 1h` or `rt remote on --no-limit` only changes the time limit (devices stay
connected). `rt remote on` and `rt remote status` say when it ends, with the day when it isn't today (`--for 250h`:
*until Mon Jan 4 02:51*). From the phone: the `⋯` menu shows when it ends and the time left (*10 d 10 h left*), with
**+1 h** and **No limit** (or **Turn off in 1 h** when there is no limit), and a banner offers the same buttons once
less than 10 minutes are left. When the time is up, the page says so.

It prints the address (`http://<your-mac>.local:7681`) and a **QR code** (about 30 lines tall: make the window
tall enough to show all of it). The first time, scan it with the
iPhone's Camera app: Safari opens the page and the phone is paired (the code works once, for 10 minutes).
From then on, just open the address (bookmark it, or *Share > Add to Home Screen*). No QR handy?
`rt remote pair` shows a new code you can type on the page.

| Command | What it does |
|---|---|
| `rt remote on [--for 30m\|2h\|1h30m \| --no-limit]` | Start the server (Wi-Fi only) and show a pairing QR code; if it's already on, only change the time limit |
| `rt remote off` | Close the port and disconnect every device. Sessions keep running |
| `rt remote pair` | New one-time pairing code + QR code |
| `rt remote devices` / `rt remote forget N\|all` | List paired devices / unpair one (disconnected right away) |
| `rt remote` | Status: on/off, address, connected devices, auto-off time |

**On the page**
- The list shows every session with what it's running (e.g. `claude`) and its folder. Tap one to attach
  (a Claude session opens on its **Agent** tab, see below), or **New session** to start a shell in your home folder.
- **Key bar**: `Esc`, `⏎`, arrows, `1` `2` `3` (Claude Code menus), `⇧Tab` (Claude's mode), `^C`, `Tab`,
  sticky `Ctrl`, `/`, `|`, `~`, `-`, `^D`, `^R`, `PgUp`/`PgDn`. Scroll the bar sideways for more.
- **Keyboard** button: opens the iPhone keyboard for direct typing, dictation included (rt sends only the
  changes, so dictation revising its own text doesn't duplicate words). Tapping the terminal doesn't open it,
  so reading and pressing keys never pops it up by accident.
- **Compose** button (pencil): a normal text box (autocorrect, dictation, paste). **Send** types the text then
  Enter, which is the comfortable way to write prompts to Claude.
- Swipe on the terminal to scroll back (in full-screen apps like vim, a swipe sends arrow keys).
- `⋯` menu, depending on the screen: on the sessions list, the remote access time limit (+1 h, no limit),
  **Reorder sessions** (below) and forget this device; with a terminal, the text size; in a Claude session, its notifications (on/off); in
  any session, **Files…** (iPhone app only, below) and **End this session…** (asks first; ends that session
  only, like `rt kill`).

**Over a VPN** (e.g. OpenVPN to your router, with a route to this Mac): use the Mac's IP address
(`rt remote on` prints it), not `<mac>.local`. Bonjour names only resolve on the home network. The
iPhone app learns the Mac's addresses when it connects at home and tries the IP by itself when the
`.local` name doesn't answer. Reserve the Mac's IP in your router so it doesn't change.

**Screen size**: while the page is in front, the session uses the smallest screen (so the Mac window may
show a narrower session). When the phone locks or you switch app, the Mac gets its full size back. Closing the
Mac window of an idle shell still ends that session, even if a phone is watching it.

**Security (stage A, local)**: plain HTTP on your home Wi-Fi, **not encrypted**: don't use it on public
Wi-Fi. Only this Mac and devices on the same Wi-Fi/Ethernet subnet are served (not VPN/ZeroTier). Each device
pairs with a one-time code (5 wrong codes cancel it) and then holds a random 256-bit token. The page only
accepts its own host names (`*.local`, IP, `localhost`) and its own origin, so other websites and DNS-rebinding
tricks can't reach it. The server is a separate process (`rt remote serve`): the session daemon never touches
the network. While remote access is on, the Mac doesn't idle-sleep (`caffeinate -i`; closing the lid still
sleeps it). There is no encryption and no access from outside your network.

**iPhone app** (also for an iPhone 5s on iOS 12): `ios/` wraps this page in a small native app (no browser
bars, keyboard-aware layout, QR pairing from its own camera, native dialogs, notifications for a while after
you leave it, and a native file browser). Build and install: `docs/IOS-APP.md`. The page itself
runs on iOS 12.2+ (Safari 12.1) too: keep it that way with `web/safari12-check.mjs` (below).

**Files of a session** (iPhone app, `⋯` › **Files…**): browse the session's folder and get a file onto the
phone: text and code open in a viewer, images/PDF/video in QuickLook, anything else in the share sheet (**Save to
Files**, AirDrop, Mail…); swipe left on a file to share it directly. The folder is where the session's shell is
now (it follows `cd`), else Claude's folder, else where the session started. Nothing outside it is listed or sent
(`..` is refused, links leading out are left out), and pipes or devices are never opened. Read only: nothing on
the Mac changes. Each download is logged in `audit.log`. The app asks the Mac directly with its device token
(`GET /files/ID@CREATED/PATH`, `GET /file/…`): sessions of a daemon started before this version only know Claude's
folder or the starting one, until the daemon restarts.

## Claude Code: see and answer from the phone

```sh
rt claude install      # once: adds rt's hook to ~/.claude/settings.json (your original kept as settings.json.rt-backup)
                       # and the rule Read(~/.rt/uploads/**) so Claude can open the photos you send (see below)
```

Every Claude started afterwards inside an rt session reports what it's doing:

| State | Meaning | On the phone |
|---|---|---|
| **needs you** | Waiting for a permission, a question, or a plan approval | Amber card first in the list, banner + sound, `(1)` in the tab title |
| **working** | Busy with your request | Current action, e.g. `Bash: npm test`, `Edit: src/app.ts` |
| **done** | Finished its turn, waiting for your next prompt | Its last reply; banner + sound |
| **ready** | Started, nothing asked yet | |

- **Agents home**: Claude sessions sorted by attention (needs you → errors → new results → working → ready), each
  with its typed state (*permission*, *question*, *plan to approve*, *error*), one line saying exactly what it does
  or asks, and "quiet 2m" when a working Claude has printed nothing for a while. Plain terminals are listed after.
- **Your own order**: `⋯` › **Reorder sessions**, then drag a card by its ≡ grip (Claude sessions and terminals
  each stay in their group); **Done** to finish. The order is kept on the Mac, so every device shows it, and
  it no longer moves with the states (the badge and the summary still say who needs you). Sessions started
  later go after the arranged ones; **By status** in the same bar goes back to the order by attention.
- **Tap an agent → peek sheet**, to act without opening its terminal: the full request (the exact command, the
  file and a mini diff, the question or the plan), Claude's own options as buttons (`1 · Yes`, `2 · Yes, and…`,
  `3 · No`, `Esc`), a reply box with quick replies (your own too: type, then ＋), **Stop** (Esc) and the
  permission mode (tap to cycle, like Shift+Tab). "✓ Claude received it" confirms a message arrived.
  *Open ›* goes to its Agent tab; long-press an agent for the full terminal, which has the same answer bar.
- **Tap an agent that isn't waiting → its Agent tab**: Claude's conversation, read from its transcript
  (`~/.claude/projects/…/<session>.jsonl`): your prompts, Claude's replies (light formatting: headings, lists,
  code), one row per step (`Edit calc.py +1 −1 ✓`, `Bash npm test ✓`, runs of reads folded into "Read 3 files",
  ⊘ for a step you refused or stopped, the answer to a question, a sub-agent's result), slash commands, turn
  lengths and Claude Code's own recap when you come back. **Tap a step** for its details: the command and its
  output, the edit's diff, the question and its answer (fetched on tap, capped, never stored on the phone).
  What Claude is doing right now and the question it waits on (with its options) sit at the bottom; under it,
  one row: **＋**, the reply box and **↑** (send), which becomes **■** (Stop, i.e. Esc) while Claude works and the
  box is empty (it stays ↑ for 2 s after a send, so a double tap can't stop Claude). **＋** opens the rest: slash
  commands, photo, the permission mode (Shift+Tab) and the quick replies (your own too: type, then ＋). New steps appear within a second; *Load
  earlier* reads further back (the tab starts with the last 1 MB of the conversation). After `/clear` it follows
  the new conversation. **History** lists the project's other conversations (Claude Code's titles, newest
  first) and opens one read-only; *Back to the current conversation* returns. Alerts for the live session keep
  coming while you read an old one.
- **＋ › Commands and skills** in the Agent tab (or typing `/` first in the reply box) opens the slash-command picker: Claude
  Code's useful built-ins (`/compact`, `/clear`, `/init`, `/context`, `/usage`, `/model`, `/resume`, `/rewind`,
  `/status`, `/export`, `/permissions`) and the skills this Claude offers (read from the list Claude Code records
  at the start of each conversation, names as you'd type them, e.g. `plugin-dev:create-plugin`), searchable.
  Typing `/` moves the typing into the search (Return takes the first match, ✕ goes back to the reply box).
  Skills and `/compact` go into the reply box so you can add instructions; `/clear` asks first; commands that
  open a dialog in Claude Code (`/model`, `/context`…) are sent and the Terminal tab opens to answer it.
- **＋ › Photo for Claude** in the Agent tab: take a photo or pick one (a screenshot of a bug, a sketch,
  a whiteboard). The page shrinks it to a JPEG of at most 2000 px, the Mac saves it in `~/.rt/uploads/`
  (readable only by you, deleted after 7 days), and the reply box gets "Look at ~/.rt/uploads/….jpg: " for your
  question; Claude opens it with its Read tool. `rt claude install` adds one narrow rule,
  `Read(~/.rt/uploads/**)` (removed by `rt claude uninstall`), so Claude doesn't ask before each photo. Only
  JPEG/PNG/GIF/WebP up to 8 MB are accepted (checked on the Mac), from paired devices only.
- **Agent | Terminal** tabs switch between the two. On a phone the terminal is attached only while its tab is
  shown, so reading the Agent tab never shrinks the Mac window. On a wide screen (iPad, a computer's browser,
  900 px and more) both are shown side by side.
- Answers are guarded: the server reads Claude's menu from the screen and types your choice only if that same
  menu is still showing (a late tap never answers a newer question). Commands that delete or overwrite (`rm -rf`,
  force-push, `curl | sh`…) need a second tap.
- A question (AskUserQuestion) shows its options with their descriptions: a tap picks one (or ticks several, for
  a multi-select question), **Send** answers, in the card or the reply box's send button. Words typed in the reply
  box answer as *My own answer* (Claude's "Type something"). For a multi-select question the server ticks and
  unticks to match, writes your words, then moves Claude's cursor to **Submit** and presses Enter. Several
  questions come one after the other, then Claude's review (*Submit answers* / *Cancel*) with what you picked.
- Alerts skip the agent you're looking at, and stay quiet while you're typing on the Mac (last minute). "Done"
  only pings for turns longer than 30 s. The Mac decides (`src/alerts.rs`), the same way for every device.
  **Notifications** in a session's `⋯` menu turns them off for that session (on this device).
- Everything a device does (answers, messages, stops, mode changes, photos sent, sessions ended, files downloaded) is logged in `~/.rt/audit.log`.
- `rt ls` has a CLAUDE column (`NEEDS YOU 12s`, `working 2m`, `done 5m`); `rt status` says whether the hooks are installed.
- The list updates by itself within a second (the server pushes changes). Alerts only work while the page is
  open. The iPhone app also notifies while it is in the background, as long as Claude works in a session you
  didn't mute and iOS lets it run (about 3 minutes on iOS 12, 30 s on newer iOS): it asks the Mac itself
  (`GET /alerts/N` with its device token), and goes to sleep after 10 s when nothing is working. Real
  lock-screen push would need APNs.
- The hook (`rt hook`) prints nothing and always succeeds quickly; outside rt sessions or when rt isn't running
  it does nothing, so Claude behaves exactly as before. It sends rt a summary (tool + file/command, prompt and
  reply snippets) and, **only while Claude waits for you**, the full pending request (the command, or the edit's
  text, long strings capped) so you can see what you approve. Never tool output. Nothing leaves the Mac except
  to your paired devices, and the request is dropped as soon as it's answered. The Agent tab reads the
  transcript in the remote server process (never the daemon), only files under `~/.claude/projects` (or
  `$CLAUDE_CONFIG_DIR`); step outputs and file text reach your paired devices only when you tap a step.
- Hooks don't report everything (answering **No** with Esc, an interrupted turn, Claude killed): a few seconds
  after the last event rt double-checks Claude's screen (its choice menu `❯ 1.` or a question's `❯ Submit`, its "esc to interrupt" status
  or its spinner line, which still shows when a phone-sized screen cuts that status) and corrects the state.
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
`remote.devices` (paired devices, `0600`), `remote.pair` (current code), `remote.until` (auto-off), `remote.order`
(the session order arranged on a device),
`audit.log` (what devices did), `uploads/` (photos sent from a phone for Claude, `0600` files in a `0700`
folder, deleted after 7 days).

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
- The page must keep running on iOS 12 (the iPhone 5s app): after editing `web/`, run
  `ACORN=…/acorn/dist/acorn.js node web/safari12-check.mjs` (ES2019 syntax only, no newer APIs in the page's own
  code, no CSS Safari 12 drops). `web/compat.js` holds the polyfills; xterm.js is served from
  `web/vendor/safari12/` (`web/vendor/downlevel.sh`). Details: `docs/IOS-APP.md`.
- `cargo test` runs 80 tests (≈40 s; sessions use `/bin/dash`, see below): 47 unit tests (SHA-1/base64 both ways/WebSocket framing, JSON, host names, pairing
  codes, QR, hook summaries, choice-menu (incl. Claude's question dialogs) and busy detection, settings install/uninstall incl. the photo rule, the transcript reader on
  real recorded transcripts in `tests/fixtures/`, and the file browser's folder, paths and listings), 11 end-to-end tests of the local
  core (real PTYs, resize, idle/busy window close, snapshots, lagging client, `rt ls | head` ends quietly, Claude
  Code's session markers not inherited), 6 of the Claude support (hook
  events → states, screen double-check incl. a phone-sized screen, `rt hook` silent and harmless, `rt claude install/uninstall`), and 16 of
  remote access (on/off and port closed, the page and its headers, DNS rebinding refused, origin check, pairing
  incl. lockout, a phone-like client attaching, typing, resizing, background, `forget`, a session started from
  the phone, auto-off, changing the time limit from the phone and the Mac, Claude states pushed to the page,
  answering and talking to Claude from the page, the Agent tab following a transcript: pushes, step details,
  `/clear`, past conversations, load earlier, paths outside Claude's folder refused, the skills for the
  slash-command picker, photos: big ones from paired devices, private files, non-images refused, a week-old
  photo deleted, no big messages before pairing, the app's file browser: the shell's folder after `cd`, downloads whole,
  nothing outside the folder, the session order shared by devices).
- `RT_TRANSCRIPT=~/.claude/projects/<folder>/<id>.jsonl cargo test --release -- --ignored --nocapture real_transcript`
  reads a real transcript and prints how it went (speed, item kinds).
- The tests run sessions with `/bin/dash`, not `/bin/sh` (bash 3.2 on macOS): bash crashed about once in 30 full
  runs when a test resized its window right after a command (crash reports in `~/Library/Logs/DiagnosticReports/`).
