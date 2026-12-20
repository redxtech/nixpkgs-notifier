# nix-packaging Specification

## Purpose

Packages `nixpkgs-notifier` in a Nix flake with a reproducible build derivation, a development shell, and NixOS and Home Manager service modules backed by a shared option schema and runtime secret-file loading.

## Requirements

### Requirement: Provide package and development shell flake outputs
The repository `flake.nix` SHALL expose `packages.<system>.default` building the `nixpkgs-notifier` binary and `devShells.<system>.default` providing the Rust toolchain, SQLite tooling, and development utilities needed to build and test the project.

#### Scenario: Build default flake package
- **WHEN** a user runs `nix build` in the repository root
- **THEN** Nix builds `result/bin/nixpkgs-notifier` without network impurities outside declared fixed-output derivations

#### Scenario: Enter flake development shell
- **WHEN** a user runs `nix develop` in the repository root
- **THEN** the shell environment includes `cargo`, `rustc`, `clippy`, `rustfmt`, and `sqlite3`

### Requirement: Share common module options between NixOS and Home Manager
The repository SHALL define common `services.nixpkgs-notifier` daemon, client (`installCli`, `apiUrl`, `apiKey`, `apiKeyFile`), secret, and repository options in a single shared Nix file imported by both `nixosModules.default` and `homeManagerModules.default`, while `nixosModules.default` SHALL additionally provide `openFirewall` (`false` by default).

#### Scenario: Both modules evaluate shared option definitions
- **WHEN** `nixosModules.default` and `homeManagerModules.default` are evaluated with `services.nixpkgs-notifier` settings (using either direct string secrets or `*File` runtime paths, client options `installCli`, `apiUrl`, `apiKey`, `apiKeyFile`, and custom repository rules)
- **THEN** both modules accept the same shared option names, types, and defaults without duplicating option declarations

### Requirement: Load secrets from runtime file paths only
The NixOS and Home Manager modules SHALL allow configuring credentials either directly as strings (`discordWebhookUrl`, optional `githubToken`, and optional `apiKey`) or through runtime file path options outside `/nix/store` (`discordWebhookUrlFile`, optional `githubTokenFile`, and optional `apiKeyFile`), rejecting configurations that set both string and file forms for the same credential simultaneously and requiring a Discord webhook source only when `enable = true`.

#### Scenario: Service reads webhook URL and GitHub token at startup
- **WHEN** `services.nixpkgs-notifier.enable = true` and `discordWebhookUrl`, `githubToken`, or `apiKey` (or their `*File` counterparts outside `/nix/store`) are configured
- **THEN** the generated systemd unit supplies the configured credential sources to `nixpkgs-notifier serve` and rejects setting both inline and `*File` options for the same credential

#### Scenario: Client-only configuration does not require Discord webhook
- **WHEN** `services.nixpkgs-notifier.enable = false` and a user configures `apiUrl` and `apiKeyFile`
- **THEN** module assertions pass without requiring `discordWebhookUrl` or `discordWebhookUrlFile`

### Requirement: Configure NixOS system service and Home Manager user service
By default (`installCli = true`), `nixosModules.default` and `homeManagerModules.default` SHALL install the `nixpkgs-notifier` CLI package and write any configured client endpoint and API key settings (`apiUrl`, `apiKey`, `apiKeyFile`), while gating the systemd daemon behind `services.nixpkgs-notifier.enable = true` (and opening the configured TCP port in `networking.firewall.allowedTCPPorts` on NixOS when `enable = true` and `openFirewall = true`).

#### Scenario: Enable NixOS module
- **WHEN** a NixOS configuration enables `services.nixpkgs-notifier` with a `discordWebhookUrlFile` (and optional `openFirewall = true`)
- **THEN** NixOS defines `systemd.services.nixpkgs-notifier` with `StateDirectory = "nixpkgs-notifier"`, installs the CLI when `installCli = true`, and opens the `listenAddress` TCP port when `openFirewall = true`

#### Scenario: Enable Home Manager module
- **WHEN** a Home Manager configuration enables `services.nixpkgs-notifier` with a `discordWebhookUrlFile`
- **THEN** Home Manager defines `systemd.user.services.nixpkgs-notifier` using `${XDG_STATE_HOME}/nixpkgs-notifier` for SQLite state and includes the `nixpkgs-notifier` package in `home.packages` when `installCli = true`

#### Scenario: Import module in client-only mode
- **WHEN** a NixOS or Home Manager configuration imports the module with `enable = false` (default), `installCli = true` (default), `apiUrl = "https://notifier.example.com"`, and `apiKeyFile = "/run/secrets/api-key"`
- **THEN** the module installs the `nixpkgs-notifier` CLI binary, configures the client target URL and API key file path, and defines no background `nixpkgs-notifier` systemd service

### Requirement: Provide layered OCI Docker image flake output
On Linux systems (`x86_64-linux` and `aarch64-linux`), `flake.nix` SHALL expose `packages.<system>.dockerImage` built with `pkgs.dockerTools.buildLayeredImage` containing the `nixpkgs-notifier` binary, TLS root certificates, a writable `/data` state directory, default listen address `0.0.0.0:8787`, and no baked-in secret files.

#### Scenario: Build Docker image tarball with Nix
- **WHEN** a user runs `nix build .#dockerImage` on a Linux system
- **THEN** Nix produces a loadable Docker/OCI image tarball whose entrypoint runs `nixpkgs-notifier serve` listening on `0.0.0.0:8787` with SQLite state defaulted to `/data/state.db`
