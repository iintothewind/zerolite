# Build Runbook: CLI Binary, Locally (Docker cross-compile)

Builds the `zeroclaw` CLI on your own machine, by default Linux arm64 for on-device testing (Raspberry Pi, Graviton). It publishes nothing; the CI release path is [`build-cli-binaries.md`](./build-cli-binaries.md).

## Command

```bash
bash scripts/dev/build-cli-local.sh     # Linux / macOS / Git Bash
scripts\dev\build-cli-local.cmd         # Windows PowerShell / cmd
```

| Flag | Effect |
|---|---|
| `--target <triple>` | `aarch64-unknown-linux-gnu` (default) or `x86_64-unknown-linux-gnu` |
| `--image <image>` (or `ZEROCLAW_RUST_IMAGE`) | Build container, default `ghcr.io/iintothewind/zeroclaw-cross-aarch64:bookworm` (recipe `dev/cross/Dockerfile`, published by `.github/workflows/cross-image.yml`): Rust, the aarch64 cross toolchain and Node. Another image works too: without `aarch64-linux-gnu-gcc` the script apt-installs it; the web build needs `node` at the `.nvmrc` major |
| `--skip-web` | Reuse the existing `web/dist`. Only when it was rebuilt in this session |
| `--no-plugins-wasm` | Drop `plugins-wasm-cranelift`, for targets where Cranelift is unavailable (ARM32). Not a release shape: the binary has no WASM plugin host and no `zeroclaw plugin` |

Features are always `embedded-web,plugins-wasm-cranelift,tools-external`, the release shape (`--no-plugins-wasm` drops only the plugin host). `tools-external` carries `web_search_tool`, `text_browser`, `browser*`, `image_gen`, `weather` and `email_*`; without it those tools are compiled out with no runtime error. Output: `dist/bin/<triple>/zeroclaw`; deploy only this path.

Prerequisites: Docker only. Rust, the cross toolchain and Node live in the image; the host needs no `rustup`, `node` or `npm`. A local copy of the default image whose Node major differs from `.nvmrc` (for example one pulled before Node was baked in) is re-pulled once; if it still differs the script stops and names the fix.

## What the script does

All build steps run in one `docker run` of the image, with the repo mounted at `/build`:

