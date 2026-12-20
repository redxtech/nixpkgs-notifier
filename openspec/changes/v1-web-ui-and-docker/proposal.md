# Proposal

## Why

Managing watched `NixOS/nixpkgs` pull requests and issues exclusively from a terminal requires CLI access on the host, and deploying the service outside NixOS or Home Manager hosts benefits from a ready-to-run container image. Adding an embedded web dashboard and a Nix-built Docker image lets users manage watched items and inspect milestone history from any browser and deploy the daemon in standard container runtimes.

## What Changes

- Embed a responsive web dashboard directly inside the `nixpkgs-notifier` binary (`GET /` and `/assets/*`) for adding pull requests and issues, filtering active and completed watched items, removing items, triggering an immediate poll cycle, and viewing the milestone event log.
- Extend the HTTP JSON API with `POST /api/v1/poll` and add a matching `nixpkgs-notifier poll` CLI subcommand to run an on-demand GitHub poll and webhook outbox flush.
- Add `packages.<system>.dockerImage` on Linux systems in `flake.nix` using `pkgs.dockerTools.buildLayeredImage`, configured with TLS root certificates, a `/data` volume for SQLite state, `0.0.0.0:8787` container listen defaults, and runtime secret-file configuration.

## Capabilities

### New Capabilities
- `web-dashboard`: Compile-time embedded browser UI served by the daemon for ingesting `NixOS/nixpkgs` items, viewing milestone progress across watched items, removing items, triggering manual polls, and inspecting the milestone event log.

### Modified Capabilities
- `ingestion-api`: Add `POST /api/v1/poll` and the `nixpkgs-notifier poll` CLI subcommand for triggering an immediate poll cycle and returning poll summary counts.
- `nix-packaging`: Add `packages.<system>.dockerImage` on Linux systems (`x86_64-linux` and `aarch64-linux`) built with `pkgs.dockerTools.buildLayeredImage` and include embedded web and icon assets in the package source filter.

## Impact

- **Rust binary**: New `src/web.rs` module and `web/` frontend assets (`web/index.html`, `web/styles.css`, `web/app.js`) embedded at compile time with zero extra Cargo dependencies, plus `POST /api/v1/poll` in `src/api.rs` and `poll` in `src/cli.rs`.
- **Nix flake**: Updated `cleanSourceWith` filter (`web/` and `assets/`) and new `packages.<system>.dockerImage` output and container build check on Linux systems in `flake.nix`.
- **Documentation**: Updated `README.md` covering web dashboard usage, `POST /api/v1/poll` / `nixpkgs-notifier poll`, and Docker container deployment.
