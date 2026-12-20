# Tasks

## 1. Flake DevShell and Rust Workspace Bootstrap

- [x] 1.1 Create `flake.nix` with `devShells.<system>.default` providing `rustc`, `cargo`, `clippy`, `rustfmt`, `pkg-config`, and `sqlite`, and verify `nix develop --command cargo --version` succeeds.
- [x] 1.2 Initialize `Cargo.toml`, `Cargo.lock`, and minimal `src/main.rs` with `tokio`, `axum`, `reqwest` (`rustls-tls`), `rusqlite`, `clap`, `serde`, `serde_json`, `tracing`, and `tracing-subscriber`, and verify `nix develop --command cargo check` succeeds.

## 2. Domain Model and SQLite Persistence

- [x] 2.1 Implement domain types and input parsing (`351234`, `#351234`, and `NixOS/nixpkgs` pull request or issue URLs) with unit tests, and verify `nix develop --command cargo test` passes for valid and rejected inputs.
- [x] 2.2 Implement the SQLite storage module (`watched_items`, `milestone_events`, and `branch_heads` migrations, WAL configuration, item queries, deduplicated milestone insertion, and outbox retry updates) with unit tests, and verify `nix develop --command cargo test` passes.

## 3. GitHub Client and Polling Engine

- [x] 3.1 Implement the GitHub REST client (`issues/{number}`, `pulls/{number}`, `git/ref/heads/{branch}`, and `compare/{branch}...{sha}?per_page=1&page=2` with `ETag` conditional requests and optional token file loading) with mocked HTTP unit tests, and verify `nix develop --command cargo test` passes.
- [x] 3.2 Implement initial baseline milestone evaluation and periodic poll cycles (issue closure, PR closure vs. merge, release-branch completion vs. unstable-channel tracking, and cached channel HEAD skip checks) with unit tests, and verify `nix develop --command cargo test` passes.

## 4. Discord Webhook Outbox Notifier

- [x] 4.1 Implement the `Notifier` trait, `DiscordWebhookNotifier` embed payload builder, and outbox delivery worker with HTTP 429 `Retry-After` and exponential backoff handling, and verify mocked webhook delivery and deduplication tests pass with `nix develop --command cargo test`.

## 5. HTTP Ingestion API and CLI Client

- [x] 5.1 Implement the `axum` HTTP JSON routes (`POST /api/v1/items`, `GET /api/v1/items`, `DELETE /api/v1/items/{number}`, `GET /api/v1/events`, and `GET /api/v1/health`) plus startup seeding for configured `watch` items, and verify route handler tests pass with `nix develop --command cargo test`.
- [x] 5.2 Implement `clap` CLI subcommands (`serve`, `add`, `list`, `remove`, and `events`) with `--api-url` and `NIXPKGS_NOTIFIER_API_URL` support, document CLI commands and HTTP endpoints in `README.md`, and verify `nixpkgs-notifier --help` and CLI client tests pass.

## 6. Nix Package and Shared NixOS / Home Manager Modules

- [x] 6.1 Add `packages.<system>.default` using `pkgs.rustPlatform.buildRustPackage` in `flake.nix`, and verify `nix build` produces `result/bin/nixpkgs-notifier`.
- [x] 6.2 Create `nix/shared-options.nix`, `nix/nixos-module.nix` (using `DynamicUser`, `StateDirectory`, and systemd `LoadCredential`), and `nix/hm-module.nix` (using `systemd.user.services` and XDG state storage), expose `nixosModules.default` and `homeManagerModules.default` in `flake.nix`, document module usage in `README.md`, and verify module evaluation checks pass via `nix flake check`.

## 7. End-to-End Integration Verification

- [x] 7.1 Add an end-to-end integration test exercising daemon startup, CLI ingestion, poll transition detection, and Discord webhook dispatch against local mock HTTP servers, and verify `nix develop --command cargo clippy --all-targets -- -D warnings`, `nix flake check`, and `nix build` all succeed.
