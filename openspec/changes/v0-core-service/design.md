# Design

## Context

`nixpkgs-notifier` starts as a greenfield repository containing only `README.md` and `assets/icon.svg` (see `proposal.md` for motivation). The v0 service must compile reproducibly inside a pure Nix derivation, run continuously as either a NixOS system service or a Home Manager user service, accept watched items from a local CLI and HTTP clients, and lay down an HTTP JSON contract that a v1 web dashboard can use without backend redesign.

## Goals / Non-Goals

**Goals:**
- Ship one Rust binary (`nixpkgs-notifier`) providing both the `serve` daemon and the `add`, `list`, `remove`, and `events` CLI subcommands.
- Keep Nix builds deterministic and fast without build-time database connections or OpenSSL C-toolchain dependencies.
- Keep GitHub polling well within unauthenticated and token-authenticated rate limits through `ETag` conditional requests and channel branch `HEAD` caching.
- Share one Nix option schema across `nixosModules.default` and `homeManagerModules.default` while keeping secrets out of `/nix/store`.

**Non-Goals:**
- Web dashboard HTML/UI rendering (deferred to v1).
- Two-way Discord Gateway bot commands (deferred).
- OCI/Docker image flake output (deferred).
- Multi-user authentication or public internet exposure of the HTTP API in v0 (the server binds to `127.0.0.1:8787` by default).

## Decisions

### 1. Single Rust crate with `axum`, `reqwest` (`rustls-tls`), `rusqlite`, and `clap`
- **Choice**: Use `tokio` + `axum` for the local HTTP server, `reqwest` with `rustls-tls` for GitHub and Discord HTTPS calls, `rusqlite` (linking `pkgs.sqlite` in Nix and usable via `pkg-config`) wrapped in a dedicated database helper, and `clap` derive for CLI argument parsing.
- **Rationale**: `rustls-tls` eliminates OpenSSL header and cross-compilation friction in Nix derivations. `rusqlite` uses plain SQL strings checked by unit tests instead of `sqlx` compile-time macros, so `pkgs.rustPlatform.buildRustPackage` needs no live SQLite database or offline `.sqlx` query cache at build time.
- **Alternatives considered**:
  - `sqlx` with compile-time `query!` macros: rejected because `.sqlx` offline metadata adds churn during schema changes and offers little benefit over tested queries in a three-table SQLite schema.
  - Separate daemon and CLI binaries: rejected because one binary simplifies Nix `mainProgram`, PATH installation, and shared request/response types between the HTTP server and CLI client.

### 2. Three-table SQLite schema in WAL mode serving both state and outbox
- **Choice**: Store state in one SQLite file (`state.db`) with `PRAGMA journal_mode = WAL` and `PRAGMA foreign_keys = ON`, using three tables:
  - `watched_items`: `number` (PK), `kind` (`pr` | `issue`), `title`, `html_url`, `state`, `base_ref`, `merge_commit_sha`, `tracks_unstable` (`0` | `1`), `tracking_status` (`active` | `completed`), `etag`, `added_at`, `updated_at`.
  - `milestone_events`: `id` (PK), `item_number` (FK), `milestone` (`issue_closed`, `pr_closed`, `pr_merged`, `pr_nixpkgs_unstable`, `pr_nixos_unstable`), `is_baseline`, `reached_at`, `delivery_status` (`skipped_baseline` | `pending` | `delivered`), `delivery_attempts`, `next_attempt_at`, `last_error`, `delivered_at`, with `UNIQUE(item_number, milestone)`.
  - `branch_heads`: `branch` (PK: `nixpkgs-unstable`, `nixos-unstable`), `head_sha`, `etag`, `checked_at`.
- **Rationale**: The `UNIQUE(item_number, milestone)` constraint guarantees notification idempotency at the storage layer. Using `milestone_events` as both the persistent webhook outbox and the historical event log satisfies `GET /api/v1/events` and future web UI history views without duplicate tables.
- **Alternatives considered**:
  - In-memory retry queue for webhook notifications: rejected because a daemon restart during a network outage would drop pending notifications.

