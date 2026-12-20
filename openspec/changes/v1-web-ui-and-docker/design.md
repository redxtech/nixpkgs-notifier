# Design

## Context

`nixpkgs-notifier` v0 already provides the local Axum HTTP JSON API (`/api/v1/items`, `/api/v1/events`, `/api/v1/health`), SQLite WAL persistence, GitHub poller, Discord webhook outbox, and NixOS / Home Manager modules. Building v1 adds an embedded browser dashboard on the same HTTP server and a layered OCI/Docker container output in `flake.nix`.

## Goals / Non-Goals

**Goals:**
- Embed all web dashboard assets (`web/index.html`, `web/styles.css`, `web/app.js`, and `assets/icon.svg`) into the Rust binary at compile time without adding new Cargo dependencies.
- Reuse the existing `/api/v1/*` JSON endpoints directly from browser `fetch` calls and add `POST /api/v1/poll` (serialized with concurrent poll protection) for instant manual refreshes.
- Build a minimal, reproducible Linux container tarball (`packages.<system>.dockerImage`) via `pkgs.dockerTools.buildLayeredImage` without requiring KVM during Nix builds.

**Non-Goals:**
- Heavy frontend Node/Bun build toolchains in `flake.nix` (vanilla semantic HTML, modern CSS variables, and clean ES module JavaScript keep `nix build` single-derivation and fast).
- Multi-tenant login or session management (v1 targets self-hosted personal or Tailscale/LAN usage).

## Decisions

### 1. Compile-time asset embedding via `include_str!` / `include_bytes!` in `src/web.rs`
- **Choice**: Store frontend files in `web/index.html`, `web/styles.css`, and `web/app.js` alongside `assets/icon.svg`, embed them via `include_str!` inside `src/web.rs`, and attach `GET /`, `GET /assets/styles.css`, `GET /assets/app.js`, and `GET /assets/icon.svg` to `api::build_router`.
- **Rationale**: Requires zero new crates in `Cargo.lock`, preserves single-binary deployment across NixOS, Home Manager, and scratch Docker images, and sets explicit `Content-Type` and `Cache-Control: no-cache` headers.
- **Alternatives considered**:
  - Separate SPA build step (`npm`/`bun` fixed-output derivation): rejected because a focused monitoring dashboard needs no bundler dependency graph or second Nix fixed-output hash.

### 2. Serialized `POST /api/v1/poll` via a poll mutex inside `Poller`
- **Choice**: Guard `Poller::poll_cycle` with an internal `tokio::sync::Mutex<()>` so overlapping background timer ticks and manual `POST /api/v1/poll` requests serialize cleanly without racing on `ETag` or branch `HEAD` updates, and expose `trigger_poll` on `ItemService` returning `PollCycleReport` (`Serialize`/`Deserialize`).
- **Rationale**: Prevents concurrent poll requests from issuing duplicate GitHub queries while allowing instant interactive polling from both the web UI and `nixpkgs-notifier poll`.

### 3. KVM-free layered container image via `pkgs.dockerTools.buildLayeredImage`
- **Choice**: Add `packages.<system>.dockerImage` for `x86_64-linux` and `aarch64-linux` using `pkgs.dockerTools.buildLayeredImage` with `contents = [ pkg pkgs.cacert ]`, `extraCommands` creating `data` (`0777`) and `tmp` (`1777`) directories without VM/KVM `fakeRootCommands`, and OCI config:
  - `Entrypoint = [ "${pkg}/bin/nixpkgs-notifier" ]`, `Cmd = [ "serve" ]`
  - `Env`: `NIXPKGS_NOTIFIER_LISTEN=0.0.0.0:8787`, `NIXPKGS_NOTIFIER_DB_PATH=/data/state.db`, `SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt`
  - `ExposedPorts = { "8787/tcp" = { }; }`, `Volumes = { "/data" = { }; }`
- **Rationale**: `0.0.0.0:8787` inside the container allows standard `-p 8787:8787` port publishing to reach the web UI immediately, while `extraCommands` builds inside standard sandboxed Nix builders without `/dev/kvm`.

## Risks / Trade-offs

- **[`cleanSourceWith` omitting new `web/` or `assets/` directories during `nix build`]** → Update `mkPackage`'s source filter in `flake.nix` to include `web` / `web/*` and `assets` / `assets/*` and verify via `nix flake check` and `nix build .#dockerImage`.
- **[Container listening on `0.0.0.0:8787`]** → Document binding host loopback (`-p 127.0.0.1:8787:8787`) when running Docker on hosts with public network interfaces.
