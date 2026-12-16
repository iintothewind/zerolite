# shellcheck shell=bash
# Host detection shared by the Docker-driven dev scripts. Source it; it only
# defines functions and variables, and is safe before `set -euo pipefail`.
#
#   ZC_HOST_KIND        gitbash | wsl | linux | macos | other
#   zc_docker_path P    P as a `docker run -v` bind source on this host
#   zc_cargo_store P    volume | bind: where cargo's target dir and cargo
#                       home go for a container that mounts repo root P
#
# Why it exists: Git Bash names the repo `/c/Users/…`, but Docker Desktop
# only resolves `C:/Users/…`. With MSYS path conversion off (required, or
# `-w /build` turns into a host path) a `/c/…` bind source silently mounts an
# empty directory inside the Docker VM. Linux and macOS paths pass through.

zc_host_kind() {
  case "$(uname -s 2>/dev/null || true)" in
    MINGW*|MSYS*|CYGWIN*) echo gitbash ;;
    Darwin) echo macos ;;
    Linux)
      # Env vars, not /proc/…/osrelease: containers on Docker Desktop's WSL2
      # backend report a "microsoft" kernel too.
      if [ -n "${WSL_DISTRO_NAME:-}${WSL_INTEROP:-}" ]; then
        echo wsl
      else
        echo linux
      fi
      ;;
    *) echo other ;;
  esac
}

ZC_HOST_KIND="$(zc_host_kind)"

zc_docker_path() {
  if [ "$ZC_HOST_KIND" = gitbash ]; then
    cygpath -m "$1"
  else
    printf '%s\n' "$1"
  fi
}

if [ "$ZC_HOST_KIND" = gitbash ]; then
  # Keep container paths (`/build`, `/work/<rel>`) verbatim in docker args.
  export MSYS_NO_PATHCONV=1
  export MSYS2_ARG_CONV_EXCL='*'
fi

# Where a container keeps cargo's target dir and cargo home: `bind` (a host
# directory under the mounted repo / temp dir) or `volume` (Docker named
# volumes, on the Docker VM's own disk).
#
# Why it exists: a bind mount that crosses into a VM is slow for small files.
# Docker Desktop on Windows serves `C:\…` through 9p (drvfs): creating and
# reading 2000 small files measured ~200x slower than the container's own
# filesystem, and `target/` is tens of thousands of them. WSL reaches
# `/mnt/<drive>` through the same 9p; macOS Docker Desktop shares through
# virtiofs, also far slower than the VM disk. A native Linux bind mount, and a
# WSL repo on its ext4, run at disk speed, so they keep plain directories.
# `ZC_CARGO_STORE=volume|bind` overrides the choice.
zc_cargo_store() {
  case "${ZC_CARGO_STORE:-}" in
    volume|bind) echo "$ZC_CARGO_STORE"; return 0 ;;
    "") ;;
    *) echo "ZC_CARGO_STORE must be 'volume' or 'bind', not '$ZC_CARGO_STORE'" >&2; return 1 ;;
  esac
  case "$ZC_HOST_KIND" in
    gitbash|macos) echo volume ;;
    wsl)
      case "$1" in
        /mnt/[A-Za-z]|/mnt/[A-Za-z]/*) echo volume ;;
        *) echo bind ;;
      esac
      ;;
    *) echo bind ;;
  esac
}

# Named volumes the dev scripts create in `volume` mode. Docker-global, so
# every checkout on one machine shares them; cargo's own lock serializes two
# runs on one target volume. scripts/dev/reclaim-cargo-disk.sh removes them.
ZC_VOLUME_TEST_TARGET=zeroclaw-test-target
ZC_VOLUME_CARGO_HOME=zeroclaw-cargo-home
ZC_VOLUME_BUILD_TARGET=zeroclaw-build-target
