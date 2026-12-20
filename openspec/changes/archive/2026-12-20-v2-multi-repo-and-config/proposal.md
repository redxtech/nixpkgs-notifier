# Proposal

## Why

Users often track pull requests and issues across repositories beyond `NixOS/nixpkgs` (such as `nix-community/home-manager` or application repositories), track custom promotion branches, or prefer notifications only for specific milestones (such as `nixos-unstable` without earlier merge pings). Adding unified multi-repository, branch, and event configuration while preserving the `NixOS/nixpkgs` defaults makes the service flexible without adding setup burden for the default workflow.

## What Changes

- Support watching multiple GitHub repositories in a single daemon instance, resolving bare numbers (`351234` or `#351234`) against a configurable `default_repo` (default `NixOS/nixpkgs`) and resolving `owner/repo#123` or any GitHub pull request or issue URL against its target repository.
- Generalize downstream branch tracking from hardcoded `nixpkgs-unstable` and `nixos-unstable` variants to configurable branch lists (`branches` and `base_branches`, defaulting to `["nixpkgs-unstable", "nixos-unstable"]` and `["master", "staging", "staging-next"]` for `NixOS/nixpkgs`, plus per-repository overrides under `repos.<owner/repo>`).
- Add configurable notification event triggers (`events`, defaulting to `["pr_merged", "pr_branch", "pr_closed", "issue_closed"]`, with support for branch-specific filters such as `branch:nixos-unstable`) so muted milestones record progress as `skipped_disabled` without sending webhooks.
- Support configuring all daemon options through a TOML config file (`--config` / `NIXPKGS_NOTIFIER_CONFIG`), environment variables, CLI flags, and shared NixOS / Home Manager module options (`CLI flags > environment variables > TOML config file > built-in defaults`).
- Update SQLite identity to `(repo, number)`, expose `GET /api/v1/config` and `DELETE /api/v1/items/{owner}/{repo}/{number}`, and update CLI, Discord embeds, and the web dashboard to display repository names and dynamic branch pipelines.

## Capabilities

### New Capabilities
- `configuration`: Layered configuration loading and validation across TOML files, environment variables, CLI flags, and per-repository branch and notification-event rules with `NixOS/nixpkgs` defaults.

### Modified Capabilities
- `item-tracking`: Multi-repository item resolution (`owner/repo#number` and arbitrary GitHub URLs), parameterized target branch ancestry tracking, and configurable base-branch matching.
- `ingestion-api`: Multi-repository item responses, `GET /api/v1/config`, `DELETE /api/v1/items/{owner}/{repo}/{number}`, and multi-repo `remove` targets in the CLI.
- `webhook-notifications`: Configurable event trigger filtering (`skipped_disabled` when muted) and multi-repository Discord embed formatting.
- `web-dashboard`: Dynamic branch pipeline rendering, repository badges, configuration-aware placeholders, and multi-repository item deletion.
- `nix-packaging`: Shared NixOS and Home Manager options for `configFile`, `defaultRepo`, `branches`, `baseBranches`, `events`, and `repos` rendered to non-secret TOML configuration.

## Impact

- **Dependencies**: Add `toml` crate to `Cargo.toml` and `Cargo.lock`.
- **Core Rust modules**: New `src/config.rs`, updated `src/domain.rs`, `src/db.rs` (multi-repo `(repo, number)` schema + v0/v1 SQLite migration), `src/github.rs`, `src/poller.rs`, `src/notifier.rs`, `src/api.rs`, `src/cli.rs`, and `src/main.rs`.
- **Frontend & Nix**: Updated `web/index.html`, `web/styles.css`, `web/app.js`, `nix/shared-options.nix`, `nix/nixos-module.nix`, `nix/hm-module.nix`, and `README.md`.