1. Runs `npm install` in `web/`, then wipes `web/dist` (keeps `.gitkeep`) and runs `cargo web build` (OpenAPI spec, `openapi-typescript`, Vite). `web/node_modules` is the Docker volume `zeroclaw-web-node-modules`, so the host's own `node_modules` is never touched and npm reinstalls only when `web/package-lock.json` changes; npm's cache is the volume `zeroclaw-npm-cache`. Docker Desktop's NAT resets a share of registry connections, so the install runs first (failing before any compile), with 4 sockets, per-request retries, and up to 5 whole-install attempts that resume from the cache.
2. Runs `cargo clean -p zeroclaw-gateway`, so `include_dir!` re-reads `web/dist`.
3. Compiles: `cargo build --release --locked --target <triple> --features embedded-web,plugins-wasm-cranelift,tools-external --bin zeroclaw`.
4. Asserts the binary contains the `assets/index-*.js` fingerprint named in `web/dist/index.html`, and refuses to collect otherwise. On failure it prints the fingerprints found in the binary and on disk, and writes `dist/bin/<triple>/fingerprint-report.txt`.
5. Copies the binary to `dist/bin/<triple>/` (`scripts/dev/collect-dist.sh`) and prints its sha256.
6. Reclaims compile residue on EXIT (success, failure or interrupt) through `scripts/dev/reclaim-cargo-disk.sh`: repo `target/` and `target-out/`, the `zeroclaw-build-target` volume, `%TEMP%\zc-cargo-home`, `%TEMP%\zeroclaw\`, `%TEMP%\zc-*`, a sandbox `CARGO_TARGET_DIR`, repo `.cache/npm`. Every run is therefore a cold build (10+ minutes). It never runs `docker system prune`, and keeps the two cache volumes (`docker volume rm zeroclaw-web-node-modules zeroclaw-npm-cache` drops them).

Where cargo writes depends on the host (`zc_cargo_store` in `scripts/dev/lib/host-env.sh`; `ZC_CARGO_STORE=volume|bind` overrides). Native Linux and a WSL repo on its ext4 build into repo `target/`. Windows (Git Bash), a WSL repo under `/mnt/<drive>` and macOS build into the Docker volume `zeroclaw-build-target`, mounted over `/build/target`, because a bind mount into the Docker VM is ~200x slower on small files and `target/` is tens of thousands of them; the container then copies the one binary to `target-out/<triple>/release/zeroclaw`, where steps 4 and 5 read it. The build prints which store it uses.

The container builds as root, so `target/` is root-owned. The reclaim step removes it from inside an already-local image (`$ZEROCLAW_RUST_IMAGE`, else the default ghcr image, else `zeroclaw-test`, else `rust:1-bookworm`) and fails loudly when none exists. On a Linux host the container hands the web files it wrote (`web/dist`, the generated `web/src/lib/api-*.ts`, `web/package-lock.json`) back to the calling user. Two runs cannot overlap: the script takes a lock, because each run's reclaim deletes `target/`.

To change Node or Rust in the image: edit `dev/cross/Dockerfile` (`NODE_VERSION` + `NODE_SHA256` together, or the `FROM` tag) and the pinned tag in `.github/workflows/cross-image.yml`, then push to `zerolite`; the workflow republishes `:bookworm`.

Tests, fmt and clippy run through `scripts/dev/test-workspace.sh` (same host rule, volumes `zeroclaw-test-target` and `zeroclaw-cargo-home`). After any of them, run the same reclaim helper (`AGENTS.md`, disk reclaim).

## Why the WebUI goes stale

The pit this script exists for: Rust changes are live on the device, the dashboard still looks like yesterday.

- **`embedded-web` is not a Cargo default feature.** A plain `cargo build --release --bin zeroclaw` does not embed `web/dist`; the gateway serves whatever is on disk at `gateway.web_dist_dir` on the device, and replacing the binary changes nothing in the UI.
- **`include_dir!` freezes `web/dist` at compile time.** A stale `web/dist`, or a gateway crate not rebuilt after it changed, ships the old hashed assets.

So do not:

- hand-roll `docker … cargo build` without `--features embedded-web`;
- replace `cargo web build` with `cd web && npm run build` (it skips the OpenAPI / `openapi-typescript` step);
- deploy a `target/…/zeroclaw` that never passed the fingerprint assert;
- reuse an old file from `dist/bin/` without re-running the script.

## Verify

The script already fingerprints the dashboard. Manual checks:

```bash
file dist/bin/aarch64-unknown-linux-gnu/zeroclaw
# ELF 64-bit LSB pie executable, ARM aarch64, … ld-linux-aarch64.so.1

. scripts/dev/lib/host-env.sh   # Git Bash needs a C:/… bind source
docker run --rm -v "$(zc_docker_path "$PWD")":/build -w /build rust:1-bookworm \
  readelf -V dist/bin/aarch64-unknown-linux-gnu/zeroclaw \
  | grep -oE 'GLIBC_[0-9.]+' | sort -uV | tail -1
# expect: GLIBC_2.34 (Raspberry Pi OS has glibc 2.36+, Ubuntu 24.04 has 2.39)

FP=$(grep -oE 'assets/index-[A-Za-z0-9_-]+\.js' web/dist/index.html | head -1)
strings dist/bin/aarch64-unknown-linux-gnu/zeroclaw | grep -F "$FP"
```

## Deploy to the device

```bash
scp dist/bin/aarch64-unknown-linux-gnu/zeroclaw user@pi:~/zeroclaw.new

