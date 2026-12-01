# shellcheck shell=bash
# Host detection shared by the Docker-driven dev scripts. Source it; it only
# defines functions and variables, and is safe before `set -euo pipefail`.
#
#   ZC_HOST_KIND        gitbash | wsl | linux | macos | other
#   zc_docker_path P    P as a `docker run -v` bind source on this host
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
