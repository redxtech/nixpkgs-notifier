# Proposal: v3-remote-auth-and-client-mode

## Why

Exposing a single `nixpkgs-notifier` daemon across multiple machines and external networks requires write authentication and client-only Nix module support. Today, all mutating HTTP routes are unauthenticated, and the NixOS and Home Manager modules only install the CLI binary when the background systemd daemon is enabled.

## What Changes

- Add optional Bearer API key configuration across all surfaces (`--api-key`, `--api-key-file`, `NIXPKGS_NOTIFIER_API_KEY`, `NIXPKGS_NOTIFIER_API_KEY_FILE`, TOML `api_key` and `api_key_file`, and Nix `apiKey` and `apiKeyFile`).
- When an API key is configured on the daemon, require `Authorization: Bearer <key>` on `POST /api/v1/items`, `DELETE /api/v1/items/*`, and `POST /api/v1/poll` while keeping read routes open.
- Expose `auth_required` in `GET /api/v1/config` without exposing secret values or file paths.
- Send `Authorization: Bearer <key>` automatically from CLI client subcommands when an API key is configured, and support system fallback `/etc/nixpkgs-notifier/config.toml` after XDG user config discovery.
- Add an unobtrusive API key control in the web dashboard that stores the key in `localStorage` and prompts lazily only when the user first attempts a protected action without a valid key.
- Split CLI installation from the running service in both Nix modules: install the CLI binary by default (`installCli = true`), gate the background daemon and webhook assertions behind `enable = true`, add `apiUrl`, `apiKey`, and `apiKeyFile` client options, and add NixOS `openFirewall` (`false` by default).

## Capabilities

### Modified Capabilities
- `configuration`: Resolve optional `api_key` and `api_key_file` credentials across CLI, environment, and TOML config files (including `/etc/nixpkgs-notifier/config.toml` system fallback).
- `ingestion-api`: Enforce optional Bearer authentication on mutating and poll HTTP endpoints, report `auth_required` in `GET /api/v1/config`, and send Bearer credentials from CLI client subcommands.
- `web-dashboard`: Provide a header API key control and lazy prompt-and-resume flow on protected actions (`Watch`, `Remove`, and `Poll Now`) without prompting read-only visitors on page load.
- `nix-packaging`: Install the CLI binary by default (`installCli`), gate the systemd daemon behind `enable`, configure client `apiUrl`, `apiKey`, and `apiKeyFile` cleanly, and support `openFirewall` on NixOS.

## Impact

- `src/domain.rs`, `src/config.rs`, `src/api.rs`, `src/cli.rs`, `src/main.rs`, `tests/e2e.rs`
- `web/index.html`, `web/styles.css`, `web/app.js`
- `nix/shared-options.nix`, `nix/nixos-module.nix`, `nix/hm-module.nix`, `flake.nix`
- `README.md`
