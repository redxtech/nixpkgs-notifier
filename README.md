<img src="assets/icon.svg" width="64" height="64" alt="">

# nixpkgs-notifier

`nixpkgs-notifier` tracks GitHub pull requests and issues across `NixOS/nixpkgs` and other repositories, and sends Discord webhook alerts on milestones.

One Rust binary runs the background polling daemon, the embedded web dashboard, and the local command-line client. The daemon stores state and pending webhook deliveries in SQLite.

## Tracked inputs and milestones

`nixpkgs-notifier` accepts bare numbers, `#number` strings, `owner/repo#number` shorthands, and full GitHub pull request or issue URLs. Bare numbers resolve against `default_repo`, which defaults to `NixOS/nixpkgs`.

- `351234` or `#351235` resolves against `default_repo`.
- `nix-community/home-manager#5432` resolves item `5432` in `nix-community/home-manager`.
- `https://github.com/tokio-rs/axum/pull/42` or `https://github.com/NixOS/nixpkgs/issues/351235` resolves directly from the URL.

When you add an item, the daemon records existing milestones as `skipped_baseline` without sending alerts. Future transitions record new milestones and send one Discord webhook message for each enabled event. Milestones muted by your `events` filter record `skipped_disabled` without sending a webhook.

Pull requests targeting a branch in `base_branches` track downstream promotion across configured `branches`. For `NixOS/nixpkgs`, pull requests on `master`, `staging`, or `staging-next` track `nixpkgs-unstable` and `nixos-unstable` by default. Pull requests on other base branches or unconfigured external repositories complete right after merge.

- `pr_merged` records that a pull request merged into its target branch.
- `branch:<name>` records that a merge commit reached downstream branch `<name>`, such as `branch:nixpkgs-unstable` or `branch:nixos-unstable`.
- `pr_closed` records that a pull request closed without merge.
- `issue_closed` records that an issue closed on GitHub.

## Configuration and precedence

You can configure `nixpkgs-notifier` through CLI flags, environment variables, a TOML file, or NixOS and Home Manager modules. The daemon resolves settings in strict precedence order:

`CLI flags > environment variables > TOML config file > built-in NixOS/nixpkgs defaults`

Create a `config.toml` file and pass `--config ./config.toml` or export `NIXPKGS_NOTIFIER_CONFIG=./config.toml`.

```toml
listen = "127.0.0.1:8787"
db_path = "/var/lib/nixpkgs-notifier/state.db"
poll_interval_secs = 300
discord_webhook_url = "https://discord.com/api/webhooks/123456/abcdef"
github_token = "ghp_exampletoken"
# Default repository, branch pipeline, and notification event filter
default_repo = "NixOS/nixpkgs"
branches = ["nixpkgs-unstable", "nixos-unstable"]
base_branches = ["master", "staging", "staging-next"]
events = ["branch:nixos-unstable", "pr_closed", "issue_closed"]
watch = [
  "351234",
  "nix-community/home-manager#5432",
  "https://github.com/tokio-rs/axum/pull/42",
]
# Per-repository branch pipelines and event overrides
[repos."nix-community/home-manager"]
branches = ["release-25.05"]
base_branches = ["master"]
events = ["pr_merged", "pr_branch"]
[repos."acme/webapp"]
branches = ["staging", "production"]
base_branches = ["main"]
events = ["pr_merged", "branch:production", "pr_closed"]
```

Event filters accept category tokens and branch-specific tokens.

- `pr_merged`, `pr_closed`, and `issue_closed` match merge, unmerged pull request closure, and issue closure.
- `pr_branch` (or `branch:*`) matches every configured downstream branch milestone.
- `branch:<name>` matches one specific downstream branch, such as `branch:nixos-unstable` or `branch:production`.
- `all` enables all four milestone categories, and `none` disables all webhook notifications.
- Legacy tokens `pr_nixpkgs_unstable` and `pr_nixos_unstable` remain valid aliases for `branch:nixpkgs-unstable` and `branch:nixos-unstable`.

Unconfigured external repositories default to `branches = []` and inherit top-level `events`. Seed items from TOML `watch`, `NIXPKGS_NOTIFIER_WATCH`, and `--watch` combine in order without duplicates.

## Web dashboard

`nixpkgs-notifier serve` serves an embedded web dashboard at `http://127.0.0.1:8787/` or at your configured `listenAddress`. The compiled binary embeds the HTML shell, stylesheet, JavaScript module, and icon under `GET /` and `/assets/*`.

Use the dashboard from any browser to manage watched items across repositories and inspect activity.

