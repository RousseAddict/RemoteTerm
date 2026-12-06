# rt — local core (M1)

A small background daemon owns your shell sessions. Terminal windows are just screens attached
to it, so sessions survive closing a window, and (from M2) a phone or a browser can attach too.
There is no tmux-style UI: one window = one session, and scrolling, selection and tabs stay Terminal.app's.

## Install

```sh
cd rt
cargo build --release
./target/release/rt install        # copies the binary to ~/.rt/bin/rt (nothing else changes)
~/.rt/bin/rt enable                # local toggle on (only matters once a profile runs `rt shell`)
```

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
| `rt ls` | List sessions (id, name, attached windows or "detached", size, running program, age, folder) |
| `rt attach [ID\|NAME]` | Re-attach a session in this window (default: the most recent detached one) |
| `rt new [-n NAME]` | Start a named session in the current terminal |
| `rt kill ID\|NAME` | End a session |
| `rt screen ID\|NAME` | Print a session's visible screen as plain text |
| `rt send ID\|NAME TEXT` | Type into a session (`\r` Enter, `\e` Esc, `\t`, `\n`, `\xNN`) |
| `rt status` | Local toggle, daemon, sessions, remote access |
| `rt enable` / `rt disable` | New windows inside rt / plain shells (existing sessions keep running) |

Inside a session, `$RT_SESSION` holds its id (Claude Code hooks will use it in M3).

## Behaviour

- **Closing a window**: if the shell is idle at its prompt, the session ends (like a normal window). If a
  program is running (claude, vim, a build…), the session stays alive, *detached*; get it back with `rt attach`.
- **Re-attaching** redraws the current screen immediately (visible screen only; older history stays in the
  window that saw it).
- **Several windows on one session**: the session uses the smallest window's size.
- **Never locked out**: if rt is disabled, missing or failing, `rt shell` starts a plain login shell instead.
- The daemon starts with the first rt window and exits when no sessions are left.

## Off switch / uninstall

- `rt disable`: new windows get plain shells right away.
- Uninstall: switch Terminal back to the **Basic** profile (or untick *Run command*), then `rm -rf ~/.rt`.

## Files

Everything lives in `~/.rt` (override with `RT_DIR`): `bin/rt`, `enabled` (toggle), `daemon.sock`
(private socket, `0600` in a `0700` folder), `daemon.lock`, `daemon.log` (troubleshooting).

## Footprint (MacBook 12" 2017, macOS 11, release build)

| | Memory (RSS) |
|---|---|
| Daemon with 1 idle session | ~1 MB |
| 5 sessions, 5,000 lines of output each, 160×50 | ~2.4 MB |
| 20 sessions, same | ~7 MB |

Binary: ~600 KB. Dependencies: `libc`, `vt100` (+ `vte`, `memchr`, `arrayvec`, `itoa`, `unicode-width`),
security-reviewed on 2026-12-05.

## Tests

`cargo test` runs 8 end-to-end tests against the real binary in a temporary `RT_DIR`/`HOME` with `/bin/sh`:
session in a real PTY (resize, exit code), disabled → plain shell, no nesting, snapshot for a second client,
smallest-screen policy (incl. a phone-sized client rotating and leaving), idle window close ends the session,
busy window close keeps it detached and re-attachable, lagging client resynced by snapshot.
