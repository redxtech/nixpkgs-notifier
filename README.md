<img src="assets/icon.svg" width="64" height="64" alt="">

# nixpkgs-notifier

`nixpkgs-notifier` tracks `NixOS/nixpkgs` pull requests and issues and sends Discord webhook notifications when milestones occur.

One Rust binary runs the background polling daemon, the embedded web dashboard, and the local command-line client. The daemon stores state and pending webhook deliveries in SQLite.

## Tracked milestones

`nixpkgs-notifier` resolves bare numbers, `#number` inputs, and `NixOS/nixpkgs` GitHub URLs into pull requests or issues. When you add an item, the daemon records current milestones as baseline state without sending alerts. Future transitions trigger one Discord webhook notification per milestone.

Pull requests on `master`, `staging`, or `staging-next` track channel propagation until both unstable branches contain the merge commit. Pull requests on release branches complete right after merge.

- `pr_merged` records that a pull request merged into its target branch.
- `pr_nixpkgs_unstable` records that the merge commit reached `nixpkgs-unstable`.
- `pr_nixos_unstable` records that the merge commit reached `nixos-unstable`.
- `pr_closed` records that a pull request closed without merge.
- `issue_closed` records that an issue closed on GitHub.

## Web dashboard

`nixpkgs-notifier serve` serves an embedded web dashboard at `http://127.0.0.1:8787/` or at your configured `listenAddress`. The compiled binary embeds the HTML shell, stylesheet, JavaScript module, and icon under `GET /` and `/assets/*`.

Use the dashboard from any browser to manage watched items and inspect activity.

- Add pull requests and issues by bare number, `#number`, or `NixOS/nixpkgs` GitHub URL.
- Filter watched items across `active`, `completed`, and `all` tabs, or search by number and title.
- Inspect milestone progress pipelines, open GitHub and PR tracker links, and remove watched items.
- Trigger an immediate poll cycle and view recent transitions and delivery states in the milestone event log.

## Command-line usage

Start the polling daemon and local HTTP server with `serve`.

```bash
nixpkgs-notifier serve \
  --listen 127.0.0.1:8787 \
  --db-path ./state.db \
  --poll-interval-secs 300 \
  --discord-webhook-url-file /run/secrets/discord-webhook \
  --github-token-file /run/secrets/github-token \
  --watch 351234 \
  --watch https://github.com/NixOS/nixpkgs/issues/351235
```

Each `serve` flag also reads an environment variable.

- `--listen` reads `NIXPKGS_NOTIFIER_LISTEN` (default `127.0.0.1:8787`).
- `--db-path` reads `NIXPKGS_NOTIFIER_DB_PATH` (default `state.db`).
- `--poll-interval-secs` reads `NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS` (default `300`).
- `--discord-webhook-url-file` reads `NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL_FILE`.
- `--github-token-file` reads `NIXPKGS_NOTIFIER_GITHUB_TOKEN_FILE` (optional).

Manage watched items and inspect milestone history with the client subcommands.

```bash
# Add a pull request or issue by number, #number, or GitHub URL
nixpkgs-notifier add 351234
nixpkgs-notifier add "#351235"
nixpkgs-notifier add https://github.com/NixOS/nixpkgs/pull/351236
# List watched items (active, completed, or all)
nixpkgs-notifier list
nixpkgs-notifier list --status completed
nixpkgs-notifier list --status all
# Trigger an immediate GitHub poll cycle and webhook outbox flush
nixpkgs-notifier poll
# View recent milestone events and webhook delivery states
nixpkgs-notifier events --limit 20
# Stop watching an item
nixpkgs-notifier remove 351234
```

Run `nixpkgs-notifier poll` to execute an immediate GitHub poll cycle and flush pending Discord webhook deliveries.

Client subcommands talk to `http://127.0.0.1:8787` by default. Pass `--api-url` or export `NIXPKGS_NOTIFIER_API_URL` to target another daemon address.

```bash
export NIXPKGS_NOTIFIER_API_URL="http://127.0.0.1:9000"
nixpkgs-notifier list
```

## HTTP JSON API

The daemon serves a local JSON API under `/api/v1`. Failed requests return an appropriate HTTP status code with `{"error": "<message>"}`.

- `POST /api/v1/items` registers an item from `{"input": "351234"}` and returns HTTP `201` or `200` with item metadata.
- `GET /api/v1/items` returns watched items filtered by `?status=active`, `completed`, or `all` (default `active`).
- `DELETE /api/v1/items/{number}` removes an item by number and returns HTTP `204`, or HTTP `404` when absent.
- `POST /api/v1/poll` runs an immediate GitHub poll and outbox flush and returns `items_checked`, `milestones_recorded`, `notifications_sent`, and `notifications_retried`.
- `GET /api/v1/events` returns milestone events newest first, bounded by optional `?limit=<count>`.
- `GET /api/v1/health` returns HTTP `200` with `{"status": "ok"}`.

Run these `curl` commands against a local daemon.

