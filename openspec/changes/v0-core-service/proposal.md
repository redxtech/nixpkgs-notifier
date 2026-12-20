# Proposal

## Why

Tracking when a `NixOS/nixpkgs` pull request merges and lands in `nixpkgs-unstable` or `nixos-unstable`, or when a `NixOS/nixpkgs` issue closes, currently requires repeated manual checks on GitHub or web trackers. A self-hosted background daemon removes manual polling and sends timely alerts when upstream fixes or package updates reach usable channels.

## What Changes

- Build a single-binary Rust application (`nixpkgs-notifier`) backed by SQLite that runs both the polling daemon and the local CLI client.
- Add automatic GitHub tracking for `NixOS/nixpkgs` pull requests (`merged`, `nixpkgs-unstable`, `nixos-unstable`, `closed`) and issues (`closed`). Include baseline detection when a user adds an item after earlier milestones already occurred.
- Expose a local HTTP JSON API for adding, listing, and removing watched items and reading milestone history, paired with CLI subcommands (`serve`, `add`, `list`, `remove`, `events`) that call the API.
- Send deduplicated milestone notifications to a configured Discord webhook URL using structured embeds.
- Package the project in `flake.nix` with `packages.<system>.default`, `devShells.<system>.default`, `nixosModules.default`, and `homeManagerModules.default`, sharing common module options from one shared Nix file and loading secrets from runtime file paths.
- Explicitly defer the web dashboard UI, Discord bot ingestion, and OCI/Docker container outputs to post-v0 changes.

## Capabilities

### New Capabilities
- `item-tracking`: Resolving `NixOS/nixpkgs` pull requests and issues, caching GitHub metadata and channel branch heads, evaluating lifecycle and channel propagation milestones, and retiring completed watched items.
- `ingestion-api`: Local HTTP JSON API endpoints and CLI subcommands for adding, listing, and removing watched items and inspecting recorded milestone events.
- `webhook-notifications`: Persistent notification outbox, per-milestone deduplication, retry backoff, and Discord webhook embed formatting and delivery.
- `nix-packaging`: Nix flake package, development shell, shared Nix module options file, and NixOS and Home Manager service modules with runtime secret-file loading.

### Modified Capabilities
<!-- None: greenfield repository with no existing specifications. -->

## Impact

- **New Rust workspace/crate**: `Cargo.toml`, `Cargo.lock`, and `src/` implementing the CLI, HTTP server, SQLite persistence layer, GitHub API client, poller loop, and Discord webhook notifier.
- **External APIs**: Outbound HTTPS requests to the GitHub REST API (`api.github.com/repos/NixOS/nixpkgs/...`) and a configured Discord webhook endpoint.
- **Local interfaces**: Local HTTP server (default loopback bind) consumed by the CLI now and ready for the future v1 web dashboard.
- **Nix ecosystem**: New `flake.nix`, `flake.lock`, and `nix/` module files (`nix/shared-options.nix`, `nix/nixos-module.nix`, `nix/hm-module.nix`).
