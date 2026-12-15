# iOS app (iOS 12.2 and later): reference

`ios/` is a native wrapper around the rt page, built to run well on an iPhone 5s (A7, 1 GB RAM,
4" 320×568 screen, iOS 12.5) and on every later iPhone: a hand-written Xcode project, built by
`ios/build.sh`, ad-hoc signed, sideloaded. This file is the "why"; the app's sources carry no
comments, except `LEGACY(ios12)` markers.

Built with Xcode 13.2.1 (SDK 15.2), checked in the iOS 15.2 simulator on an iPhone SE (1st gen)
profile (the 5s screen), and used daily on an iPhone 5s (iOS 12.5.8).

## 1. What it is, and why a wrapper

The app is one `WKWebView` showing the page the Mac already serves (`rt remote on`), plus what a
browser tab can't do well on a 4" screen. The page stays the single client: no protocol, terminal
emulator or Claude logic is duplicated in the app, so every page feature reaches the app for free.
(A fully native client with SwiftTerm and APNs remains possible; SwiftTerm needs iOS 13.)

What the app adds over Safari / a home-screen web app:

| | Why it matters on the 5s |
|---|---|
| No browser chrome, no keyboard accessory bar ("‹ › Done") | 44 pt more terminal on a 568 pt screen |
| The web view shrinks above the keyboard | iOS 12 has no `visualViewport`: in Safari the page can't tell where the keyboard is |
| `confirm()`/`alert()` as native dialogs | WKWebView drops them otherwise (`confirm` returns false): Forget device, mode switch, no time limit |
| Reload when iOS kills the web process | on 1 GB the WebContent process is killed in the background; without this the screen stays white (a second kill within 10 s shows the error screen instead of looping) |
| QR pairing in the app, also from the page's "Pair this device" screen | the Camera app would open Safari, not the app |
| Notifications after leaving the app, while Claude works (up to ~3 min) | the page sleeps in the background; the app asks the Mac itself (§4) |
| Native error screen | "Could not reach 192.168.1.20:7681…" instead of a blank page |
| Page errors reported | errors before the page's `load` show a red banner (the first error, i.e. the cause, plus a count of the others) and go to the system log (`page error: …`) |

## 2. Lightweight: Objective-C, not Swift

Measured on a small Swift app: Xcode 13.2.1 embeds 20 Swift runtime dylibs even at a 12.2 floor
(a 66 MB IPA). Objective-C embeds nothing. Result, Release build:

| | |
|---|---|
| IPA | **64 KB** |
| `.app` | 236 KB (binary 164 KB, of which 31 KB machine code; rest is 16 KB page alignment + symbols) |
| Links | UIKit, WebKit, AVFoundation, Foundation, libobjc, libSystem: all in the OS shared cache |
| Third-party code | none |

`build.sh` asserts: arm64 only, minos 12.2, no `Frameworks/`, nothing linked outside
`/System/Library` and `/usr/lib`.

## 3. The page had to change for iOS 12, not just the app

iOS 12.2+ runs Safari 12.1's WebKit. As served before, the page was a **blank screen** there:

1. **xterm.js 6 is ES2021+** (optional chaining, `??`, `??=`, class static blocks): a parse error,
   so nothing runs. Fixed by `rt/web/vendor/downlevel.sh`: esbuild `--target=safari12` lowers the
   syntax of the vendored 6.0.0 (+ fit addon) into `vendor/safari12/`, which the server now serves to
   everyone. Same code, +1.6 % size (128 KB gzip vs 120). The originals stay next to it for review.
   esbuild was not downloaded: a 0.25.12 binary already on the machine was checked
   byte-identical to the registry tarball (sha256 `bd09e65a…`) before use.
2. **Runtime APIs** xterm.js and the page call that Safari 12.1 lacks: `rt/web/compat.js`, loaded
   first, feature-detected (no-op on modern browsers): `Element.replaceChildren` (xterm's DOM
   renderer redraws every row with it), `MediaQueryList.addEventListener`, `WeakRef` (strong-ref
   stand-in), `Promise.allSettled`, `String.matchAll`.
3. **Flexbox `gap`** (Safari 14.1): compat.js rebuilds the spacing with margins from the page's
   own rules (29 rules), in a sheet inserted *before* the page CSS so authored margins (e.g.
   `margin-left: auto`) still win.
4. **Pointer events** (iOS 13): the key bar, approval buttons, keyboard button, long presses and the
   audio unlock used `pointerdown`. `app.js` now has `onPress()`: pointer events when they exist, else
   a touchend that didn't move (keeps the row scrollable sideways; `preventDefault` there keeps the
   focus, so the keyboard stays up).
