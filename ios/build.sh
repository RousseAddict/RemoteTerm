#!/bin/bash
# build.sh — Build + IPA pipeline for the rt iOS app (RemoteTerm), iOS 12.2 and later.
#
# xcodebuild unsigned, ad-hoc codesign, zip Payload; on this Mac or on another Mac over
# ssh (BUILD_HOST), plus two checks:
#   - before building: the page the app shows (rt/web, served by the Mac) must still
#     parse and run on iOS 12's WebKit (rt/web/safari12-check.mjs). The app is only
#     a window onto that page: if the page breaks on iOS 12, the app is a blank screen.
#   - after building: arm64 only, minos 12.2, and NO Frameworks/ (the app is
#     Objective-C, so nothing gets embedded: the IPA stays around 100 KB).
#
# Default target: iOS 12.2 minimum, arm64 only (iOS 11 dropped 32-bit, so every
# iOS 12 device is arm64). 12.2 rather than 12.0 is the Swift ABI floor, should
# Swift ever come in; it costs nothing on an iPhone 5s (iOS 12.5).
#
# Needs Xcode 13 (the last one that targets iOS 12 with arm64 only). Building on
# another Mac: set BUILD_HOST=user@host; this repo stays the source of truth and the
# build Mac's copy is re-synced on every run. Never edit there.
#
# Settings come from the environment or from ios/.env.local (gitignored, chmod 600,
# sourced automatically): BUILD_HOST, BUILD_PASS (ssh password, only if the build
# Mac doesn't take your ssh key), ACORN (path to an acorn 8.x dist/acorn.js for the
# page check).
#
# Usage:
#   ./build.sh                                  # check page, build (on BUILD_HOST if set)
#   CONFIGURATION=Release ./build.sh            # release build
#   SYNC=0 ./build.sh                           # build what is already on BUILD_HOST
#   PAGE_CHECK=0 ./build.sh                     # skip the iOS 12 page check
#   SDK=iphonesimulator ARCHS=x86_64 ./build.sh # simulator build (Intel build Mac)
#   BUILD_HOST= ./build.sh                      # build on this machine, even if
#                                               # .env.local names a build Mac

set -e

# ── Configuration (override via env) ─────────────────────────────────────────
PROJECT_NAME="${PROJECT_NAME:-RemoteTerm}"
SCHEME="${SCHEME:-$PROJECT_NAME}"
CONFIGURATION="${CONFIGURATION:-Debug}"
DEPLOYMENT_TARGET="${DEPLOYMENT_TARGET:-12.2}"
ARCHS="${ARCHS:-arm64}"
SDK="${SDK:-iphoneos}"
SIGN_IDENTITY="${SIGN_IDENTITY:--}"        # "-" = ad-hoc
DEVELOPER_DIR="${DEVELOPER_DIR:-}"         # empty = whatever xcode-select points at
REMOTE_BASE="${REMOTE_BASE:-}"             # empty = $HOME/Documents/$PROJECT_NAME
if [ "$SDK" = iphonesimulator ]; then          # never where the phone's IPA goes
  OUTPUT_IPA="${OUTPUT_IPA:-$HOME/Desktop/$PROJECT_NAME-simulator.ipa}"
else
  OUTPUT_IPA="${OUTPUT_IPA:-$HOME/Desktop/$PROJECT_NAME.ipa}"
fi
SYNC="${SYNC:-1}"                          # 0 = skip the rsync, build BUILD_HOST's copy as-is
PAGE_CHECK="${PAGE_CHECK:-1}"              # 0 = skip the iOS 12 check of rt/web
HERE="$(cd "$(dirname "$0")" && pwd)"
LOCAL_PROJECT_DIR="${LOCAL_PROJECT_DIR:-$HERE/$PROJECT_NAME}"

# BUILD_HOST set in the environment, even to the empty string (= build on this
# machine), wins over ios/.env.local.
[ "${BUILD_HOST+set}" = set ] && HOST_FROM_ENV="$BUILD_HOST"
ENV_LOCAL="$HERE/.env.local"
# shellcheck source=/dev/null
[ -f "$ENV_LOCAL" ] && . "$ENV_LOCAL"
[ -n "${HOST_FROM_ENV+set}" ] && BUILD_HOST="$HOST_FROM_ENV"
BUILD_HOST="${BUILD_HOST:-}"