# on the device
systemctl stop zeroclaw   # kill alone lets systemd restart the old binary
mkdir -p ~/.cargo/bin
cp ~/zeroclaw.new ~/.cargo/bin/zeroclaw && chmod +x ~/.cargo/bin/zeroclaw
zeroclaw --version
systemctl start zeroclaw
```

Install where `which zeroclaw` resolves (usually `~/.cargo/bin`, **not** `/usr/local/bin`), then hard-refresh the browser. With `embedded-web` there is no separate `web/dist` tree to sync: embedded assets win for `/_app/*` even when `gateway.web_dist_dir` is set (`crates/zeroclaw-gateway/src/static_files.rs`).

## Windows Git Bash and Linux hosts

The same script runs under Windows Git Bash and Linux/macOS bash with no edits: `scripts/dev/lib/host-env.sh` detects the host (`ZC_HOST_KIND`: `gitbash`, `wsl`, `linux`, `macos`) and the build prints it with the mount path as `host: …, docker mount: …`. Under Git Bash it converts the repo path to `C:/…` for `docker run -v` (`cygpath -m`) and sets `MSYS_NO_PATHCONV=1` / `MSYS2_ARG_CONV_EXCL='*'` so `-w /build` is not rewritten to a host path; a Git Bash `/c/…` bind source would mount an empty directory inside the Docker VM. On Linux the container hands written files back to the caller.

Run under Git Bash, never WSL: WSL and Git Bash hand Docker different repo paths. `build-cli-local.cmd` launches Git Bash and clears `CARGO_TARGET_DIR`. The `.sh` re-execs under Git Bash when started from WSL, and unsets `CARGO_TARGET_DIR` so `collect-dist` reads the tree Docker wrote.

## Local vs CI

| | Local (`build-cli-local.sh`) | CI (`build-cli-binaries.md`) |
|---|---|---|
| Trigger | manual | version tag / Actions |
| Base image | `ghcr.io/iintothewind/zeroclaw-cross-aarch64:bookworm` (`rust:1.99.1-bookworm` + cross gcc + Node) | `ubuntu-22.04` |
| arm64 glibc floor | `GLIBC_2.34` | `GLIBC_2.34` |
| Web embed | `embedded-web` + fingerprint assert | `embedded-web` |
| Output | `dist/bin/<triple>/zeroclaw` | GitHub Release `.tar.gz` / `.zip` |

## Failure modes

| Symptom | Cause | Fix |
|---|---|---|
| WebUI unchanged after binary deploy | Built **without** `embedded-web`; device still serves the old `web_dist_dir` | Use `scripts/dev/build-cli-local.sh` only |
| WebUI still stale despite embed | Stale `web/dist`, or gateway not cleaned | Do not use `--skip-web`; let the script wipe, rebuild and `cargo clean -p zeroclaw-gateway` |
| Script: fingerprint assert failed | Embed path broken or stale `web/dist` | Check `--features embedded-web`; read the printed embedded list and `dist/bin/<triple>/fingerprint-report.txt` |
| Container: `working directory … is invalid` | MSYS path rewrite on Git Bash | Use the script, or source `scripts/dev/lib/host-env.sh` before a hand-run `docker run` |
| Container: `ENOENT … /build/web/package.json`, or an empty `/build` | Git Bash `/c/…` path used as the bind source | Use the script; by hand, pass `$(zc_docker_path "$PWD")` from `scripts/dev/lib/host-env.sh` |
| `docker run` mounts an empty or wrong repo | WSL bash, not Git Bash | Use `scripts\dev\build-cli-local.cmd`, or let the `.sh` re-exec under Git Bash |
| `build dir not found: …\cursor-sandbox-cache\…\cargo-target` | Host `CARGO_TARGET_DIR` differs from Docker's `$REPO_ROOT/target` | The script unsets it; `collect-dist` also falls back to repo `target/` |
| `cargo web build` fails | OpenAPI / `openapi-typescript` step | Never substitute `cd web && npm run build` |
| Container: npm `ECONNRESET`, `npm install failed 5 times` | Docker Desktop's network stack keeps resetting registry connections | Re-run: the cache volume keeps every package already fetched, and a completed install in `zeroclaw-web-node-modules` is reused, so this only bites the first run or after a lockfile change |
| Script: `… has node major 'none' but .nvmrc wants N` | `--image` without Node, or the published image predates a `.nvmrc` bump | Pass an image with Node, or bump `NODE_VERSION` in `dev/cross/Dockerfile` and republish |
| `GLIBC_x.y not found` on device | Target glibc older than the floor | Lower the container base glibc; never raise it for a Pi |
| Container: apt `Connection refused (111)` fetching `deb.debian.org` | Docker Desktop's network stack refuses the v4 connect, often after an AAAA-only DNS answer with no IPv6 route | The default image carries the cross toolchain, so apt runs only for a custom `--image`; the script pins IPv4 and retries there |
| Hand-edited `dist/bin/…` differs from `target/…` | Forgot `collect-dist`, or ran an old copy | Re-run the script; trust the printed sha256 |
