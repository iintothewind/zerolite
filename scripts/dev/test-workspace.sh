#!/usr/bin/env bash
# Run one cargo command (test, fmt, clippy, build, …) in the zeroclaw-test
# toolchain image, the way AGENTS.md requires.
#
# Usage:
#   scripts/dev/test-workspace.sh test --workspace --no-fail-fast
#   scripts/dev/test-workspace.sh test -p zeroclaw-tools
#   scripts/dev/test-workspace.sh fmt --all --check
#   scripts/dev/test-workspace.sh clippy --workspace --all-targets -- -D warnings
#   scripts/dev/test-workspace.sh --gate test --workspace --no-fail-fast
#
# `cargo test` gets `--test-threads=1` appended unless the arguments already
# name `--test-threads`.
#
# Where cargo's target dir and cargo home live depends on the host
# (`zc_cargo_store` in scripts/dev/lib/host-env.sh):
#   bind    native Linux, or WSL with the repo on its own filesystem:
#           target in $REPO_ROOT/target-docker, cargo home in
#           $TMPDIR/zc-cargo-home; the container runs as the calling user.
#   volume  Windows (Git Bash), WSL with the repo under /mnt/<drive>, macOS:
#           Docker named volumes zeroclaw-test-target and zeroclaw-cargo-home,
#           because a bind mount into the Docker VM is ~200x slower on small
#           files.
#   ZC_CARGO_STORE=volume|bind overrides the choice.
#
# --gate tests the committed tree, not the working tree: `git archive HEAD`
# is streamed into the container, so nothing is bind-mounted and uncommitted
# changes are left out (a warning names them). It always uses the volumes.
# Use it for the release gate.
#
# One run at a time per machine (AGENTS.md): a lock refuses a second run.
# Reclaim afterwards with scripts/dev/reclaim-cargo-disk.sh, which removes the
# directories and the volumes.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"
. "$REPO_ROOT/scripts/dev/lib/host-env.sh"

IMAGE="${ZEROCLAW_TEST_IMAGE:-zeroclaw-test}"

die() {
  echo "error: $*" >&2
  exit 1
}

GATE=0
if [ "${1:-}" = "--gate" ]; then
  GATE=1
  shift
fi
[ "$#" -gt 0 ] || die "name a cargo command, e.g. 'test --workspace --no-fail-fast' (see the header of $0)"

CARGO_ARGS=("$@")
if [ "${CARGO_ARGS[0]}" = test ]; then
  has_threads=0
  has_separator=0
  for arg in "${CARGO_ARGS[@]}"; do
    case "$arg" in
      --test-threads|--test-threads=*) has_threads=1 ;;
      --) has_separator=1 ;;
    esac
  done
  if [ "$has_threads" -eq 0 ]; then
    [ "$has_separator" -eq 1 ] || CARGO_ARGS+=(--)
    CARGO_ARGS+=(--test-threads=1)
  fi
fi

command -v docker >/dev/null 2>&1 || die "docker not found"
docker image inspect "$IMAGE" >/dev/null 2>&1 \
  || die "image $IMAGE missing; build it: docker build -f scripts/dev/test-image.Dockerfile -t zeroclaw-test ."

TMP_ROOT="${TMPDIR:-${TEMP:-/tmp}}"
if [ "$ZC_HOST_KIND" = gitbash ]; then
  TMP_ROOT="$(cygpath -u "$TMP_ROOT")"
fi

# Test runs share the target dir and cargo's lock; two at once block each
# other for hours with no output (AGENTS.md).
LOCK_DIR="$TMP_ROOT/zeroclaw-test-workspace.lock"
if ! mkdir "$LOCK_DIR" 2>/dev/null; then
  owner="$(cat "$LOCK_DIR/pid" 2>/dev/null || true)"
  if [ -n "$owner" ] && kill -0 "$owner" 2>/dev/null; then
    die "another test-workspace run is in progress (pid $owner); wait for it"
  fi
  die "lock $LOCK_DIR is held by a run that is gone (pid ${owner:-unknown}); remove that directory and retry"