SSH_OPTS="-o StrictHostKeyChecking=accept-new -o ConnectTimeout=10"
if [ -n "$BUILD_HOST" ] && [ -n "${BUILD_PASS:-}" ]; then
  # Password login through sshpass, which reads SSHPASS from the environment. Using
  # -p instead would put the password in the process arguments, where any local
  # process can read it via ps. The env-var name must be ATTACHED (-eSSHPASS): with
  # a space, sshpass 1.10 swallows the following argument ("ssh").
  export SSHPASS="$BUILD_PASS"
  SSH="sshpass -eSSHPASS ssh"
  SCP="sshpass -eSSHPASS scp"
  SSH_OPTS="$SSH_OPTS -o IdentitiesOnly=yes -o PubkeyAuthentication=no"
else
  SSH="ssh"
  SCP="scp"
fi

# ── Page check (local) ───────────────────────────────────────────────────────
if [ "$PAGE_CHECK" = 1 ]; then
  if [ -z "${ACORN:-}" ]; then
    echo "ERROR: ACORN is not set (path to an acorn 8.x dist/acorn.js), needed to check" >&2
    echo "       that rt/web still runs on iOS 12. Set it in $ENV_LOCAL, or PAGE_CHECK=0." >&2
    exit 1
  fi
  echo "[check] rt/web on iOS 12..."
  ACORN="$ACORN" node "$HERE/../rt/web/safari12-check.mjs"
fi

# ── Remote/local build script ────────────────────────────────────────────────
# The body is a quoted heredoc (no local expansion); the settings above are
# passed in as a generated `export` prologue, %q-escaped.
emit_build_script() {
  printf 'export PROJECT_NAME=%q SCHEME=%q CONFIGURATION=%q DEPLOYMENT_TARGET=%q ARCHS=%q SDK=%q SIGN_IDENTITY=%q REMOTE_BASE=%q DEVELOPER_DIR=%q\n' \
    "$PROJECT_NAME" "$SCHEME" "$CONFIGURATION" "$DEPLOYMENT_TARGET" \
    "$ARCHS" "$SDK" "$SIGN_IDENTITY" "$REMOTE_BASE" "$DEVELOPER_DIR"
  cat <<'BUILD'
set -e
set -o pipefail

# An exported-but-empty DEVELOPER_DIR breaks xcrun; unset it instead.
[ -n "$DEVELOPER_DIR" ] || unset DEVELOPER_DIR

BASE="${REMOTE_BASE:-$HOME/Documents/$PROJECT_NAME}"
PROJECT_DIR="$BASE/$PROJECT_NAME"
DD="$BASE/DerivedData"
IPA_DIR="$BASE/build"
# Products land in "<Configuration>-<platform>"; strip any version digits so
# both "iphoneos" and "iphoneos15.2" resolve to the same directory.
APP="$DD/Build/Products/$CONFIGURATION-${SDK%%[0-9.]*}/$PROJECT_NAME.app"

# ── 1. Preflight ────────────────────────────────────────────────────────────
echo "[1/5] Preflight..."
if [ ! -d "$PROJECT_DIR/$PROJECT_NAME.xcodeproj" ]; then
  echo "ERROR: $PROJECT_DIR/$PROJECT_NAME.xcodeproj not found."
  exit 1
fi
echo "      $(xcodebuild -version | head -1) / SDK $(xcrun --sdk "$SDK" --show-sdk-version)"
echo "      min iOS $DEPLOYMENT_TARGET | archs $ARCHS | $CONFIGURATION"

# ── 2. Build ────────────────────────────────────────────────────────────────
# VALID_ARCHS is deliberately NOT set: deprecated since Xcode 12, ARCHS alone
# is authoritative and this keeps the invocation valid on modern Xcode.
# Warnings are shown: the project builds clean, so any warning is news.
echo "[2/5] xcodebuild..."
cd "$PROJECT_DIR"
xcodebuild \
  -project "$PROJECT_NAME.xcodeproj" \
  -scheme "$SCHEME" \
  -sdk "$SDK" \
  -configuration "$CONFIGURATION" \
  -derivedDataPath "$DD" \
  ARCHS="$ARCHS" ONLY_ACTIVE_ARCH=NO \
  IPHONEOS_DEPLOYMENT_TARGET="$DEPLOYMENT_TARGET" \
  CODE_SIGN_IDENTITY="" \
  CODE_SIGNING_REQUIRED=NO \
  CODE_SIGNING_ALLOWED=NO \
  2>&1 | grep -E "(error:|warning:|BUILD SUCCEEDED|BUILD FAILED)" | grep -v "^note:" | tail -30

[ -d "$APP" ] || { echo "ERROR: $APP not produced."; exit 1; }

# ── 3. Verify ───────────────────────────────────────────────────────────────
# The whole point of the app is to be light enough for an iPhone 5s: assert it.
echo "[3/5] Verifying the bundle..."
BIN="$APP/$PROJECT_NAME"
if [ -d "$APP/Frameworks" ]; then
  echo "ERROR: $APP/Frameworks exists: something is being embedded (Swift?)."
  ls "$APP/Frameworks"
  exit 1
fi
# minos is in LC_BUILD_VERSION, or in the older LC_VERSION_MIN_IPHONEOS that
# simulator binaries still get at a 12.x target.
MINOS="$(otool -l "$BIN" | awk '/LC_BUILD_VERSION/{f=1} /LC_VERSION_MIN_IPHONEOS/{g=1} f&&/minos/{print $2; exit} g&&/ version /{print $2; exit}')"
echo "      $(lipo -info "$BIN" | sed 's/.*: //') | minos $MINOS | binary $(du -h "$BIN" | cut -f1) | app $(du -sh "$APP" | cut -f1)"
otool -L "$BIN" | tail -n +2 | grep -v -E "^\s*/(System/Library|usr/lib)/" && { echo "ERROR: links outside the OS."; exit 1; } || true

# ── 4. Sign ─────────────────────────────────────────────────────────────────
# Ad-hoc signature + RemoteTerm.entitlements (application-identifier, and
# get-task-allow so Safari's Web Inspector can attach to the page on the 5s).
# Not for the simulator: its apps run on the Mac's own kernel, where
# application-identifier is restricted and launchd refuses to spawn (error 153).
echo "[4/5] Signing (identity: $SIGN_IDENTITY)..."
ENT="$PROJECT_DIR/$PROJECT_NAME.entitlements"
if [ -f "$ENT" ] && [ "${SDK%%[0-9.]*}" = iphoneos ]; then
  codesign --force --sign "$SIGN_IDENTITY" --entitlements "$ENT" "$APP"
else
  codesign --force --sign "$SIGN_IDENTITY" "$APP"
fi

# ── 5. Package IPA ──────────────────────────────────────────────────────────
echo "[5/5] Packaging IPA..."
rm -rf "$IPA_DIR" && mkdir -p "$IPA_DIR/Payload"
cp -r "$APP" "$IPA_DIR/Payload/"
cd "$IPA_DIR"
zip -qr "$PROJECT_NAME.ipa" Payload && rm -rf Payload
ls -lh "$IPA_DIR/$PROJECT_NAME.ipa"
BUILD
}

