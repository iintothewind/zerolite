#!/usr/bin/env bash
# Reclaim disk after ZeroClaw cargo builds / tests.
#
# Mandatory wipe list (compile/test residue only — do not touch unrelated Temp):
#   - $REPO_ROOT/target/                 (cargo intermediates; can be 100s of GB)
#   - $REPO_ROOT/target-docker/          (zeroclaw-test CARGO_TARGET_DIR; grows
#                                        by one set of test binaries per run)
#   - $REPO_ROOT/target-out/             (build-cli-local.sh binary hand-off in
#                                        volume mode)
#   - $TEMP/zc-cargo-home                (agent/sandbox CARGO_HOME; ~1 GB)
#   - $TEMP/zeroclaw/                    (agent temp workspace)
#   - $TEMP/zc-*                         (zc-check.ps1, zc-baseline-check.log,
#                                        zc-docker-*.sh, …)
#   - Docker volumes zeroclaw-test-target, zeroclaw-cargo-home,
#     zeroclaw-build-target              (the same residue on hosts where
#                                        zc_cargo_store picks `volume`; see
#                                        scripts/dev/lib/host-env.sh)
# Also removes repo .cache/npm (Windows web-build workaround) and a sandbox
# CARGO_TARGET_DIR / …/cargo-target when present (Cursor redirect; can be
# tens of GB). Does NOT run docker system prune, and keeps the build cache
# volumes zeroclaw-web-node-modules / zeroclaw-npm-cache (drop them with
# `docker volume rm` when wanted).
#
# Residue the host user cannot delete — the cross-compile in
# scripts/dev/build-cli-local.sh runs without `--user`, so it writes target/
# as root — is retried from inside a local container image, where the same
# repo mount is writable. No image is pulled for this: a fallback is only
# possible when one is already local.
#
# Usage:
#   bash scripts/dev/reclaim-cargo-disk.sh
#   scripts\dev\reclaim-cargo-disk.cmd
#
# Safe to run repeatedly. Keeps dist/bin/, web/dist/, and source trees.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"
. "$REPO_ROOT/scripts/dev/lib/host-env.sh"
DOCKER_REPO_ROOT="$(zc_docker_path "$REPO_ROOT")"

removed_any=0

# Pick an already-local image able to run `rm -rf` on the mounted repo.
_reclaim_rm_image() {
  local image
  for image in "${ZEROCLAW_RUST_IMAGE:-}" ghcr.io/iintothewind/zeroclaw-cross-aarch64:bookworm \
    zeroclaw-test rust:1-bookworm; do
    [ -n "$image" ] || continue
    if docker image inspect "$image" >/dev/null 2>&1; then
      printf '%s\n' "$image"
      return 0
    fi
  done
  return 1
}

