# Tasks

## 1. Configuration Model and Multi-Repo Domain Types

- [x] 1.1 Add `toml` to `Cargo.toml`, implement `src/config.rs` (`FileConfig`, `AppConfig`, `RepoRule`, `EventFilter`, `CLI > env > TOML > defaults` resolution, and validation) and multi-repo `src/domain.rs` types (`ParsedInput` with `owner/repo#number` and arbitrary GitHub URLs, `Milestone::PrBranch(String)`, `DeliveryStatus::SkippedDisabled`, `PublicConfigResponse`), and verify unit tests pass with `nix develop --command cargo test`.

## 2. Multi-Repo Storage, GitHub Client, Notifier, and Poller

- [x] 2.1 Update `src/db.rs` for `(repo COLLATE NOCASE, number)` identity, `(repo, branch)` `branch_heads`, `skipped_disabled` delivery status, and automatic v1 schema migration, update `src/github.rs` to take `repo: &str` against `api.github.com/repos/{repo}/...` with slash-safe branch encoding, and verify unit tests pass.
- [x] 2.2 Update `src/poller.rs` to evaluate per-repository `RepoRule` (`branches`, `base_branches`, and `EventFilter`), record muted milestones as `skipped_disabled`, and populate `target_branches` and `PublicConfigResponse`, and verify poller unit tests pass.
- [x] 2.3 Update `src/notifier.rs` embeds to format `{repo}#{number}` and include `nixpk.gs` links only for `NixOS/nixpkgs`, and verify notifier unit tests pass.

## 3. HTTP API, CLI, Web Dashboard, and Nix Modules

- [x] 3.1 Update `src/api.rs`, `src/cli.rs`, and `src/main.rs` to support `--config` / `NIXPKGS_NOTIFIER_CONFIG`, `--default-repo`, `--branches`, `--base-branches`, `--events`, `GET /api/v1/config`, `DELETE /api/v1/items/{owner}/{repo}/{number}` (keeping `DELETE /api/v1/items/{number}` for `default_repo`), and multi-repo CLI `remove` / table output, and verify unit tests pass.
- [x] 3.2 Update `web/index.html`, `web/styles.css`, and `web/app.js` to load `GET /api/v1/config`, display repository badges, render dynamic `target_branches` milestone pipelines, show `skipped_disabled` badges, and delete via `/api/v1/items/{owner}/{repo}/{number}`, and verify `node --check web/app.js` and `web::` tests pass.
- [x] 3.3 Extend `nix/shared-options.nix`, `nix/nixos-module.nix`, `nix/hm-module.nix`, `flake.nix` module checks, and `README.md` with `configFile`, `defaultRepo`, `branches`, `baseBranches`, `events`, and `repos`, and verify `ste-lint.py README.md` passes.

## 4. End-to-End Multi-Repo and Flake Verification

- [x] 4.1 Update `tests/e2e.rs` to exercise multi-repository tracking (`NixOS/nixpkgs` alongside a custom repo with custom branches and muted events) and TOML config loading, and verify `cargo clippy --all-targets -- -D warnings`, `nix flake check`, and `nix build .#dockerImage` all succeed.