# ── Dispatch: remote over ssh, or local when BUILD_HOST is empty ─────────────
BASE_PATH="${REMOTE_BASE:-\$HOME/Documents/$PROJECT_NAME}"

if [ -n "$BUILD_HOST" ]; then
  echo "==> [min iOS $DEPLOYMENT_TARGET / $ARCHS] Building $PROJECT_NAME on $BUILD_HOST..."

  # Push the local sources up. No --delete: the build Mac's copy is a mirror, but a
  # stray file there is harmless (the pbxproj decides what compiles).
  if [ "$SYNC" = 1 ] && [ -d "$LOCAL_PROJECT_DIR" ]; then
    echo "[0/5] Syncing sources -> $BUILD_HOST..."
    $SSH $SSH_OPTS "$BUILD_HOST" "mkdir -p \"$BASE_PATH/$PROJECT_NAME\""
    rsync -az --exclude 'DerivedData' --exclude 'build' \
               --exclude '.DS_Store' --exclude 'xcuserdata' \
      -e "$SSH $SSH_OPTS" \
      "$LOCAL_PROJECT_DIR/" "$BUILD_HOST:$BASE_PATH/$PROJECT_NAME/"
  fi

  emit_build_script | $SSH $SSH_OPTS "$BUILD_HOST" bash
  echo "==> Copying IPA to $OUTPUT_IPA..."
  $SCP $SSH_OPTS \
    "$BUILD_HOST:$BASE_PATH/build/$PROJECT_NAME.ipa" "$OUTPUT_IPA"
else
  echo "==> [min iOS $DEPLOYMENT_TARGET / $ARCHS] Building $PROJECT_NAME locally..."
  emit_build_script | bash
  LOCAL_BASE="${REMOTE_BASE:-$HOME/Documents/$PROJECT_NAME}"
  [ "$LOCAL_BASE/build/$PROJECT_NAME.ipa" = "$OUTPUT_IPA" ] || \
    cp "$LOCAL_BASE/build/$PROJECT_NAME.ipa" "$OUTPUT_IPA"
fi

echo "==> Done: $OUTPUT_IPA"