5. CSS: `inset` (Safari 14.1) replaced by top/right/bottom/left; `-webkit-sticky`;
   `-webkit-overflow-scrolling: touch` on the sideways button rows (no inertia without it on iOS 12).
6. Photos: before iOS 13.4 a canvas ignored EXIF rotation, so photos taken upright arrived sideways.
   `agent.js` reads the orientation tag and turns the canvas itself (only where the browser lacks
   `image-orientation`).
7. One `??` in app.js (a parse error on its own).
8. **Element ids shadowed by top-level names.** Old WebKit makes every element id a
   non-configurable property of `window`, so `const direct` next to `<textarea id="direct">` is a
   SyntaxError at script start ("Can't create duplicate variable that shadows a global property")
   and the whole of app.js never runs: the only visible symptom is a later script failing with
   `Can't find variable: $`. Modern browsers moved these to a prototype object, so nothing else
   catches it. Renamed `term` → `terminal`, `direct` → `directInput`, `toast` → `showToast`;
   the check now refuses a top-level name equal to an id or name in index.html.

**Guard:** `rt/web/safari12-check.mjs` parses every served script as ES2019 (what Safari 12.1
parses; it also rejects regex lookbehind), refuses top-level names equal to element ids, flags newer
APIs in the page's own code and CSS Safari 12 drops. `ios/build.sh` runs it before every build. Run it after any change under `rt/web/`:

```sh
ACORN=/path/to/acorn/dist/acorn.js node rt/web/safari12-check.mjs
```

(acorn 8.x is pure JS without dependencies; any copy already on the machine works.)

## 4. Native details worth knowing

- **ATS**: `NSAllowsArbitraryLoadsInWebContent` for the page, and `NSAllowsLocalNetworking` for
  the app's own requests (the alert poll, plain HTTP to the Mac on the LAN). Never add
  `NSAllowsArbitraryLoads` next to them: since iOS 10 the narrower keys make the broad one ignored
  anyway.
- **Addresses**: `192.168.1.20:7681`, `mac.local:7681`, `http://…`, or the pairing link itself
  (the QR code is all upper case: `HTTP://MAC.LOCAL:7681/P/CODE`). Scheme and host are lower-cased,
  port 7681 is added when missing, and only the origin is saved (`server` in user defaults). The
  pairing code is used once and never stored; the page keeps its token in localStorage (persistent
  `WKWebsiteDataStore.defaultDataStore`).