- Add pull requests and issues by bare number, `#number`, `owner/repo#number`, or any GitHub URL.
- Filter watched items across `active`, `completed`, and `all` tabs, or search by repository, number, and title.
- Inspect repository badges, dynamic branch milestone pipelines, GitHub links, and `NixOS/nixpkgs` `nixpk.gs` tracker links.
- Trigger an immediate poll cycle, remove watched items, and inspect delivery states in the milestone event log.

## Command-line usage

Start the polling daemon and local HTTP server with `serve`.

```bash
nixpkgs-notifier serve \
  --config ./config.toml \
  --listen 127.0.0.1:8787 \
  --db-path ./state.db \
  --poll-interval-secs 300 \
  --discord-webhook-url "https://discord.com/api/webhooks/123456/abcdef" \
  --github-token "ghp_exampletoken" \
  --default-repo NixOS/nixpkgs \
  --branches nixpkgs-unstable,nixos-unstable \
  --base-branches master,staging,staging-next \
  --events pr_merged,branch:nixos-unstable,pr_closed,issue_closed \
  --watch 351234 \
  --watch nix-community/home-manager#5432 \
  --watch https://github.com/NixOS/nixpkgs/issues/351235
```

Core daemon flags map directly to `NIXPKGS_NOTIFIER_*` environment variables.

- `--config` reads `NIXPKGS_NOTIFIER_CONFIG` (optional TOML config path, also accepted globally by client subcommands).
- `--listen` reads `NIXPKGS_NOTIFIER_LISTEN` (default `127.0.0.1:8787`).
- `--db-path` reads `NIXPKGS_NOTIFIER_DB_PATH` (default `state.db`).
- `--poll-interval-secs` reads `NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS` (default `300`).
- `--discord-webhook-url` reads `NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL` (or use `--discord-webhook-url-file` / `NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL_FILE`).
- `--github-token` reads `NIXPKGS_NOTIFIER_GITHUB_TOKEN` (optional, or use `--github-token-file` / `NIXPKGS_NOTIFIER_GITHUB_TOKEN_FILE`).

Repository, branch, event, and seed flags also support environment variables.

- `--default-repo` reads `NIXPKGS_NOTIFIER_DEFAULT_REPO` (default `NixOS/nixpkgs`).
- `--branches` reads comma-separated `NIXPKGS_NOTIFIER_BRANCHES`, and `--no-branches` (or `NIXPKGS_NOTIFIER_BRANCHES=none`) disables downstream branch checks for `default_repo`.
- `--base-branches` reads comma-separated `NIXPKGS_NOTIFIER_BASE_BRANCHES`.
- `--events` reads comma-separated `NIXPKGS_NOTIFIER_EVENTS` (default `pr_merged,pr_branch,pr_closed,issue_closed`).
- `--watch` reads comma-separated `NIXPKGS_NOTIFIER_WATCH` and accepts repeatable `--watch` flags on the CLI.

Manage watched items and inspect milestone history with the client subcommands.

```bash
# Add pull requests or issues from default_repo or any GitHub repository
nixpkgs-notifier add 351234
nixpkgs-notifier add nix-community/home-manager#5432
nixpkgs-notifier add https://github.com/tokio-rs/axum/pull/42
# List watched items by status or repository
nixpkgs-notifier list
nixpkgs-notifier list --status completed
nixpkgs-notifier list --status all --repo nix-community/home-manager
# Trigger an immediate GitHub poll cycle and webhook outbox flush
nixpkgs-notifier poll
# View recent milestone events and webhook delivery states
nixpkgs-notifier events --limit 20
# Stop watching items by bare number, owner/repo#number, or GitHub URL
nixpkgs-notifier remove 351234
nixpkgs-notifier remove nix-community/home-manager#5432
```

Client subcommands resolve the daemon URL from `--api-url`, `NIXPKGS_NOTIFIER_API_URL`, `api_url` or `listen` in `--config`, or `http://127.0.0.1:8787`.

```bash
export NIXPKGS_NOTIFIER_API_URL="http://127.0.0.1:9000"
nixpkgs-notifier list
```

## HTTP JSON API

The daemon serves a local JSON API under `/api/v1`. Failed requests return an HTTP error status code with `{"error": "<message>"}`.

- `POST /api/v1/items` registers an item from `{"input": "owner/repo#42"}` and returns HTTP `201` or `200`.
- `GET /api/v1/items` returns watched items filtered by `?status=active`, `completed`, or `all`, and optional `?repo=owner/name`.
- `DELETE /api/v1/items/{owner}/{repo}/{number}` removes an item in an explicit repository and returns HTTP `204` or `404`.
- `DELETE /api/v1/items/{number}` removes an item in `default_repo` and returns HTTP `204` or `404`.

Operational endpoints trigger polls, list history, and report daemon status.

