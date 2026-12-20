# configuration Specification

## Purpose

Loads and validates daemon settings, default repository behavior, downstream branch rules, and notification event triggers across TOML configuration files, environment variables, and CLI flags.

## Requirements

### Requirement: Default to NixOS/nixpkgs branches and all milestone events
When started without custom repository, branch, or event configuration, the daemon SHALL default `default_repo` to `NixOS/nixpkgs`, target branches for `NixOS/nixpkgs` to `["nixpkgs-unstable", "nixos-unstable"]` on base branches `["master", "staging", "staging-next"]`, and enabled notification events to `["pr_merged", "pr_branch", "pr_closed", "issue_closed"]`.

#### Scenario: Zero-config startup uses NixOS/nixpkgs defaults
- **WHEN** the daemon starts with only a Discord webhook file and no repository, branch, or event overrides
- **THEN** the effective configuration uses `default_repo = "NixOS/nixpkgs"`, `branches = ["nixpkgs-unstable", "nixos-unstable"]`, `base_branches = ["master", "staging", "staging-next"]`, and notifies on all four milestone categories

### Requirement: Merge TOML config file, environment variables, and CLI flags by precedence
The daemon and CLI client SHALL load configuration with precedence `CLI flags > environment variables > TOML config file > built-in defaults`, resolving the TOML file from `--config`, `NIXPKGS_NOTIFIER_CONFIG`, `$XDG_CONFIG_HOME/nixpkgs-notifier/config.toml` (`$HOME/.config/nixpkgs-notifier/config.toml` when `XDG_CONFIG_HOME` is unset or relative), or `/etc/nixpkgs-notifier/config.toml` when present, including optional `api_key` and `api_key_file` credentials.

#### Scenario: CLI flag overrides environment variable and TOML file
- **WHEN** a TOML file sets `default_repo = "org/one"`, `NIXPKGS_NOTIFIER_DEFAULT_REPO` sets `"org/two"`, and the CLI passes `--default-repo org/three`
- **THEN** the daemon resolves `default_repo` to `"org/three"`

#### Scenario: Environment variable overrides TOML file
- **WHEN** a TOML file sets `poll_interval_secs = 600` and `NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS=120` is set without `--poll-interval-secs`
- **THEN** the daemon resolves `poll_interval_secs` to `120`

#### Scenario: XDG default config file loads automatically when present
- **WHEN** `--config` and `NIXPKGS_NOTIFIER_CONFIG` are unset and `$XDG_CONFIG_HOME/nixpkgs-notifier/config.toml` (or `$HOME/.config/nixpkgs-notifier/config.toml`) exists
- **THEN** the daemon and CLI client load settings from that TOML file without requiring an explicit path flag

#### Scenario: Resolve optional API key from string or runtime file
- **WHEN** `api_key` or `api_key_file` is configured via CLI flags (`--api-key` / `--api-key-file`), environment variables (`NIXPKGS_NOTIFIER_API_KEY` / `NIXPKGS_NOTIFIER_API_KEY_FILE`), or TOML configuration
- **THEN** both the daemon and CLI client resolve the non-empty API key using `CLI > environment > TOML` precedence and redact inline values from debug output

### Requirement: Configure per-repository branch pipelines and event filters
The configuration SHALL allow defining per-repository rules (`branches`, `base_branches`, and `events`) under `[repos."owner/name"]` in TOML (and matching Nix options), while falling back to no downstream branches (`branches = []`) and global `events` for unconfigured non-default repositories.

#### Scenario: Custom repository rule tracks custom downstream branches
- **WHEN** `[repos."acme/webapp"]` sets `branches = ["staging", "production"]` and `base_branches = ["main"]`
- **THEN** merged pull requests in `acme/webapp` targeting `main` track ancestry into `staging` and `production`

#### Scenario: Unconfigured external repository completes on merge
- **WHEN** a user watches `https://github.com/tokio-rs/axum/pull/42` without an explicit `[repos."tokio-rs/axum"]` entry
- **THEN** the daemon tracks merge and closure for `tokio-rs/axum#42` with `branches = []` and does not query `nixos-unstable`

### Requirement: Reject invalid repository slugs and unknown event tokens
At startup, the daemon SHALL validate repository identifiers (`owner/name`) and notification event tokens (`pr_merged`, `pr_branch`, `branch:<name>`, `pr_closed`, `issue_closed`, `all`, `none`, and legacy `pr_nixpkgs_unstable` / `pr_nixos_unstable` aliases) and fail fast on invalid entries.

#### Scenario: Invalid event name in config fails startup
- **WHEN** configuration contains an unknown event token such as `events = ["pr_merge_typo"]`
- **THEN** the daemon exits with a configuration validation error naming the invalid event token
