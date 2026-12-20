# Design

## Context

`nixpkgs-notifier` v1 tracks `NixOS/nixpkgs` items with hardcoded `nixpkgs-unstable` and `nixos-unstable` milestone enum variants and integer primary keys (`number`). Extending the service to multi-repository tracking, custom promotion branches, selectable notification triggers, and full four-surface configuration (TOML file, env vars, CLI flags, and Nix options) requires generalizing item identity, branch milestones, and config resolution while keeping zero-config startup identical to v1.

## Goals / Non-Goals

**Goals:**
- Resolve configuration cleanly in precedence order `CLI flags > environment variables > TOML config file > built-in NixOS/nixpkgs defaults`.
- Support watching items from multiple repositories simultaneously in one SQLite database (`UNIQUE(repo COLLATE NOCASE, number)`), while migrating any existing v0/v1 SQLite database in place.
- Parameterize branch milestones (`Milestone::PrBranch(String)` stored as `"branch:<name>"`, accepting legacy `"pr_nixpkgs_unstable"` / `"pr_nixos_unstable"` strings) and record muted milestones as `DeliveryStatus::SkippedDisabled`.
- Generate non-secret TOML configuration from shared NixOS and Home Manager module options while keeping secret files (`discordWebhookUrlFile`, `githubTokenFile`) runtime-only.

**Non-Goals:**
- Per-repository webhook URLs (all enabled events dispatch to the configured notifier sink in this change).
- Non-GitHub forges (GitLab/Gitea API clients remain out of scope).

## Decisions

### 1. Layered `Config` loader (`src/config.rs`) with `Option<T>` CLI/env overrides
- **Choice**: Define `FileConfig` (`serde::Deserialize` via `toml = "0.8"`) and `AppConfig` (validated runtime config). On `ServeArgs`, change overridable fields (`listen`, `db_path`, `poll_interval_secs`, `discord_webhook_url_file`, `github_token_file`, `default_repo`, `branches`, `base_branches`, `events`) to `Option<T>` without `clap` `default_value` attributes, and read CLI vs. `std::env::var` explicitly (or via `clap` `env` where `clap` resolves CLI > env into `Some(...)`, falling back to `FileConfig`, then built-in defaults).
- **Rationale**: Prevents `clap` defaults from masking values set in `config.toml` while preserving full `CLI > env > TOML > defaults` precedence.
- **Default rule resolution**:
  - `default_repo` defaults to `"NixOS/nixpkgs"`.
  - For `default_repo`: if `branches` is unset, default to `["nixpkgs-unstable", "nixos-unstable"]` when `default_repo` is `NixOS/nixpkgs` (case-insensitive) and `[]` otherwise. If `base_branches` is unset, default to `["master", "staging", "staging-next"]` when `default_repo` is `NixOS/nixpkgs` and `["*"]` otherwise.
  - For entries in `[repos."owner/name"]`: `branches` defaults to `[]`, `base_branches` defaults to `["*"]` (or `["master", "staging", "staging-next"]` if `owner/name` is `NixOS/nixpkgs`), and `events` inherits top-level `events`.
  - For ad-hoc watched repositories not listed in `[repos]`: `branches = []` and global `events`.

### 2. Multi-repo SQLite schema (`id` surrogate PK + `UNIQUE(repo COLLATE NOCASE, number)`) with automatic v1 upgrade
- **Choice**:
  - `watched_items`: `id INTEGER PRIMARY KEY AUTOINCREMENT`, `repo TEXT NOT NULL COLLATE NOCASE`, `number INTEGER NOT NULL`, `kind`, `title`, `html_url`, `state`, `base_ref`, `merge_commit_sha`, `tracks_branches INTEGER NOT NULL DEFAULT 0`, `tracking_status`, `etag`, `added_at`, `updated_at`, `UNIQUE(repo, number)`.
  - `milestone_events`: `id INTEGER PRIMARY KEY AUTOINCREMENT`, `item_id INTEGER NOT NULL REFERENCES watched_items(id) ON DELETE CASCADE`, `milestone TEXT NOT NULL` (no fixed branch `CHECK` list), `is_baseline`, `reached_at`, `delivery_status` (`skipped_baseline` | `skipped_disabled` | `pending` | `delivered`), `delivery_attempts`, `next_attempt_at`, `last_error`, `delivered_at`, `UNIQUE(item_id, milestone)`.
  - `branch_heads`: `repo TEXT NOT NULL COLLATE NOCASE`, `branch TEXT NOT NULL`, `head_sha`, `etag`, `checked_at`, `PRIMARY KEY(repo, branch)`.
  - On `Database::open`, inspect `PRAGMA table_info(watched_items)`: if an existing v1 table lacks the `repo` column, migrate rows inside a transaction setting `repo = 'NixOS/nixpkgs'` and converting `pr_nixpkgs_unstable` / `pr_nixos_unstable` milestones to `branch:nixpkgs-unstable` / `branch:nixos-unstable`.
- **Rationale**: `COLLATE NOCASE` prevents case-variant duplicates (`nixos/nixpkgs` vs `NixOS/nixpkgs`), and migrating legacy v1 tables avoids breaking existing local state files.

### 3. Dynamic `target_branches` on `WatchedItemSummary` and `GET /api/v1/config`
- **Choice**: Include `repo: String` on `WatchedItem` and `EventLogEntry`, attach `target_branches: Vec<String>` to `WatchedItemSummary` (computed from the repo's configured rule when `item.tracks_branches` is true, or `[]` when false), and expose `GET /api/v1/config` returning `PublicConfigResponse`.
- **Rationale**: The web dashboard and CLI render each item's exact configured branch stages directly from `target_branches` without duplicating base-branch matching rules in JavaScript.

### 4. Shared Nix TOML generation via `pkgs.formats.toml`
- **Choice**: Extend `nix/shared-options.nix` with `configFile`, `defaultRepo`, `branches`, `baseBranches`, `events`, and `repos` (submodule `{ branches, baseBranches, events }`), plus a `mkConfigFile pkgs cfg` helper using `(pkgs.formats.toml { }).generate "nixpkgs-notifier.toml"` when `cfg.configFile == null`. Pass `--config` alongside runtime `--discord-webhook-url-file` and `--github-token-file`.
- **Rationale**: Keeps NixOS and Home Manager option definitions in one file and ensures secrets remain strictly outside `/nix/store`.

## Risks / Trade-offs

- **[Branch names containing `/` in GitHub REST URLs]** → Encode individual path segments for `git/ref/heads/{branch}` and encode the full ref in `compare/{branch}...{sha}` so branches such as `release/2.0` work reliably.
- **[Changing `branches` in config while a merged PR is already active]** → Computing completion against the repository's current `target_branches` in `Poller::poll_cycle` lets newly added target branches be checked on the next cycle cleanly.
