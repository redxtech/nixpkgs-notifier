# Spec Delta

## ADDED Requirements

### Requirement: Provide layered OCI Docker image flake output
On Linux systems (`x86_64-linux` and `aarch64-linux`), `flake.nix` SHALL expose `packages.<system>.dockerImage` built with `pkgs.dockerTools.buildLayeredImage` containing the `nixpkgs-notifier` binary, TLS root certificates, a writable `/data` state directory, default listen address `0.0.0.0:8787`, and no baked-in secret files.

#### Scenario: Build Docker image tarball with Nix
- **WHEN** a user runs `nix build .#dockerImage` on a Linux system
- **THEN** Nix produces a loadable Docker/OCI image tarball whose entrypoint runs `nixpkgs-notifier serve` listening on `0.0.0.0:8787` with SQLite state defaulted to `/data/state.db`