- **The Mac's other addresses** (for a VPN): a `.local` name only resolves on the
  home network, not through a VPN. After each authentication the page passes on the Mac's
  addresses from the server's `ready` message (`addrs`: its Bonjour name and each Wi-Fi/Ethernet
  IPv4, as `host:port`). The app keeps those that are `.local` names or private IPv4s (10/8,
  172.16/12, 192.168/16, 100.64/10; at most 8; `alternates` in user defaults). It never keeps an
  outside address, because it hands the token to them.
  - **Order tried** at launch and on Reload: the address that answered last (`working`), then the
    saved one, then the others. Each gets 6 s while others remain, and the last one 12 s.
  - **The token travels with it**: localStorage belongs to one origin, so the app keeps a copy of
    the device token (`token` in user defaults, the same protection as the page's own storage). A
    document-start script writes it into the page's storage under the Mac's other origins when it
    is missing there. Over a VPN the page at the Mac's IP (e.g. `192.168.1.20:7681`) is then
    already paired.
  - **Changing Mac** (a connect or QR to an address that isn't one of this Mac's) forgets the
    alternates, `working` and the token. An explicit connect tries that address only.
  - **WebKit gotcha**: the token script changes with the token and the addresses, so the user
    scripts are rebuilt (`removeAllUserScripts`, then new `WKUserScript`s from their source
    text). Re-adding the *same* `WKUserScript` objects after `removeAllUserScripts` leaves them
    inert: no `rtApp`, no bridge, not a single page message.
  - **Checked in the simulator**: pair through `my-mac.local:PORT`, then launch with
    `-server http://192.168.1.99:PORT/ -working "" -alternates '("http://<Mac IP>:PORT/")'`
    (launch arguments override user defaults). The unreachable address fails after 6 s, the IP
    loads, and the page there is authenticated with the handed-over token (no new pairing in
    `remote.log`).
- **Navigation**: only the saved origin (and `about:`/`blob:`/`data:`) loads inside the app; any
  other link opens in Safari. `window.open` (xterm's link handler) goes through a throwaway popup
  web view so the URL can be caught and handed to Safari.
- **Status codes**: an HTTP error on the page itself shows the native screen (421 = the Mac
  refused the host name: use its IP or `.local` name).
- **Keyboard**: the accessory bar is removed by giving WebKit's private `WKContent…` view a runtime
  subclass whose `inputAccessoryView` is nil (the approach Ionic/Cordova ship). If a future iOS
  renames the class, the bar simply comes back; nothing breaks. The frame is shrunk on
  `UIKeyboardWillChangeFrameNotification`. The page never scrolls as a whole (fixed layout), so the
  app pins the web view's `contentOffset` at zero (KVO): iOS 12 WebKit otherwise leaves the page
  scrolled up after the keyboard closes, with an empty band at the bottom.
- **Keyboard state for the page**: after each keyboard change (and on load) the app calls
  `window.rtKeyboard(true|false)`. The page's keyboard button then follows the real keyboard rather
  than the focus: on iOS 12 a field keeps the focus with the keyboard gone (app switch, native
  dialog, a `focus()` iOS refused), and a tap must then bring the keyboard back, not "close" it.
  In a browser `rtKeyboard` is never called and the focus decides, as before.
- **User agent**: `… Mobile/15E148 rtapp/1.0`; the page shows the device as "iPhone app".
- **Page ↔ app contract** (the app's sources carry no comments, so it is written here):
  - app → page: `window.rtApp = { scan, notify, files }` before the page's scripts (what the app can do;
    an older app has none, and the page then shows nothing app-specific); `window.rtKeyboard(bool)`;
    `window.rtOpen(session)` when a notification is tapped (sent after the page's `load`; the page
    opens that session's peek sheet once it has the session list).
  - page → app (`webkit.messageHandlers.rt`, `{kind, message}`): `load`, `error`, `console` (bridge.js);
    `auth` (the device token, after each authentication), `mute` (JSON list of `"id@created"`),
    `addrs` (JSON list of the Mac's `host:port` addresses), `scan` (open the QR scanner), `files` (the
    open session's `"id@created"`: open the file browser) from app.js.
    The app accepts `auth`, `mute`, `addrs`, `scan` and `files` only from the main frame of one of the Mac's
    origins (the saved one, the one loaded, or a kept alternate), never logs the token, and forgets
    it when you change Mac.
- **Notifications**: the Mac decides what is worth an alert (`rt/src/alerts.rs`: needs you, error,
  done after a turn of 30 s or more, nothing while someone types on the Mac) and pushes it to the
  page, which shows its banner. In the background the page is suspended, so `AlertWatcher` asks
  for a background task (iOS 12 grants about 3 minutes, iOS 13+ 30 s) and long-polls
  `GET /alerts/N` (`Authorization: Bearer <token>`): `{"next","working","alerts"}`, answered as soon
  as something changes after N (an alert, or a session starting or stopping work) or within 25 s.
  It only stays awake while Claude works in a session that isn't muted: 10 s at first (a prompt
  just sent takes a moment to show as working), then it ends the task as soon as `working` has no
  unmuted session left, once its notifications are handed to iOS. A background task keeps the
  phone from sleeping, even locked: listening the full 3 min after every exit put rt first in
  Settings › Battery's background activity (§8). Each
  alert becomes a local notification (one per session, a newer one replaces it), unless that
  session is muted in the page (`⋯` › Notifications, stored per device). Back in the foreground the
  poll stops and delivered notifications are cleared: the page shows the state. Permission is
  asked right after the first authentication. Why not APNs: real push (phone locked for long,
  app closed, away from home) needs an App ID with push, an APNs key on the Mac and a test that
  push works for an AppSync-installed app; set aside in favour of this.
- **Files** (`FilesViewController.m`): the page's `⋯` › **Files…** (shown only when
  `rtApp.files`) sends `files`; the app opens its own browser, full screen, and asks the Mac itself
  with the device token, on the origin the page is loaded from: `GET /files/ID@CREATED/PATH` (JSON
  `{path, total, entries: [{name, dir, size, mtime}]}`) and `GET /file/ID@CREATED/PATH` (the bytes).
  PATH is relative to the session's folder (the Mac decides which: `rt/src/files.rs`) and
  percent-encoded; errors come back as one sentence, shown as is. One table per folder in a
  navigation controller; Name/Recent and Show/Hide hidden in the toolbar (`filesRecent`,
  `filesHidden` in user defaults). A tap downloads to `tmp/rt-files/<uuid>/<name>` (progress bar
  under the navigation bar; a file over 100 MB asks first), then: UTF-8 text up to 1 MB in a
  Menlo text view (code reads better monospaced, and QuickLook can't be counted on for extensions
  iOS doesn't know, like `.rs` or `.toml`), else QuickLook if it can, else the share sheet. Swipe left: share sheet directly. Leaving a folder cancels its download;
  Done deletes `tmp/rt-files`. Why native: WKWebView can't download on iOS 12 (WKDownload is iOS
  14.5), and a file opened in the page's own web view would replace the page. Checked in the
  simulator with a scratch copy of the app that tapped by itself: listing,
  sorting, hidden files, the text viewer, QuickLook on a PNG, the share sheet.
- **Menu**: a three-finger long press: Reload, Scan a pairing QR code, Change Mac.
- **Entitlements** (`RemoteTerm.entitlements`, device builds only): `application-identifier` and
  `get-task-allow`. The latter lets Safari's Web Inspector (Develop menu) attach to the page on the
  5s, which is the way to debug iOS 12-only page problems. Simulator builds are signed without
  entitlements: simulator apps run on the Mac's kernel, where `application-identifier` is restricted
  and launchd refuses to spawn them (error 153).
- **Privacy strings**: camera (QR scan, and "Take Photo" from the page's photo picker, which
  crashes the app without it), photo library, local network (iOS 14+). `PrivacyInfo.xcprivacy`
  declares `UserDefaults` (CA92.1) for a future TestFlight build.
- **Launch screen**: literal `#0f1115`, the page's background, so there is no white flash. Without
  a launch storyboard the 5s would run the app letterboxed in a 320×480 window.

## 5. Build

Needs Xcode 13 (the last one that builds an arm64-only app for iOS 12), on this Mac or on another
Mac reachable over ssh.

```sh
cd ios
./build.sh                                   # page check + Debug build -> ~/Desktop/RemoteTerm.ipa
CONFIGURATION=Release ./build.sh             # what goes on the phone
SDK=iphonesimulator ARCHS=x86_64 ./build.sh  # simulator build (Intel Mac) -> ~/Desktop/RemoteTerm-simulator.ipa
```

Settings, in the environment or in `ios/.env.local` (gitignored, keep it `chmod 600`):

| Variable | |
|---|---|
| `ACORN` | Path to an acorn 8.x `dist/acorn.js`, for the iOS 12 page check (or `PAGE_CHECK=0`) |
| `BUILD_HOST` | `user@host` of a Mac with Xcode 13: the sources are rsynced to `~/Documents/RemoteTerm` there, built, and the IPA copied back. Empty: build on this Mac |
| `BUILD_PASS` | That Mac's ssh password, only if it doesn't take your ssh key (needs `sshpass`) |

## 6. Install

The IPA is ad-hoc signed, so it installs as is only on a jailbroken device with AppSync Unified:
open it in Filza, or over USB with `ideviceinstaller -i ~/Desktop/RemoteTerm.ipa`. On a stock
device, open `ios/RemoteTerm/RemoteTerm.xcodeproj` in Xcode instead, set your own team and a bundle
identifier of yours under *Signing & Capabilities*, and run it on the phone.

**The Mac must serve the new page first**: the app shows whatever page the Mac serves. After
`cargo build --release` in `rt/`: `rt install`, then `rt remote off && rt remote on`. An older
server still serves the ES2021 xterm.js, and the app shows the red "page failed to start" banner.

## 7. Migration (`LEGACY(ios12)`)

`grep -rn "LEGACY(ios12)" ios rt/web rt/src` is the whole surface: pre-UIScene app delegate,
`UIActivityIndicatorViewStyleWhite`, the keyboard-driven frame shrink (the page can follow
`visualViewport` from iOS 13), `compat.js`, the pointer-event fallback, the EXIF turn, and the
Safari 12 xterm build. Once iOS 12 support is dropped: delete those and serve `vendor/xterm.js` again.

Not legacy, keep: Objective-C (no runtime to embed on any Xcode), the native dialogs, the
web-process reload, the accessory bar removal, the error screen, QR pairing, background alerts.

## 8. Performance

Measured in Chromium with the CPU slowed 4× (roughly an A7) at 320×568, on real Claude transcripts;
orders of magnitude, not 5s numbers.

| What | Measured | Outcome |
|---|---|---|
| Page start | ~0.5 s to the session list; xterm.js is 78% of the JavaScript (488 KB upstream, +1.6% for the Safari 12 build) | Fine. Loading xterm only when a terminal opens is possible if launching feels slow on the 5s. |
| Page files on every load | 630 KB re-downloaded each launch and after each web-process kill: `no-cache` without a validator | **Fixed**: ETag + 304, ~2.4 KB on a reload (a new rt changes the tags, so nothing stale is kept) |
| Agent tab update while Claude works | 20–100 ms per update, the whole timeline rebuilt (70–150 items) | **Fixed**: unchanged rows are kept (signature = the item's JSON); 1–4 ms per update, same DOM as a full rebuild |
| Terminal showing a working Claude | ~10% of the main thread (status line redrawn ~10×/s, 18 layouts/s) | Known; the Agent tab detaches the terminal, so it costs nothing there |
| Terminal throughput | 30,000 lines in < 1 s | Fine |
| Idle page | 0.7% (two 5 s timers) | Fine |
| Memory | ~7 MB JS heap, ~800 nodes, 5000-line scrollback | Fine for 1 GB |
| Mac side | 0.05 s CPU (daemon) and 0.01 s (server) per 20 s, ~2 MB each | Negligible |
| Background listening for alerts | on the 5s, rt was first in Settings › Battery's background activity: 3 min awake after every exit (25 exits in a day: up to 75 min, more than its time on screen) | **Fixed**: only while Claude works in an unmuted session, 10 s otherwise (simulator: task ended 10.2 s after leaving with nothing working; with Claude working, still listening after 20 s, then ended 18 ms after the "done" notification was handed to iOS) |

## 9. Verified, and what is left for the device

Verified:
- Build: zero warnings with `CLANG_WARN_UNGUARDED_AVAILABILITY = YES_AGGRESSIVE`, so the compiler
  checked that no API newer than iOS 12.2 is called unguarded; arm64, minos 12.2, no Frameworks/,
  64 KB IPA (Release).
- Simulator (iOS 15.2, iPhone SE 1st gen = 320×568): first-run screen, pairing with the upper-case
  QR link, session list under the status bar, error screen for an unreachable Mac, saved pairing
  after relaunch, page bridge reporting `load` and no error.
- Page in Chromium at 320×568 with touch and the iOS 12-missing APIs deleted (`PointerEvent`,
  `replaceChildren`, `WeakRef`, `visualViewport`, `allSettled`, `matchAll`): polyfills used,
  pairing, terminal rendering, typing, key bar by touch with the focus kept, no errors. Same flow
  with the modern APIs. Flex-gap rules and the EXIF parser checked separately.
- `cargo test`: the server test checks that `/xterm.js` is the Safari 12 build.
- Notifications and menus: alert rules unit-tested (first list, done threshold, Mac
  presence, reused session numbers) and end to end (WebSocket `alert` + `GET /alerts/N` long poll,
  401 without a paired token). Page at 320×568 without the iOS 12-missing APIs: scan
  button in the app's pairing screen, `⋯` menu per screen, banner from a server alert, muted session
  stays silent, `rtOpen`. Simulator (iOS 15.2): the permission prompt right after pairing; in the
  background the app received the alert 4 s after the hook and the background task ended cleanly
  at expiry; the page resumed on return. Not seen yet: a notification actually displayed (the
  simulator prompt was not answered) and the 3-minute window on iOS 12.

Only a real iOS 12 device shows (Xcode 13 has no iOS 12 simulator runtime):
real Safari 12.1 parsing/rendering, keyboard show/hide and the frame shrink, accessory bar removal,
`focus()` from a touchend raising the keyboard, QR scanning, EXIF on a real camera photo, DOM
renderer speed on the A7, the page's `visibilitychange` when the app goes to the background.
If something fails there, the red banner or `idevicesyslog | grep "page "` shows the page error,
and Safari's Web Inspector can attach (get-task-allow).
