# Spec Delta

## MODIFIED Requirements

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
