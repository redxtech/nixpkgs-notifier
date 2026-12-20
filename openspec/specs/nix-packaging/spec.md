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
The repository SHALL define common `services.nixpkgs-notifier` options (including `enable`, `package`, `listenAddress`, `pollInterval`, `discordWebhookUrl`, `discordWebhookUrlFile`, `githubToken`, `githubTokenFile`, `configFile`, `defaultRepo`, `branches`, `baseBranches`, `events`, `repos`, and `watch`) in a single shared Nix file imported by both `nixosModules.default` and `homeManagerModules.default`.

#### Scenario: Both modules evaluate shared option definitions
- **WHEN** `nixosModules.default` and `homeManagerModules.default` are evaluated with `services.nixpkgs-notifier` settings (using either direct string `discordWebhookUrl` or `discordWebhookUrlFile` and custom `defaultRepo`, `branches`, `baseBranches`, `events`, and `repos`)
- **THEN** both modules accept the same option names, types, and defaults defined in the shared options file without duplicating option declarations

### Requirement: Load secrets from runtime file paths only
The NixOS and Home Manager modules SHALL allow configuring credentials either directly as strings (`discordWebhookUrl` and optional `githubToken`) or through runtime file path options (`discordWebhookUrlFile` and optional `githubTokenFile`), rejecting configurations that set both string and file forms for the same credential simultaneously.

#### Scenario: Service reads webhook URL and GitHub token at startup
- **WHEN** `services.nixpkgs-notifier.discordWebhookUrl` is set to a webhook URL string or `discordWebhookUrlFile` points to a runtime secret file on disk
- **THEN** the generated systemd unit supplies the configured credential source to `nixpkgs-notifier serve` and rejects setting both `discordWebhookUrl` and `discordWebhookUrlFile` at once

### Requirement: Configure NixOS system service and Home Manager user service
When `services.nixpkgs-notifier.enable = true`, `nixosModules.default` SHALL configure a hardened systemd system service with persistent state storage and install the CLI into `environment.systemPackages`, and `homeManagerModules.default` SHALL configure a systemd user service storing state in the user state directory and install the CLI into `home.packages`.

#### Scenario: Enable NixOS module
- **WHEN** a NixOS configuration enables `services.nixpkgs-notifier` with a `discordWebhookUrlFile`
- **THEN** NixOS defines `systemd.services.nixpkgs-notifier` with `StateDirectory = "nixpkgs-notifier"` and includes the `nixpkgs-notifier` package in `environment.systemPackages`

#### Scenario: Enable Home Manager module
- **WHEN** a Home Manager configuration enables `services.nixpkgs-notifier` with a `discordWebhookUrlFile`
- **THEN** Home Manager defines `systemd.user.services.nixpkgs-notifier` using `${XDG_STATE_HOME}/nixpkgs-notifier` for SQLite state and includes the `nixpkgs-notifier` package in `home.packages`

### Requirement: Provide layered OCI Docker image flake output
On Linux systems (`x86_64-linux` and `aarch64-linux`), `flake.nix` SHALL expose `packages.<system>.dockerImage` built with `pkgs.dockerTools.buildLayeredImage` containing the `nixpkgs-notifier` binary, TLS root certificates, a writable `/data` state directory, default listen address `0.0.0.0:8787`, and no baked-in secret files.

#### Scenario: Build Docker image tarball with Nix
- **WHEN** a user runs `nix build .#dockerImage` on a Linux system
- **THEN** Nix produces a loadable Docker/OCI image tarball whose entrypoint runs `nixpkgs-notifier serve` listening on `0.0.0.0:8787` with SQLite state defaulted to `/data/state.db`
