# Design: v3-remote-auth-and-client-mode

## Context

Users deploying one `nixpkgs-notifier` daemon on a host (behind an HTTPS proxy or Tailscale) and controlling it from laptops and workstations need two things:
1. Optional API key protection on state-changing and poll-triggering HTTP routes while keeping dashboard read views accessible without a prompt.
2. Client-first NixOS and Home Manager module ergonomics so importing the module installs and configures the CLI binary even on hosts where `services.nixpkgs-notifier.enable = false`.

## Decisions

### 1. Constant-time Bearer token enforcement on write and poll endpoints
- Add `api_key: Option<SecretSource>` to `AppConfig` and load it at daemon startup so missing or empty key files fail fast before TCP bind.
- Compare incoming `Authorization: Bearer <token>` headers against the configured key using a constant-time byte slice comparison in `src/api.rs`.
- Protect `POST /api/v1/items`, `DELETE /api/v1/items/{number}`, `DELETE /api/v1/items/{owner}/{repo}/{number}`, and `POST /api/v1/poll`.
- Return HTTP `401 Unauthorized` with `WWW-Authenticate: Bearer` and `{"error": "missing or invalid API key"}` on missing or mismatched tokens.
- Keep `GET /`, `/favicon.svg`, `/assets/*`, `GET /api/v1/health`, `GET /api/v1/config`, `GET /api/v1/items`, and `GET /api/v1/events` unauthenticated.

### 2. Unified CLI and daemon `api_key` / `api_key_file` resolution + `/etc` fallback
- Make `--api-key` and `--api-key-file` global CLI flags on `Cli` (conflicting with each other), backed by `NIXPKGS_NOTIFIER_API_KEY`, `NIXPKGS_NOTIFIER_API_KEY_FILE`, and TOML `api_key` / `api_key_file`.
- Extend runtime config discovery order when `--config` and `NIXPKGS_NOTIFIER_CONFIG` are unset:
  1. `$XDG_CONFIG_HOME/nixpkgs-notifier/config.toml` (or `$HOME/.config/nixpkgs-notifier/config.toml`)
  2. `/etc/nixpkgs-notifier/config.toml` (production fallback, kept injectable in unit tests so tests remain hermetic).
- Resolve client target URL and optional API key together so CLI commands (`add`, `remove`, `poll`, `list`, `events`) attach `Authorization: Bearer <key>` automatically when configured.

### 3. Lazy web dashboard API key UX
- Add `auth_required: bool` to `PublicConfigResponse` (`GET /api/v1/config`).
- Render a subtle `API Key` button in the header when `auth_required` is `true` (or when a browser key is already saved in `localStorage` under `nixpkgs_notifier_api_key`) so users can set, replace, or clear the key at any time.
- Do not open any modal or prompt on page load.
- When the user triggers `Watch`, `Remove`, or `Poll Now`:
  - If `auth_required` is `true` and no key is stored yet, open the API key dialog, save the user's input to `localStorage`, and immediately resume the pending action.
  - If any protected request returns HTTP `401`, open the API key dialog with an error notice and retry the pending action once a new key is saved.

### 4. NixOS and Home Manager client-by-default split and firewall option
- Add shared options in `nix/shared-options.nix`:
  - `installCli` (`bool`, default `true`)
  - `apiUrl` (`nullOr str`, default `null`)
  - `apiKey` (`nullOr str`, default `null`)
  - `apiKeyFile` (`nullOr str`, default `null`, validated outside `/nix/store`)
- Gate Discord webhook assertions behind `cfg.enable` so client-only machines (`enable = false`, `installCli = true`) do not need a Discord webhook.
- When `cfg.installCli = true`:
  - Install `cfg.package` into `environment.systemPackages` (NixOS) or `home.packages` (Home Manager).
  - When client options (`effectiveClientApiUrl`, `apiKey`, or `apiKeyFile`) are set, generate `/etc/nixpkgs-notifier/config.toml` (NixOS) or `xdg.configFile."nixpkgs-notifier/config.toml"` (Home Manager) and export `NIXPKGS_NOTIFIER_API_URL` and `NIXPKGS_NOTIFIER_API_KEY_FILE` (never exporting inline `apiKey` into global environment variables).
- When `cfg.enable = true`:
  - On NixOS, pass `apiKeyFile` through systemd `LoadCredential` (`api-key:${cfg.apiKeyFile}`) into `--api-key-file "$CREDENTIALS_DIRECTORY/api-key"`, and support `openFirewall` (`bool`, default `false`) extracting the TCP port from `listenAddress` into `networking.firewall.allowedTCPPorts`.
  - On Home Manager, pass `--api-key-file` to the user service when `apiKeyFile != null`.