# 0 = nothing left at $1, 1 = still there (or not reachable from a container).
_reclaim_rm_in_container() {
  local path="$1" rel image
  case "$path" in
    "$REPO_ROOT"/*) rel="${path#"$REPO_ROOT"/}" ;;
    *) return 1 ;;
  esac
  command -v docker >/dev/null 2>&1 || return 1
  if ! image="$(_reclaim_rm_image)"; then
    echo "    (still there; no local docker image to remove it with)" >&2
    return 1
  fi
  echo "    (still there after the host-side rm — removing $rel from inside $image)"
  docker run --rm \
    -v "$DOCKER_REPO_ROOT:/work" -w /work "$image" \
    rm -rf -- "/work/$rel" >/dev/null 2>&1 || true
  [ ! -e "$path" ]
}

wipe_path() {
  local path="$1"
  local label="$2"
  if [ -e "$path" ]; then
    echo "==> remove $label: $path"
    # A failing rm must not abort under `set -e`: the fallback below is the
    # reason this is tolerated here.
    rm -rf "$path" 2>/dev/null || true
    if [ -e "$path" ]; then
      _reclaim_rm_in_container "$path" || true
    fi
    if [ -e "$path" ]; then
      echo "error: failed to remove $path" >&2
      exit 1
    fi
    removed_any=1
  fi
}

# Resolve Windows %TEMP% / Unix $TMPDIR into bash paths.
_temp_roots=()
_add_temp() {
  local raw="$1"
  [ -n "$raw" ] || return 0
  local converted="$raw"
  if command -v cygpath >/dev/null 2>&1; then
    converted="$(cygpath -u "$raw" 2>/dev/null || printf '%s' "$raw")"
  fi
  [ -d "$converted" ] || return 0
  local existing
  for existing in "${_temp_roots[@]+"${_temp_roots[@]}"}"; do
    [ "$existing" = "$converted" ] && return 0
  done
  _temp_roots+=("$converted")
}

_add_temp "${TEMP:-}"
_add_temp "${TMP:-}"
_add_temp "${TMPDIR:-}"
_add_temp "${LOCALAPPDATA:-}/Temp"
_add_temp "/tmp"

# 1) Repo cargo target/ — primary multi-hundred-GB offender.
wipe_path "$REPO_ROOT/target" "repo cargo target/"

# 1b) zeroclaw-test container target dir (AGENTS.md test command). Its
# CARGO_TARGET_DIR is set inside the container, never in this shell.
wipe_path "$REPO_ROOT/target-docker" "zeroclaw-test target-docker/"

# 1c) The binary build-cli-local.sh copies out of its target volume.
wipe_path "$REPO_ROOT/target-out" "build-cli-local target-out/"

# 2–4) Agent/build temps under %TEMP%.
for tmp in "${_temp_roots[@]+"${_temp_roots[@]}"}"; do
  wipe_path "$tmp/zc-cargo-home" "temp zc-cargo-home"
  wipe_path "$tmp/zeroclaw" "temp zeroclaw/"
  # zc-* scripts/logs/dirs (zc-check.ps1, zc-docker-*.sh, …).
  # Nullglob: skip the literal glob when nothing matches.
  shopt -s nullglob
  for path in "$tmp"/zc-*; do
    base="$(basename "$path")"
    # zc-cargo-home already handled; avoid double message.
    [ "$base" = "zc-cargo-home" ] && continue
    wipe_path "$path" "temp $base"
  done
  shopt -u nullglob
done

# 5) Named volumes holding cargo's target dir and cargo home (`volume` mode
# of scripts/dev/test-workspace.sh and build-cli-local.sh). Checked on every
# host: --gate and ZC_CARGO_STORE=volume use them anywhere.
if command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
  for volume in "$ZC_VOLUME_TEST_TARGET" "$ZC_VOLUME_CARGO_HOME" "$ZC_VOLUME_BUILD_TARGET"; do
    docker volume inspect "$volume" >/dev/null 2>&1 || continue
    echo "==> remove docker volume: $volume"
    if ! docker volume rm "$volume" >/dev/null; then
      echo "error: failed to remove docker volume $volume (a running container still uses it?)" >&2
      exit 1
    fi
    removed_any=1
  done
fi

# 5b) Kiri host: docker runs inside the WSL distro `kiri`, whose disk is a
# sparse vhdx (%LOCALAPPDATA%\Kiri\wsl\kiri\ext4.vhdx). Freed blocks inside
# the ext4 only return to NTFS after fstrim, so without this the space the
# volumes/temps just freed stays allocated. Mirrors C:\tools\clean_kiri.ps1
# (docker prune + fstrim); this script only trims, never prunes.
# Convert %LOCALAPPDATA% to a bash path (same as _add_temp) so the vhdx
# existence check does not depend on the shell's native path handling.
_kiri_local="${LOCALAPPDATA:-}"
if [ -n "$_kiri_local" ] && command -v cygpath >/dev/null 2>&1; then
  _kiri_local="$(cygpath -u "$_kiri_local" 2>/dev/null || printf '%s' "${LOCALAPPDATA:-}")"
fi
if [ -n "${LOCALAPPDATA:-}" ] \
  && [ -e "$_kiri_local/Kiri/wsl/kiri/ext4.vhdx" ] \
  && command -v wsl >/dev/null 2>&1; then
  echo "==> Kiri host: fstrim -v / (returns freed vhdx blocks to NTFS)"
  if wsl -d kiri -u root fstrim -v / >/dev/null 2>&1; then
    removed_any=1
  else
    echo "    (fstrim failed; run C:\\tools\\clean_kiri.ps1 to reclaim)" >&2
  fi
fi

# Host npm cache used only as a Windows sandbox workaround during web build.
wipe_path "$REPO_ROOT/.cache/npm" "repo .cache/npm"
if [ -d "$REPO_ROOT/.cache" ] && [ -z "$(find "$REPO_ROOT/.cache" -mindepth 1 -print -quit 2>/dev/null)" ]; then
  rmdir "$REPO_ROOT/.cache" 2>/dev/null || true
fi

# Cursor sandbox CARGO_TARGET_DIR (separate from repo target/; can be huge).
if [ -n "${CARGO_TARGET_DIR:-}" ] && [ -e "$CARGO_TARGET_DIR" ]; then
  case "$CARGO_TARGET_DIR" in
    *cursor-sandbox-cache*|*cargo-target*|*/target)
      wipe_path "$CARGO_TARGET_DIR" "sandbox CARGO_TARGET_DIR"
      ;;
  esac
fi

# Named cargo-target dirs under cursor-sandbox-cache only (not the whole cache).
for tmp in "${_temp_roots[@]+"${_temp_roots[@]}"}"; do
  sandbox="$tmp/cursor-sandbox-cache"
  [ -d "$sandbox" ] || continue
  while IFS= read -r -d '' path; do
    wipe_path "$path" "sandbox cargo-target"
  done < <(find "$sandbox" -type d -name 'cargo-target' -print0 2>/dev/null || true)
done

if [ "$removed_any" -eq 0 ]; then
  echo "==> nothing to reclaim (target/ and zc-* temps already gone)"
else
  echo "==> disk reclaim complete (dist/bin kept; Docker images untouched)"
fi