### 3. Two-tier GitHub polling with `ETag` caching and lightweight `compare` queries
- **Choice**:
  1. Resolve new inputs via `GET /repos/NixOS/nixpkgs/issues/{number}`. If the response contains `pull_request`, fetch `GET /repos/NixOS/nixpkgs/pulls/{number}` for `base.ref`, `merged_at`, and `merge_commit_sha`. Set `tracks_unstable = 1` only when `base.ref` is `master`, `staging`, or `staging-next`.
  2. On each poll tick (default 300 seconds), poll open issues via `issues/{number}` and unmerged PRs via `pulls/{number}` with `If-None-Match`. GitHub does not deduct rate-limit quota on `304 Not Modified`.
  3. Poll `GET /repos/NixOS/nixpkgs/git/ref/heads/nixpkgs-unstable` and `nixos-unstable` with `If-None-Match`. Run ancestor checks only for unreached unstable channels on merged PRs when that channel `head_sha` changed since the previous cycle (or when the PR newly transitioned to merged).
  4. Check ancestry with `GET /repos/NixOS/nixpkgs/compare/{branch}...{merge_commit_sha}?per_page=1&page=2`. `per_page=1&page=2` instructs GitHub to omit the `files` array and return at most one commit entry while still returning `status` (`behind` or `identical` means the commit is present in `{branch}`).
- **Rationale**: `NixOS/nixpkgs` diffs between `master` and `nixos-unstable` span thousands of files. Omitting `files` keeps payloads under a few kilobytes, and caching channel `HEAD` SHAs eliminates compare calls during the many hours each day when Hydra has not advanced a channel.
- **Alternatives considered**:
  - Local shallow `git` clone of `NixOS/nixpkgs`: rejected because maintaining even a bare/blobless nixpkgs clone requires gigabytes of disk and periodic `git fetch` bandwidth compared to kilobyte REST calls.
  - Scraping `nixpk.gs/pr-tracker.html`: rejected because scraping third-party HTML is brittle compared to calling the documented GitHub Compare API directly.

### 4. `Notifier` trait with Discord webhook implementation in v0
- **Choice**: Define an internal async `Notifier` trait (`send_milestone(&self, item: &WatchedItem, event: &MilestoneEvent) -> Result<(), NotifyError>`) with a `DiscordWebhookNotifier` implementation in v0. Honor Discord `Retry-After` headers on HTTP 429 and exponential backoff (capped at 1 hour) on HTTP 5xx or transport errors.
- **Rationale**: Isolating delivery behind a trait keeps the poller and outbox independent of Discord specifics, making future `ntfy` or Discord bot adapters additive changes.

### 5. Shared Nix options file with systemd `LoadCredential` on NixOS
- **Choice**: Place all shared option definitions in `nix/shared-options.nix` as a helper function `{ lib, defaultPackage }: ...` returning the `services.nixpkgs-notifier` option set (`enable`, `package`, `listenAddress`, `pollInterval`, `discordWebhookUrlFile`, `githubTokenFile`, `watch`).
  - `nix/nixos-module.nix` imports those options and sets `DynamicUser = true` and `StateDirectory = "nixpkgs-notifier"`. It mounts secret files via systemd `LoadCredential` (`discord-webhook` and optional `github-token`) so the dynamic user can read root-owned `sops-nix` or `agenix` files safely. It also adds `cfg.package` to `environment.systemPackages`.
  - `nix/hm-module.nix` imports the same options and configures `systemd.user.services.nixpkgs-notifier` using `${config.xdg.stateHome}/nixpkgs-notifier/state.db`. It passes user-readable secret file paths to `nixpkgs-notifier serve` and adds `cfg.package` to `home.packages`.
- **Rationale**: Centralizing options in `nix/shared-options.nix` prevents drift between NixOS and Home Manager while letting each module map runtime directories and systemd credential privileges natively to system vs. user units.
- **Alternatives considered**:
  - Passing secrets via `EnvironmentFile` key-value templates: rejected because raw single-value secret files (`discordWebhookUrlFile`, `githubTokenFile`) integrate directly with `sops.secrets.<name>.path` and `age.secrets.<name>.path` without extra templating boilerplate.

## Risks / Trade-offs

- **[Unauthenticated GitHub rate limit is 60 requests/hour]** → `githubTokenFile` is strongly recommended in module documentation (raising the limit to 5,000 requests/hour), while `ETag` conditional requests and branch `HEAD` caching allow light watch lists to operate even without a token.
- **[Squash or cherry-pick backports have different commit SHAs across release branches]** → `tracks_unstable` restricts unstable channel ancestry checks to main pipeline branches (`master`, `staging`, `staging-next`) where channel updates fast-forward from `master`, while release-branch PRs complete upon `pr_merged`.
- **[CLI default port mismatch if user changes `listenAddress`]** → Support `--api-url` and `NIXPKGS_NOTIFIER_API_URL` in the CLI (defaulting to `http://127.0.0.1:8787`), and export `NIXPKGS_NOTIFIER_API_URL` in the NixOS and Home Manager modules when `listenAddress` differs from the default.