- `POST /api/v1/poll` runs an immediate GitHub poll and outbox flush and returns `items_checked`, `milestones_recorded`, `notifications_sent`, and `notifications_retried`.
- `GET /api/v1/events` returns milestone events newest first, bounded by optional `?limit=<count>`.
- `GET /api/v1/config` returns non-secret configuration metadata (`default_repo`, `default_rule`, and `repos`).
- `GET /api/v1/health` returns HTTP `200` with `{"status": "ok"}`.

Run these `curl` commands against a local daemon.

```bash
curl -sS -X POST http://127.0.0.1:8787/api/v1/items \
  -H "Content-Type: application/json" \
  -d '{"input": "nix-community/home-manager#5432"}'
curl -sS "http://127.0.0.1:8787/api/v1/items?status=active"
curl -sS http://127.0.0.1:8787/api/v1/config
curl -sS -X POST http://127.0.0.1:8787/api/v1/poll
curl -sS "http://127.0.0.1:8787/api/v1/events?limit=20"
curl -sS -X DELETE http://127.0.0.1:8787/api/v1/items/nix-community/home-manager/5432
curl -sS http://127.0.0.1:8787/api/v1/health
```

## NixOS and Home Manager modules

`flake.nix` exports `nixosModules.default` and `homeManagerModules.default`. Both modules share `services.nixpkgs-notifier` and generate TOML configuration via `pkgs.formats.toml`.

Core service options control package installation, config file generation, socket binding, and polling frequency.

- `enable` enables the `nixpkgs-notifier` systemd service and installs the CLI binary (default `false`).
- `package` selects the `nixpkgs-notifier` package to run and install (default flake `packages.<system>.default`).
- `configFile` points to an explicit TOML config file, or generates one from module options when `null` (default `null`).
- `listenAddress` sets the local HTTP listen socket address (default `"127.0.0.1:8787"`).
- `pollInterval` sets the delay in seconds between GitHub poll cycles (default `300`).

Repository and event options configure default branch pipelines, notification filters, and per-repository overrides.

- `defaultRepo` sets the default `owner/repo` slug for bare item numbers (default `"NixOS/nixpkgs"`).
- `branches` sets downstream branches tracked for `defaultRepo`, or uses repository defaults when `null` (default `null`).
- `baseBranches` sets target base branches that trigger downstream tracking in `defaultRepo` (default `null`).
- `events` lists milestone event tokens that send Discord alerts (default `[ "pr_merged" "pr_branch" "pr_closed" "issue_closed" ]`).
- `repos` defines per-repository attribute sets with optional `branches`, `baseBranches`, and `events` overrides (default `{ }`).

Secret and watch options configure credentials and startup items.

- `discordWebhookUrl` sets the Discord webhook URL string directly (or set `discordWebhookUrlFile` to read a runtime file outside `/nix/store`).
- `githubToken` sets an optional GitHub token string directly (or set `githubTokenFile` to read a runtime file outside `/nix/store`).
- `watch` seeds items on startup as numbers, `#number` strings, `owner/repo#number` shorthands, or GitHub URLs (default `[ ]`).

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
            defaultRepo = "NixOS/nixpkgs";
            events = [
              "branch:nixos-unstable"
              "pr_closed"
              "issue_closed"
            ];
            repos."nix-community/home-manager" = {
              branches = [ "release-25.05" ];
              baseBranches = [ "master" ];
              events = [
                "pr_merged"
                "pr_branch"
              ];
            };
            watch = [
              351234
              "nix-community/home-manager#5432"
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
    discordWebhookUrl = "https://discord.com/api/webhooks/123456/abcdef";
    defaultRepo = "NixOS/nixpkgs";
    repos."nix-community/home-manager" = {
      branches = [ "release-25.05" ];
      baseBranches = [ "master" ];
    };
    watch = [
      351234
      "nix-community/home-manager#5432"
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

Run the container with a persistent `/data` volume and your Discord webhook URL. Omit `NIXPKGS_NOTIFIER_GITHUB_TOKEN` when you do not use a token.

```bash
docker run -d \
  --name nixpkgs-notifier \
  -p 127.0.0.1:8787:8787 \
  -v nixpkgs-notifier-data:/data \
  -e NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL="https://discord.com/api/webhooks/123456/abcdef" \
  -e NIXPKGS_NOTIFIER_GITHUB_TOKEN="ghp_exampletoken" \
  nixpkgs-notifier:latest
```

Publish `-p 127.0.0.1:8787:8787` to expose the web dashboard and HTTP API on host loopback only.

## Development and live smoke testing

Enter the Nix development shell and run the test suite.

```bash
nix develop --command cargo test
nix build
```

Run `scripts/live-github-test.sh` to execute an end-to-end live GitHub and Discord webhook smoke test against a local daemon. Pass `--host 0.0.0.0` or a Tailscale IP with `--pause` to inspect the live web dashboard from another machine.
