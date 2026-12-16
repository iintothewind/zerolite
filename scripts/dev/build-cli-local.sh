#!/usr/bin/env bash
# Build a deployable zeroclaw CLI locally (cross-compile via Docker) with the
# CURRENT web dashboard baked into the binary.
#
# THIS IS THE CANONICAL LOCAL PATH for on-device testing (e.g. Raspberry Pi).
# Do NOT hand-roll `docker run … cargo build` without --features embedded-web:
# default features do NOT embed web/dist, so replacing only the binary leaves
# the device serving a stale on-disk gateway.web_dist_dir and your WebUI
# changes will appear to "not take effect".
#
# Usage:
#   scripts/dev/build-cli-local.sh
#   scripts/dev/build-cli-local.sh --target aarch64-unknown-linux-gnu
#   scripts/dev/build-cli-local.sh --target x86_64-unknown-linux-gnu
#   scripts/dev/build-cli-local.sh --skip-web   # ONLY when web/dist is already fresh
#   scripts/dev/build-cli-local.sh --no-plugins-wasm  # drop the WASM plugin host (ARM32 only)
#   scripts/dev/build-cli-local.sh --image <image>    # or ZEROCLAW_RUST_IMAGE=<image>
#
# The host needs only Docker. Everything runs in one container of
# ghcr.io/iintothewind/zeroclaw-cross-aarch64:bookworm (recipe
# dev/cross/Dockerfile): Rust, the aarch64 cross toolchain, and Node for the
# web build. A local copy without Node is re-pulled once. `--image` swaps it;
# any image works for `--skip-web`, and the web build needs `node` whose major
# matches .nvmrc.
#
# Features are always --features embedded-web,plugins-wasm-cranelift,tools-external: that is
# the release shape. --plugins-wasm is accepted and is now the default.
#
# Pipeline (one `docker run`; steps 1–3 skipped with --skip-web):
#   1. wipe web/dist (keep .gitkeep)
#   2. cargo web build          → fresh web/dist. web/node_modules lives in the
#      Docker volume zeroclaw-web-node-modules (npm cache: zeroclaw-npm-cache),
#      so the host's own node_modules is never touched and npm reinstalls only
#      when web/package-lock.json changes.
#   3. cargo clean -p zeroclaw-gateway  → force include_dir! re-embed
#   4. cross-compile with --features embedded-web,plugins-wasm-cranelift,tools-external
#   5. assert the binary contains the current index-*.js fingerprint
#   6. collect into dist/bin/<target>/zeroclaw
#   7. reclaim compile/test residue (EXIT trap + success path)
#      → wipe repo target/, target-out/, %TEMP%/zc-cargo-home, %TEMP%/zeroclaw/,
#        %TEMP%/zc-*, sandbox CARGO_TARGET_DIR, .cache/npm, the
#        zeroclaw-build-target volume
#
# Where cargo writes (zc_cargo_store, scripts/dev/lib/host-env.sh):
#   bind    native Linux, WSL repo on ext4: $REPO_ROOT/target.
#   volume  Windows Git Bash, WSL repo under /mnt/<drive>, macOS: the Docker
#           volume zeroclaw-build-target, because a bind mount into the Docker
#           VM is ~200x slower on small files. The container copies the one
#           binary to $REPO_ROOT/target-out/<target>/release/ before it exits.
#   ZC_CARGO_STORE=volume|bind overrides the choice.
#
# Output (durable):
#   dist/bin/<target>/zeroclaw          (via collect-dist.sh)
# cargo's target/<target>/release/zeroclaw is removed on exit (success or fail).
#
# Docs: docs/maintainers/build-cli-local.md
#
# Host detection (Git Bash vs Linux/macOS vs WSL) lives in lib/host-env.sh:
# it picks the Docker bind-source path form and the MSYS settings, so the
# same script runs unchanged under Windows Git Bash and Linux bash.
#
# WSL re-execs under Git Bash: Docker volume mounts from WSL and Git Bash
# diverge, and the repo path must be the one Docker Desktop shares. Re-exec
# before `set -euo` so a missing Git Bash still prints a clear error.
. "$(dirname "${BASH_SOURCE[0]}")/lib/host-env.sh"