```bash
curl -sS -X POST http://127.0.0.1:8787/api/v1/items \
  -H "Content-Type: application/json" \
  -d '{"input": "https://github.com/NixOS/nixpkgs/pull/351234"}'
curl -sS "http://127.0.0.1:8787/api/v1/items?status=active"
curl -sS -X POST http://127.0.0.1:8787/api/v1/poll
curl -sS "http://127.0.0.1:8787/api/v1/events?limit=20"
curl -sS -X DELETE http://127.0.0.1:8787/api/v1/items/351234
curl -sS http://127.0.0.1:8787/api/v1/health
```

## NixOS and Home Manager modules

`flake.nix` exports `nixosModules.default` and `homeManagerModules.default`. Both modules share the `services.nixpkgs-notifier` option set and load secrets from runtime file paths outside `/nix/store`.

Core service options control package installation, socket binding, and polling frequency.

- `enable` enables the `nixpkgs-notifier` systemd service and installs the CLI binary (default `false`).
- `package` selects the `nixpkgs-notifier` package to run and install (default flake `packages.<system>.default`).
- `listenAddress` sets the local HTTP listen socket address (default `"127.0.0.1:8787"`).
- `pollInterval` sets the delay in seconds between GitHub poll cycles (default `300`).

Secret and watch options configure runtime credentials and startup items.

- `discordWebhookUrlFile` sets the runtime file path containing the Discord webhook URL (required, outside `/nix/store`).
- `githubTokenFile` sets an optional runtime file path containing a GitHub token (default `null`, outside `/nix/store`).
- `watch` seeds pull requests or issues on startup as numbers, `#number` strings, or GitHub URLs (default `[ ]`).

When `listenAddress` differs from `"127.0.0.1:8787"`, both modules export `NIXPKGS_NOTIFIER_API_URL` automatically for CLI commands.

### NixOS example

`nixosModules.default` configures a hardened `systemd.services.nixpkgs-notifier` unit with `DynamicUser`, `StateDirectory`, and systemd `LoadCredential`.

```nix
{
  inputs.nixpkgs-notifier.url = "github:OWNER/nixpkgs-notifier";
  outputs = { self, nixpkgs, nixpkgs-notifier, ... }: {
    nixosConfigurations.host = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        nixpkgs-notifier.nixosModules.default
        ({ pkgs, ... }: {
          services.nixpkgs-notifier = {
            enable = true;
            package = nixpkgs-notifier.packages.${pkgs.stdenv.hostPlatform.system}.default;
            listenAddress = "127.0.0.1:8787";
            pollInterval = 300;
            discordWebhookUrlFile = "/run/secrets/nixpkgs-notifier-discord-webhook";
            githubTokenFile = "/run/secrets/nixpkgs-notifier-github-token";
            watch = [
              351234
              "#351235"
              "https://github.com/NixOS/nixpkgs/pull/351236"
            ];
          };
        })
      ];
    };
  };
}
```

### Home Manager example

`homeManagerModules.default` configures `systemd.user.services.nixpkgs-notifier` and stores SQLite state under `${config.xdg.stateHome}/nixpkgs-notifier`.

```nix
{ config, pkgs, inputs, ... }:
{
  imports = [
    inputs.nixpkgs-notifier.homeManagerModules.default
  ];
  services.nixpkgs-notifier = {
    enable = true;
    package = inputs.nixpkgs-notifier.packages.${pkgs.stdenv.hostPlatform.system}.default;
    listenAddress = "127.0.0.1:8787";
    pollInterval = 300;
    discordWebhookUrlFile = "${config.xdg.configHome}/secrets/nixpkgs-notifier-discord-webhook";
    githubTokenFile = "${config.xdg.configHome}/secrets/nixpkgs-notifier-github-token";
    watch = [
      351234
      "https://github.com/NixOS/nixpkgs/issues/351235"
    ];
  };
}
```

## Docker container

On Linux (`x86_64-linux` and `aarch64-linux`), `flake.nix` exports a layered OCI container tarball at `packages.<system>.dockerImage`. The image runs `nixpkgs-notifier serve` on `0.0.0.0:8787` with TLS certificates, `/data/state.db` storage, and no embedded secrets.

Build and load the container image into Docker.

```bash
nix build .#dockerImage && docker load < result
```

Run the container with a persistent `/data` volume and runtime-mounted secret files. Omit the GitHub token mount and `NIXPKGS_NOTIFIER_GITHUB_TOKEN_FILE` variable when you do not use a token.

```bash
docker run -d \
  --name nixpkgs-notifier \
  -p 127.0.0.1:8787:8787 \
  -v nixpkgs-notifier-data:/data \
  -v /run/secrets/discord-webhook:/run/secrets/discord-webhook:ro \
  -v /run/secrets/github-token:/run/secrets/github-token:ro \
  -e NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL_FILE=/run/secrets/discord-webhook \
  -e NIXPKGS_NOTIFIER_GITHUB_TOKEN_FILE=/run/secrets/github-token \
  nixpkgs-notifier:latest
```

Publish `-p 127.0.0.1:8787:8787` to expose the web dashboard and HTTP API on host loopback only.

## Development

Enter the Nix development shell and run the test suite.

```bash
nix develop --command cargo test
nix build
```