fi
echo "$$" > "$LOCK_DIR/pid"
trap 'rm -rf "$LOCK_DIR"' EXIT INT TERM

# Quote the cargo arguments for the container's bash -c.
CARGO_CMD="cargo"
for arg in "${CARGO_ARGS[@]}"; do
  CARGO_CMD+=" $(printf '%q' "$arg")"
done

# Docker Desktop's NAT stalls or resets a share of registry connections
# (measured: a gate run compiled 633 crates, then spent 30 min on "transfer too
# slow ... 0 bytes" and failed without running a test). Fetch first, with
# whole-fetch retries that resume from the cargo home, so the command itself
# runs offline-complete; HTTP/2 multiplexing off keeps one stalled stream from
# holding the rest.
CARGO_NET_ENV=(
  -e CARGO_NET_RETRY=10
  -e CARGO_HTTP_MULTIPLEXING=false
  -e CARGO_HTTP_TIMEOUT=60
)
FETCH='attempt=1
until cargo fetch --locked; do
  [ "$attempt" -lt 5 ] || { echo "cargo fetch failed $attempt times" >&2; exit 1; }
  attempt=$((attempt + 1))
  echo "==> cargo fetch retry $attempt/5 in 10s" >&2
  sleep 10
done'

if [ "$GATE" -eq 1 ]; then
  if [ -n "$(git status --porcelain)" ]; then
    echo "warning: uncommitted changes are NOT in this run (--gate tests HEAD $(git rev-parse --short HEAD)):" >&2
    git status --short >&2
  fi
  echo "==> gate: $CARGO_CMD on HEAD $(git rev-parse --short HEAD) (volumes $ZC_VOLUME_TEST_TARGET, $ZC_VOLUME_CARGO_HOME)"
  git archive --format=tar HEAD | docker run --rm -i \
    -v "$ZC_VOLUME_TEST_TARGET:/target" \
    -v "$ZC_VOLUME_CARGO_HOME:/cargo-home" \
    -e CARGO_HOME=/cargo-home \
    -e CARGO_TARGET_DIR=/target \
    "${CARGO_NET_ENV[@]}" \
    "$IMAGE" \
    bash -c "set -e; mkdir -p /src; tar -x -C /src; cd /src; $FETCH; $CARGO_CMD"
  exit $?
fi

STORE="$(zc_cargo_store "$REPO_ROOT")"
DOCKER_ARGS=(-v "$(zc_docker_path "$REPO_ROOT"):/build" -w /build -e CARGO_TARGET_DIR=/build/target-docker)
case "$STORE" in
  volume)
    # The volume covers /build/target-docker, so nothing is written there
    # through the bind mount.
    DOCKER_ARGS+=(
      -v "$ZC_VOLUME_TEST_TARGET:/build/target-docker"
      -v "$ZC_VOLUME_CARGO_HOME:/cargo-home"
      -e CARGO_HOME=/cargo-home
    )
    ;;
  bind)
    CARGO_HOME_DIR="$TMP_ROOT/zc-cargo-home"
    mkdir -p "$CARGO_HOME_DIR" "$REPO_ROOT/target-docker"
    DOCKER_ARGS+=(
      -v "$(zc_docker_path "$CARGO_HOME_DIR"):/cargo-home"
      -e CARGO_HOME=/cargo-home
      -e HOME=/tmp
    )
    # As the calling user, so target-docker/ and the cargo home stay
    # removable by scripts/dev/reclaim-cargo-disk.sh without root.
    if [ "$ZC_HOST_KIND" = linux ] || [ "$ZC_HOST_KIND" = wsl ]; then
      DOCKER_ARGS+=(--user "$(id -u):$(id -g)")
    fi
    ;;
esac

echo "==> $CARGO_CMD (host $ZC_HOST_KIND, cargo store: $STORE)"
docker run --rm "${DOCKER_ARGS[@]}" "${CARGO_NET_ENV[@]}" "$IMAGE" bash -c "set -e; $FETCH; $CARGO_CMD"
