# Tasks: v3-remote-auth-and-client-mode

## 1. Rust API Key Auth, Config & CLI Client

- [x] 1.1 Add `auth_required: bool` to `PublicConfigResponse` in `src/domain.rs` and add `api_key` / `api_key_file` resolution + `/etc/nixpkgs-notifier/config.toml` fallback + `ClientConnectionConfig` helper in `src/config.rs`.
- [x] 1.2 Add global `--api-key` and `--api-key-file` flags in `src/cli.rs` and attach `Authorization: Bearer <key>` on HTTP client requests when configured.
- [x] 1.3 Enforce constant-time `Authorization: Bearer <key>` verification on `POST /api/v1/items`, `DELETE /api/v1/items/*`, and `POST /api/v1/poll` in `src/api.rs`, wire `api_key` loading in `src/main.rs`, and add unit + E2E tests in `tests/e2e.rs`.

## 2. Web Dashboard Lazy API Key Flow

- [x] 2.1 Add an unobtrusive header API key button and `<dialog>` (or inline modal) to `web/index.html` and `web/styles.css`.
- [x] 2.2 Update `web/app.js` to store the API key in `localStorage`, send `Authorization: Bearer <key>` on mutating/poll calls, avoid prompting on initial load, and lazily prompt + auto-resume when a protected action needs a valid key.

## 3. NixOS and Home Manager Client Mode & Firewall

- [x] 3.1 Add `installCli` (default `true`), `apiUrl`, `apiKey`, and `apiKeyFile` to `nix/shared-options.nix`, gate Discord webhook assertions behind `cfg.enable`, and add a client TOML generator helper.
- [x] 3.2 Update `nix/nixos-module.nix` and `nix/hm-module.nix` to install the CLI when `installCli = true`, write `/etc/nixpkgs-notifier/config.toml` / `xdg.configFile."nixpkgs-notifier/config.toml"` + env vars for client options, pass `apiKeyFile` via `LoadCredential` / `--api-key-file` when `enable = true`, and add `openFirewall` (default `false`) on NixOS.
- [x] 3.3 Expand `flake.nix` module checks to test client-only mode (`enable = false`, `installCli = true`), `installCli = false`, `apiKeyFile`, and NixOS `openFirewall = true`.

## 4. Documentation & Verification

- [x] 4.1 Update `README.md` to document API key protection, web dashboard key entry, client-only Nix module configuration, `installCli`, and `openFirewall`.
- [x] 4.2 Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --all-targets`, `nix flake check`, `openspec validate`, and `ste-lint.py`, then archive `v3-remote-auth-and-client-mode`.