_zc_needs_git_bash() {
  [ "$ZC_HOST_KIND" = gitbash ] && return 1
  [ "$ZC_HOST_KIND" = wsl ] && return 0
  case "${OS:-}" in
    Windows_NT) return 0 ;;
  esac
  case "${BASH_SOURCE[0]}" in
    /mnt/[a-zA-Z]/*) return 0 ;;
  esac
  return 1
}

_zc_find_git_bash() {
  local c
  for c in \
    "/mnt/c/Program Files/Git/bin/bash.exe" \
    "/mnt/c/Program Files (x86)/Git/bin/bash.exe" \
    "/c/Program Files/Git/bin/bash.exe" \
    "/c/Program Files (x86)/Git/bin/bash.exe" \
    "${PROGRAMFILES:-}/Git/bin/bash.exe" \
    "${ProgramFiles:-}/Git/bin/bash.exe"
  do
    if [ -n "$c" ] && [ -x "$c" ]; then
      printf '%s\n' "$c"
      return 0
    fi
  done
  return 1
}

_zc_script_for_git_bash() {
  local script="$1"
  if command -v wslpath >/dev/null 2>&1; then
    wslpath -w "$script"
    return 0
  fi
  # /mnt/c/Users/... → /c/Users/... (Git Bash path)
  case "$script" in
    /mnt/[a-zA-Z]/*)
      printf '/%s\n' "${script#/mnt/}"
      return 0
      ;;
  esac
  printf '%s\n' "$script"
}

if _zc_needs_git_bash; then
  _zc_bash="$(_zc_find_git_bash)" || {
    echo "error: this script must run under Git Bash on Windows (WSL and Git Bash mount the repo differently in Docker)." >&2
    echo "Install Git for Windows, or run: \"C:\\Program Files\\Git\\bin\\bash.exe\" scripts/dev/build-cli-local.sh" >&2
    echo "Or from PowerShell/cmd: scripts\\dev\\build-cli-local.cmd" >&2
    exit 1
  }
  _zc_script="$(_zc_script_for_git_bash "${BASH_SOURCE[0]}")"
  echo "==> re-exec under Git Bash: $_zc_bash" >&2
  exec "$_zc_bash" "$_zc_script" "$@"
fi

set -euo pipefail

TARGET="aarch64-unknown-linux-gnu"
SKIP_WEB=0
# Build the WASM plugin host into the binary. On by default because the
# release binary ships it: without it `zeroclaw plugin` is absent and .cwasm
# packages cannot load. `--no-plugins-wasm` opts out for targets where
# Cranelift is unavailable (ARM32) — it is not a supported release shape.
PLUGINS_WASM=1
RUST_IMAGE="${ZEROCLAW_RUST_IMAGE:-ghcr.io/iintothewind/zeroclaw-cross-aarch64:bookworm}"

while [ $# -gt 0 ]; do
  case "$1" in
    --target)   TARGET="${2:-}"; shift 2 ;;
    --target=*) TARGET="${1#*=}"; shift ;;
    --skip-web) SKIP_WEB=1; shift ;;
    --plugins-wasm) PLUGINS_WASM=1; shift ;;
    --no-plugins-wasm) PLUGINS_WASM=0; shift ;;
    --image)    RUST_IMAGE="${2:-}"; shift 2 ;;
    --image=*)  RUST_IMAGE="${1#*=}"; shift ;;
    -h|--help)
      sed -n '2,/^# Docs:/p' "$0"
      exit 0
      ;;
    *)
      echo "unknown arg: $1" >&2
      exit 2
      ;;
  esac
done

if [ -z "$TARGET" ]; then
  echo "error: --target must not be empty" >&2
  exit 2
fi

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"
DOCKER_REPO_ROOT="$(zc_docker_path "$REPO_ROOT")"

# Docker mounts REPO_ROOT and writes into $REPO_ROOT/target. Cursor (and
# similar) sandboxes inject CARGO_TARGET_DIR elsewhere; host cargo + collect
# must not follow that, or collect fails after a successful docker build.
# Keep the sandbox path for EXIT reclaim, then unset for the build itself.
_ZC_SAVED_CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-}"
unset CARGO_TARGET_DIR

die() { echo "error: $*" >&2; exit 1; }
step() { echo; echo "==> $*"; }

# Two runs share $REPO_ROOT/target, and each one's EXIT reclaim does
# `rm -rf target/`. When they overlap, the first to finish deletes the other's
# in-flight object files and rustc reports `couldn't create a temp dir: … at
# path target/<triple>/release/deps/rmetaw*` — an error that points at nothing
# in the source. Refuse to start while another run is alive.
_ZC_LOCK_DIR="${TMPDIR:-/tmp}/zeroclaw-build-cli-$(printf '%s' "$REPO_ROOT" | cksum | cut -d' ' -f1).lock"

_zc_acquire_lock() {
  local stale_retry=0 owner
  while :; do
    if mkdir "$_ZC_LOCK_DIR" 2>/dev/null; then
      printf '%s\n' "$$" > "$_ZC_LOCK_DIR/pid"
      return 0
    fi
    owner="$(cat "$_ZC_LOCK_DIR/pid" 2>/dev/null || true)"
    if [ -n "$owner" ] && kill -0 "$owner" 2>/dev/null; then
      die "another build-cli-local run is in progress (pid $owner). Both runs share target/ and each one's EXIT reclaim deletes the other's object files. Wait for it, or stop it first."
    fi
    [ "$stale_retry" -eq 0 ] \
      || die "lock $_ZC_LOCK_DIR is held by a run that is gone (pid ${owner:-unknown}); remove that directory and retry"
    rm -rf "$_ZC_LOCK_DIR" 2>/dev/null || true
    stale_retry=1
  done
}

# Always reclaim bulky cargo intermediates — success, failure, or Ctrl-C.
# Keeps only dist/bin/<target>/zeroclaw. See scripts/dev/reclaim-cargo-disk.sh.
_zc_reclaim_on_exit() {
  # Fingerprint diagnostics write a strings dump to a temp file; drop it on
  # every exit path (success, die, Ctrl-C), before the reclaim early-return.
  if [ -n "${_ZC_SCAN:-}" ]; then
    rm -f "$_ZC_SCAN" 2>/dev/null || true
    _ZC_SCAN=
  fi
  # Release the lock first: the success path below returns early.
  if [ -n "${_ZC_LOCK_DIR:-}" ] && [ -d "$_ZC_LOCK_DIR" ]; then
    rm -rf "$_ZC_LOCK_DIR" 2>/dev/null || true
  fi
  # Avoid double-printing when the success path already reclaimed.
  if [ "${_ZC_RECLAIMED:-0}" = "1" ]; then
    return 0
  fi
  echo
  echo "==> reclaim cargo disk (EXIT trap — target/ can be hundreds of GB)"
  if [ -n "${_ZC_SAVED_CARGO_TARGET_DIR:-}" ]; then
    CARGO_TARGET_DIR="$_ZC_SAVED_CARGO_TARGET_DIR" \
      bash "$REPO_ROOT/scripts/dev/reclaim-cargo-disk.sh" || true
  else
    bash "$REPO_ROOT/scripts/dev/reclaim-cargo-disk.sh" || true
  fi
  _ZC_RECLAIMED=1
}
trap '_zc_reclaim_on_exit' EXIT INT TERM

_zc_acquire_lock

command -v docker >/dev/null 2>&1 || die "missing required command: docker"

if [ "$SKIP_WEB" -eq 1 ]; then
  step "skipping web rebuild (--skip-web); requiring existing web/dist/index.html"
  [ -f web/dist/index.html ] || die "web/dist/index.html missing; refuse --skip-web"
fi

# default features do NOT include embedded-web. Passing it explicitly is what
# makes include_dir!("…/web/dist") compile into the binary. tools-external
# carries web_search_tool and the other network/browser adapters.
FEATURES="embedded-web,tools-external"
if [ "$PLUGINS_WASM" -eq 1 ]; then
  FEATURES="$FEATURES,plugins-wasm-cranelift"
fi

CARGO_STORE="$(zc_cargo_store "$REPO_ROOT")"
# Volume mode: cargo writes into the volume, mounted over /build/target; the
# binary comes back through the bind mount as target-out/.
CARGO_STORE_MOUNT=()
OUT_DIR="target"
if [ "$CARGO_STORE" = volume ]; then
  CARGO_STORE_MOUNT=(-v "$ZC_VOLUME_BUILD_TARGET:/build/target")
  OUT_DIR="target-out"
fi
echo "    cargo store: $CARGO_STORE (host $ZC_HOST_KIND)"

DOCKER_ENV=(-e "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc")
APT_PKGS="gcc-aarch64-linux-gnu g++-aarch64-linux-gnu"
case "$TARGET" in
  aarch64-unknown-linux-gnu)
    ;;
  x86_64-unknown-linux-gnu)
    DOCKER_ENV=()
    APT_PKGS=""
    ;;
  *)
    die "unsupported --target '$TARGET' (supported: aarch64-unknown-linux-gnu, x86_64-unknown-linux-gnu)"
    ;;
esac

# The web build needs Node in the image, at the major .nvmrc names. A local
# copy of the default tag from before Node was baked in still resolves, so a
# miss re-pulls once before failing.
_zc_image_node_major() {
  docker run --rm "$RUST_IMAGE" \
    bash -c 'command -v node >/dev/null 2>&1 && node -p "process.versions.node.split(\".\")[0]"' \
    2>/dev/null || true
}
if [ "$SKIP_WEB" -eq 0 ]; then
  WANT_NODE="$(tr -d '[:space:]v' < .nvmrc)"
  HAVE_NODE="$(_zc_image_node_major)"
  if [ "$HAVE_NODE" != "$WANT_NODE" ]; then
    step "pull $RUST_IMAGE (local copy has node major '${HAVE_NODE:-none}', .nvmrc wants $WANT_NODE)"
    docker pull "$RUST_IMAGE" || die "docker pull $RUST_IMAGE failed"
    HAVE_NODE="$(_zc_image_node_major)"
  fi
  [ "$HAVE_NODE" = "$WANT_NODE" ] \
    || die "$RUST_IMAGE has node major '${HAVE_NODE:-none}' but .nvmrc wants $WANT_NODE: bump NODE_VERSION in dev/cross/Dockerfile and republish, or pass --image"
fi

# A prebuilt image that already carries the cross toolchain takes the apt step
# off the critical path. That step is the flakiest part of this build: Docker
# Desktop's network stack intermittently refuses deb.debian.org for minutes at
# a time even though the host fetches the same URL in 200ms, and each refusal
# costs a whole build attempt (plus the EXIT reclaim). Detect the capability
# rather than trusting an image name, so any prepared image works.
if [ -n "$APT_PKGS" ] \
  && docker run --rm "$RUST_IMAGE" \
       bash -c 'command -v aarch64-linux-gnu-gcc >/dev/null 2>&1' >/dev/null 2>&1; then
  step "cross toolchain already present in $RUST_IMAGE — skipping apt"
  APT_PKGS=""
fi

# Files the container writes into the repo belong to root. On a Linux host
# hand them back to the caller; Docker Desktop's Windows/macOS mounts already
# map ownership to the host user.
HOST_OWNER=""
if [ "$ZC_HOST_KIND" = linux ]; then
  HOST_OWNER="$(id -u):$(id -g)"
fi

step "host: $ZC_HOST_KIND, docker mount: $DOCKER_REPO_ROOT -> /build"

step "docker build ($TARGET, features=$FEATURES, web=$([ "$SKIP_WEB" -eq 1 ] && echo skip || echo rebuild)) via $RUST_IMAGE"

# web/node_modules is a named volume: the host's own node_modules (built for
# the host OS) stays untouched, and the volume persists so npm reinstalls only
# when web/package-lock.json changes. Docker Desktop's NAT resets a share of
# registry connections outright (measured: ~1 in 5, IPv4 or not), more than
# npm's per-request retries absorb, so the install runs first — failing fast,
# before any compile — with fewer parallel sockets and whole-install retries
# that resume from the npm cache volume. `cargo web build` then finds the
# tree current and skips its own install.
docker run --rm \
  -v "$DOCKER_REPO_ROOT:/build" \
  -v zeroclaw-web-node-modules:/build/web/node_modules \
  -v zeroclaw-npm-cache:/root/.npm \
  "${CARGO_STORE_MOUNT[@]+"${CARGO_STORE_MOUNT[@]}"}" \
  -w /build \
  "${DOCKER_ENV[@]+"${DOCKER_ENV[@]}"}" \
  -e ZC_OUT_DIR="$OUT_DIR" \
  -e ZC_TARGET="$TARGET" \
  -e ZC_FEATURES="$FEATURES" \
  -e ZC_APT_PKGS="$APT_PKGS" \
  -e ZC_SKIP_WEB="$SKIP_WEB" \
  -e ZC_HOST_OWNER="$HOST_OWNER" \
  -e npm_config_fetch_retries=5 \
  -e npm_config_fetch_retry_mintimeout=20000 \
  -e npm_config_fetch_retry_maxtimeout=120000 \
  -e npm_config_maxsockets=4 \
  -e npm_config_audit=false \
  -e npm_config_fund=false \
  "$RUST_IMAGE" \
  bash -c '
    set -e
    if [ -n "$ZC_HOST_OWNER" ]; then
      trap "chown -R \"$ZC_HOST_OWNER\" web/dist web/src/lib/api-generated.ts web/src/lib/api-descriptions.ts web/src/lib/api-enums.ts web/package-lock.json 2>/dev/null || true" EXIT
    fi
    if [ -n "$ZC_APT_PKGS" ]; then
      # Docker Desktop DNS proxy sometimes answers AAAA-only while the
      # container has no IPv6 route, and its NAT intermittently refuses the v4
      # connect as "Connection refused (111)". Pin IPv4 and retry so a
      # transient refusal costs one retry instead of the whole build.
      APT_OPTS="-o Acquire::ForceIPv4=true -o Acquire::Retries=3"
      apt-get $APT_OPTS update -qq
      apt-get $APT_OPTS install -y -qq $ZC_APT_PKGS
    fi
    rustup target add "$ZC_TARGET"
    if [ "$ZC_SKIP_WEB" = 0 ]; then
      echo "==> npm install (web/, container node_modules volume)"
      attempt=1
      until (cd web && npm install); do
        [ "$attempt" -lt 5 ] || { echo "npm install failed $attempt times" >&2; exit 1; }
        attempt=$((attempt + 1))
        echo "==> npm install retry $attempt/5 in 10s"
        sleep 10
      done
      echo "==> wipe web/dist (keep .gitkeep) so no stale hashed assets survive"
      mkdir -p web/dist
      find web/dist -mindepth 1 ! -name .gitkeep -exec rm -rf {} +
      touch web/dist/.gitkeep
      echo "==> cargo web build (OpenAPI + openapi-typescript + vite → web/dist)"
      cargo web build
      test -f web/dist/index.html
      echo "==> cargo clean -p zeroclaw-gateway (force include_dir! to re-read web/dist)"
      cargo clean -p zeroclaw-gateway
    fi
    # embedded-web asserts web/dist/index.html exists at build-script time.
    test -f web/dist/index.html
    echo "==> cargo build --release --target $ZC_TARGET --features $ZC_FEATURES"
    cargo build --release --locked \
      --target "$ZC_TARGET" \
      --features "$ZC_FEATURES" \
      --bin zeroclaw
    if [ "$ZC_OUT_DIR" != target ]; then
      mkdir -p "$ZC_OUT_DIR/$ZC_TARGET/release"
      cp "target/$ZC_TARGET/release/zeroclaw" "$ZC_OUT_DIR/$ZC_TARGET/release/zeroclaw"
    fi
  '

FINGERPRINT="$(grep -oE 'assets/index-[A-Za-z0-9_-]+\.js' web/dist/index.html | head -1 || true)"
[ -n "$FINGERPRINT" ] || die "could not read index-*.js fingerprint from web/dist/index.html"
echo "    web fingerprint: $FINGERPRINT"

BIN="$OUT_DIR/$TARGET/release/zeroclaw"
[ -f "$BIN" ] || die "expected binary missing: $BIN"

# ── 5. Prove the CURRENT dashboard is inside the ELF ──────────────────────
# One `strings` pass is written to a temp file, never piped into `grep -q`:
# `set -o pipefail` (above) makes `strings "$bin" | grep -F -q "$fp"` return
# 141 (SIGPIPE) when the fingerprint appears early in the scan — grep exits,
# the pipe closes, `strings` is killed, and the assert reports a FALSE NEGATIVE
# on a binary that does embed the dist (measured on the 45 MB dist binary:
# rc=141 with the fingerprint present twice). Scanning to a file also lets the
# failure path print what the ELF actually embeds: a silent `grep -q` explains
# nothing, and the EXIT trap deletes target/ before anyone can inspect the
# binary. The evidence list is persisted beside dist/bin.
step "verify binary embeds current web/dist ($FINGERPRINT)"
_ZC_SCAN="$(mktemp "${TMPDIR:-/tmp}/zeroclaw-fingerprint-strings.XXXXXX")"
if command -v strings >/dev/null 2>&1; then
  strings "$BIN" > "$_ZC_SCAN"
else
  docker run --rm -v "$DOCKER_REPO_ROOT:/build" -w /build "$RUST_IMAGE" \
    bash -c "strings \"$BIN\"" > "$_ZC_SCAN"
fi

# `|| true` is load-bearing: with `set -euo pipefail` a grep that finds no
# asset string (the "embed never ran" case) would abort the script before any
# of the diagnostics below print — the exact silence this step is meant to fix.
DISSET="$(grep -oE 'assets/[A-Za-z0-9_-]+\.(js|css)' web/dist/index.html | sort -u || true)"
EMBEDDED="$(grep -oE 'assets/index-[A-Za-z0-9_-]+\.js' "$_ZC_SCAN" | sort -u || true)"

if grep -F -q "$FINGERPRINT" "$_ZC_SCAN"; then
  echo "    ok: fingerprint present in $BIN ($(wc -c < "$BIN") bytes)"
  rm -f "$_ZC_SCAN"; _ZC_SCAN=
else
  echo "    expected: $FINGERPRINT (web/dist/index.html)"
  if [ -n "$EMBEDDED" ]; then
    echo "    embedded in $BIN:"
    printf '%s\n' "$EMBEDDED" | sed 's/^/      /'
  else
    echo "    embedded in $BIN: no 'assets/index-*.js' string at all"
  fi
  echo "    web/dist on disk:"
  printf '%s\n' "$DISSET" | sed 's/^/      /'
  REPORT="dist/bin/$TARGET/fingerprint-report.txt"
  mkdir -p "dist/bin/$TARGET"
  # Unquoted expansions are deliberate: the fingerprint lists are
  # whitespace-free filenames, one per line.
  # shellcheck disable=SC2086
  {
    echo "expected:  $FINGERPRINT"
    echo "binary:    $BIN ($(wc -c < "$BIN") bytes, sha256 $(sha256sum "$BIN" 2>/dev/null | cut -d' ' -f1))"
    echo "embedded:  $(printf '%s ' $EMBEDDED)"
    echo "on disk:   $(printf '%s ' $DISSET)"
    echo "features:  $FEATURES (embedded-web is NOT in Cargo default features)"
    echo "cause:     embedded hashes present that differ from the current dist"
    echo "           → web/dist the container compiled against was stale (check --skip-web);"
    echo "           no asset strings at all → include_dir! never ran, i.e. the gateway"
    echo "           rlib was built without embedded-web."
  } > "$REPORT"
  echo "    report:  $REPORT (kept after target/ is reclaimed)"
  echo "    Failure modes table: docs/maintainers/build-cli-local.md"
  die "binary does NOT contain '$FINGERPRINT' — embedded-web bake failed; refuse to collect a stale/empty dashboard"
fi

# ── 6. Collect into dist/bin/<target>/ ────────────────────────────────────
step "collect into dist/bin/$TARGET/"
CARGO_TARGET_DIR="$REPO_ROOT/$OUT_DIR" \
  bash "$REPO_ROOT/scripts/dev/collect-dist.sh" --target "$TARGET" --bin zeroclaw

DIST_BIN="dist/bin/$TARGET/zeroclaw"
[ -f "$DIST_BIN" ] || die "collect-dist did not produce $DIST_BIN"

if command -v sha256sum >/dev/null 2>&1; then
  SUM="$(sha256sum "$DIST_BIN")"
elif command -v shasum >/dev/null 2>&1; then
  SUM="$(shasum -a 256 "$DIST_BIN")"
else
  SUM="$(docker run --rm -v "$DOCKER_REPO_ROOT:/build" -w /build "$RUST_IMAGE" sha256sum "$DIST_BIN")"
fi

# ── 7. Reclaim disk after a successful collect ────────────────────────────
# Intentionally cold-start next run. Keep only dist/bin/<target>/zeroclaw.
# EXIT trap also runs this on failure so a broken build cannot leave target/.
step "reclaim compile/test residue (target/, %TEMP%/zc-*, sandbox cargo-target)"
if [ -n "${_ZC_SAVED_CARGO_TARGET_DIR:-}" ]; then
  CARGO_TARGET_DIR="$_ZC_SAVED_CARGO_TARGET_DIR" \
    bash "$REPO_ROOT/scripts/dev/reclaim-cargo-disk.sh"
else
  bash "$REPO_ROOT/scripts/dev/reclaim-cargo-disk.sh"
fi
_ZC_RECLAIMED=1
[ ! -e "$REPO_ROOT/target" ] || die "failed to remove $REPO_ROOT/target"
[ ! -e "$REPO_ROOT/target-out" ] || die "failed to remove $REPO_ROOT/target-out"

echo
echo "DONE"
echo "  binary : $DIST_BIN"
echo "  web    : $FINGERPRINT (embedded)"
echo "  sha256 : $SUM"
echo "  target : removed ($BIN was cargo output; deploy from dist/bin only)"
echo
echo "Deploy $DIST_BIN to the device (stop the service first), then hard-refresh the browser."
