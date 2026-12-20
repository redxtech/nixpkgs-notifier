<img src="assets/icon.svg" width="64" height="64" alt="">

# nixpkgs-notifier

`nixpkgs-notifier` tracks github pull requests and issues and sends discord webhook notifications on milestone transitions. it includes a polling daemon, a CLI client, a JSON HTTP API, and an embedded web dashboard.

the service targets `NixOS/nixpkgs` by default and tracks pull request propagation to `nixpkgs-unstable` and `nixos-unstable`. you can also watch items in any other github repository with custom branch and event rules.

## features

- track pull request merges, downstream branch landings, unmerged pull request closures, and issue closures
- watch `NixOS/nixpkgs` out of the box or configure per-repository branch and notification rules
- record already-reached milestones as baseline entries on registration to suppress retroactive notifications
- poll github conditionally with cached `ETag` headers and branch head commits to minimize API quota usage
- store watched items and a webhook outbox in sqlite with automatic retry and exponential backoff

- send color-coded discord embeds with commit metadata and `NixOS/nixpkgs` pull request tracker links on `nixpk.gs`
- manage watched items from the CLI, the JSON HTTP API, or the zero-build web dashboard
- deploy as a single rust binary, a hardened nixos service, a home manager service, or a docker image

## how milestone tracking works

### item input formats

you can identify a pull request or issue in four formats across the CLI, API, config, and web dashboard:

- bare number such as `351234`, which resolves against `default_repo`
- hash-prefixed number such as `#351234`, which resolves against `default_repo`
- repository shorthand such as `nix-community/home-manager#5432`
- full github URL such as `https://github.com/NixOS/nixpkgs/pull/351234` or `https://github.com/NixOS/nixpkgs/issues/351235`

### milestones

| milestone code | trigger |
| --- | --- |
| `item_added` | you add a new pull request or issue to the watch list (disable with `notify_on_add = false`) |
| `pr_merged` | pull request merges into its target base branch |
| `branch:<name>` | merge commit reaches the configured target branch `<name>` |
| `pr_closed` | pull request closes without a merge |
| `issue_closed` | issue closes |

for `NixOS/nixpkgs`, default `base_branches` are `master`, `staging`, and `staging-next`. default downstream `branches` are `nixpkgs-unstable` and `nixos-unstable`.

when a pull request merges into a matching base branch, the daemon checks each configured target branch. it queries the branch head ref with `If-None-Match` and compares the merge commit only after the branch advances.

when a pull request targets a non-matching base branch, tracking completes immediately at `pr_merged`. other repositories default to `branches = []` and `base_branches = ["*"]` unless you configure custom rules. unconfigured repositories also inherit the top-level `events` filter.

### baseline snapshots and delivery states

when you add a new item, the daemon inspects its current github state first. by default, the daemon records an `item_added` event and sends a discord webhook notification. set `notify_on_add = false` to disable that alert. any milestone already reached at registration time receives `skipped_baseline` status and sends no discord alert. if a merged pull request still awaits downstream branches, it stays `active` and alerts on future landings.

| delivery status | meaning |
| --- | --- |
| `delivered` | discord webhook accepted the notification |
| `pending` | outbox queued the notification for initial delivery or retry |
| `skipped_baseline` | item had already reached this milestone when you registered it |
| `skipped_disabled` | repository event filter muted notifications for this milestone |

### webhook outbox and retry behavior

the sqlite database uses WAL mode and persists every milestone transition before webhook delivery. a background outbox ticker flushes due `pending` events every 15 seconds or at `poll_interval_secs` when shorter.

network failures, HTTP `429` responses, and HTTP `5xx` responses schedule automatic retries. when discord returns a `Retry-After` header or JSON `retry_after` field, the daemon clamps that delay between 1 and 3600 seconds. otherwise, exponential backoff starts at 30 seconds and doubles on each attempt up to 3600 seconds.

permanent HTTP `4xx` webhook errors stay in the outbox with the error message and retry every 3600 seconds. the daemon never drops undelivered milestone events.

## quick start

1. build the binary with nix or cargo:

```bash
nix build
# Or build with Cargo (requires pkg-config and sqlite):
cargo build --release
```

2. save your discord webhook URL to a local file with restricted permissions:

```bash
umask 077
printf '%s\n' 'https://discord.com/api/webhooks/ID/TOKEN' > ./discord-webhook.txt
```

3. start the daemon:

```bash
./result/bin/nixpkgs-notifier serve --discord-webhook-url-file ./discord-webhook.txt
```

4. register pull requests or issues from another terminal:

```bash
./result/bin/nixpkgs-notifier add 351234
./result/bin/nixpkgs-notifier add nix-community/home-manager#5432
./result/bin/nixpkgs-notifier list
```

5. trigger an immediate poll cycle or inspect recent milestone events:

```bash
./result/bin/nixpkgs-notifier poll
./result/bin/nixpkgs-notifier events --limit 20
```

6. open `http://127.0.0.1:8787/` in a browser to view the web dashboard.

## CLI reference

### global options

- `--api-url <API_URL>`: set the daemon base URL for client commands (env: `NIXPKGS_NOTIFIER_API_URL`, default: `http://127.0.0.1:8787`)
- `--api-key <API_KEY>`: set the bearer API key for protected write and poll endpoints (env: `NIXPKGS_NOTIFIER_API_KEY`, conflicts with `--api-key-file`)
- `--api-key-file <API_KEY_FILE>`: read the bearer API key from a file (env: `NIXPKGS_NOTIFIER_API_KEY_FILE`)
- `--config <CONFIG>`: set the TOML configuration file path (env: `NIXPKGS_NOTIFIER_CONFIG`, default: `$XDG_CONFIG_HOME/nixpkgs-notifier/config.toml`, `~/.config/nixpkgs-notifier/config.toml`, or `/etc/nixpkgs-notifier/config.toml` when present)
- `-h`, `--help`: print help output
- `-V`, `--version`: print version information

client commands resolve the daemon URL in this order:

1. `--api-url`
2. `NIXPKGS_NOTIFIER_API_URL`
3. `api_url` in `--config`, `NIXPKGS_NOTIFIER_CONFIG`, `$XDG_CONFIG_HOME/nixpkgs-notifier/config.toml` (`~/.config/nixpkgs-notifier/config.toml`), or `/etc/nixpkgs-notifier/config.toml`
4. `http://<listen>` from `listen` in that TOML file
5. `http://127.0.0.1:8787`

### subcommands

- `nixpkgs-notifier serve [OPTIONS]`: run the polling daemon, HTTP API server, and web dashboard (`SIGINT` and `SIGTERM` trigger graceful shutdown)
- `nixpkgs-notifier add <INPUT>`: register a pull request or issue by number, `#number`, `owner/repo#number`, or github URL
- `nixpkgs-notifier list [--status <active|completed|all>] [--repo <owner/repo>]`: print watched items in a table (`--status` defaults to `active`)

- `nixpkgs-notifier remove <TARGET>`: delete a watched item by number, `#number`, `owner/repo#number`, or github URL
- `nixpkgs-notifier events [--limit <LIMIT>]`: print recent milestone events and delivery states (`--limit` defaults to `20`)
- `nixpkgs-notifier poll`: run an immediate github poll cycle and flush due webhook notifications

### `serve` options

| flag | environment variable | default | description |
| --- | --- | --- | --- |
| `--listen <ADDR>` | `NIXPKGS_NOTIFIER_LISTEN` | `127.0.0.1:8787` | bind address for the HTTP server |
| `--db-path <PATH>` | `NIXPKGS_NOTIFIER_DB_PATH` | `state.db` | database file path for sqlite state |
| `--poll-interval-secs <SECS>` | `NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS` | `300` | seconds between github poll cycles, greater than `0` |
| `--discord-webhook-url <URL>` | `NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL` | none | discord webhook URL string (conflicts with `--discord-webhook-url-file`) |
| `--discord-webhook-url-file <PATH>` | `NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL_FILE` | none | file containing the discord webhook URL |
| `--github-token <TOKEN>` | `NIXPKGS_NOTIFIER_GITHUB_TOKEN` | none | github personal access token string (conflicts with `--github-token-file`) |
| `--github-token-file <PATH>` | `NIXPKGS_NOTIFIER_GITHUB_TOKEN_FILE` | none | file containing a github personal access token |
| `--default-repo <OWNER/REPO>` | `NIXPKGS_NOTIFIER_DEFAULT_REPO` | `NixOS/nixpkgs` | default repository for bare item numbers |
| `--branches <LIST>` | `NIXPKGS_NOTIFIER_BRANCHES` | repo default | comma-separated downstream branches for `default_repo` (set `""` or `"none"` in env to clear) |
| `--no-branches` | `NIXPKGS_NOTIFIER_BRANCHES=none` | `false` | disable downstream branch tracking for `default_repo` (conflicts with `--branches`) |
| `--base-branches <LIST>` | `NIXPKGS_NOTIFIER_BASE_BRANCHES` | repo default | comma-separated base branches that trigger downstream tracking in `default_repo` |
| `--events <LIST>` | `NIXPKGS_NOTIFIER_EVENTS` | `pr_merged,pr_branch,pr_closed,issue_closed` | comma-separated notification event tokens |
| `--notify-on-add` / `--no-notify-on-add` | `NIXPKGS_NOTIFIER_NOTIFY_ON_ADD` | `true` | enable or disable discord webhook notifications when you add a new item |
| `--watch <ITEM>` | `NIXPKGS_NOTIFIER_WATCH` | `[]` | item to seed on startup (repeatable flag, or comma-separated env list) |

## configuration

### precedence

daemon options resolve in this order:

1. CLI flags on `nixpkgs-notifier serve`
2. environment variables
3. TOML configuration file (`--config`, `NIXPKGS_NOTIFIER_CONFIG`, `$XDG_CONFIG_HOME/nixpkgs-notifier/config.toml`, or `/etc/nixpkgs-notifier/config.toml` when present)
4. built-in defaults

the `watch` list merges entries from the TOML file, `NIXPKGS_NOTIFIER_WATCH`, and `--watch` in order without duplicates. startup seeding logs a warning on invalid or unreachable items and continues starting the daemon.

### TOML configuration file

when `--config` and `NIXPKGS_NOTIFIER_CONFIG` are unset, the binary checks `$XDG_CONFIG_HOME/nixpkgs-notifier/config.toml` (`~/.config/nixpkgs-notifier/config.toml`) and then `/etc/nixpkgs-notifier/config.toml`. the parser rejects unknown keys in both top-level settings and `[repos."owner/repo"]` tables.

```toml
# Optional client URL override for CLI commands sharing this file
api_url = "http://127.0.0.1:8787"
api_key_file = "/run/secrets/nixpkgs-notifier-api-key"
listen = "127.0.0.1:8787"
db_path = "/var/lib/nixpkgs-notifier/state.db"
poll_interval_secs = 300
discord_webhook_url_file = "/run/secrets/discord-webhook"
github_token_file = "/run/secrets/github-token"
default_repo = "NixOS/nixpkgs"
branches = ["nixpkgs-unstable", "nixos-unstable"]
base_branches = ["master", "staging", "staging-next"]
events = ["pr_merged", "pr_branch", "pr_closed", "issue_closed"]
notify_on_add = true
watch = [
  "351234",
  "#351235",
  "nix-community/home-manager#5432",
  "https://github.com/NixOS/nixpkgs/pull/351236",
]
# Per-repository rules
[repos."nix-community/home-manager"]
branches = ["release-25.05"]
base_branches = ["master"]
events = ["pr_merged", "branch:release-25.05"]
```

top-level TOML keys:

- `api_url`: optional daemon HTTP URL for CLI client subcommands
- `api_key` or `api_key_file`: optional bearer API key enforced by `serve` on write and poll routes and sent by CLI client commands
- `listen`: bind address for the TCP listener (default: `"127.0.0.1:8787"`)
- `db_path`: file path for sqlite state (default: `"state.db"`)
- `poll_interval_secs`: positive integer poll interval in seconds (default: `300`)

- `discord_webhook_url` or `discord_webhook_url_file`: required discord webhook source
- `github_token` or `github_token_file`: optional github token to raise rate limits from 60 to 5,000 requests per hour
- `default_repo`: repository slug in `owner/repo` format for bare item numbers (default: `"NixOS/nixpkgs"`)

- `branches`: downstream target branches for `default_repo`
- `base_branches`: base branches eligible for downstream tracking in `default_repo` (`"*"` matches every base branch)
- `events`: global milestone notification filter tokens (default: `["pr_merged", "pr_branch", "pr_closed", "issue_closed"]`)
- `notify_on_add`: boolean flag that controls whether adding a new item sends a discord notification (default: `true`)
- `watch`: list of item identifiers or URLs to register at daemon startup
- `[repos."owner/repo"]`: per-repository table accepting optional `branches`, `base_branches`, and `events` keys (omitted `events` inherit top-level `events`)

### event filter tokens

valid values for `events`, `--events`, and `NIXPKGS_NOTIFIER_EVENTS`:

| token | matches |
| --- | --- |
| `pr_merged` | notify when a pull request merges |
| `pr_branch` or `branch:*` | notify when a merge commit lands in any tracked target branch |
| `branch:<name>` | notify when a merge commit lands in `<name>` (legacy aliases: `pr_nixpkgs_unstable`, `pr_nixos_unstable`) |
| `pr_closed` | notify when a pull request closes without a merge |
| `issue_closed` | notify when an issue closes |
| `all` | enable `pr_merged`, `pr_branch`, `pr_closed`, and `issue_closed` |
| `none` | mute all discord notifications while recording milestones as `skipped_disabled` |

### environment variables

all `serve` flags support the `NIXPKGS_NOTIFIER_*` environment variables listed in the `serve` options table above. the binary also reads these global, upstream, and logging variables:

| variable | default | description |
| --- | --- | --- |
| `NIXPKGS_NOTIFIER_CONFIG` | `$XDG_CONFIG_HOME/nixpkgs-notifier/config.toml` | path to the TOML configuration file (falls back to `~/.config/nixpkgs-notifier/config.toml` and `/etc/nixpkgs-notifier/config.toml`) |
| `NIXPKGS_NOTIFIER_API_URL` | `http://127.0.0.1:8787` | daemon base URL for CLI client subcommands |
| `NIXPKGS_NOTIFIER_API_KEY` | none | bearer API key string for daemon auth and CLI client requests |
| `NIXPKGS_NOTIFIER_API_KEY_FILE` | none | path to a file containing the bearer API key |
| `NIXPKGS_NOTIFIER_GITHUB_API_URL` | `https://api.github.com` | override the github REST API root URL |
| `NIXPKGS_NOTIFIER_GITHUB_API_BASE` | none | fallback github REST API root URL when `NIXPKGS_NOTIFIER_GITHUB_API_URL` is unset |
| `RUST_LOG` | `info` | `tracing` log filter for `nixpkgs-notifier serve` |

## web dashboard

the daemon embeds all frontend assets in the binary and serves the dashboard at `GET /`. static asset routes are `/favicon.svg`, `/assets/icon.svg`, `/assets/styles.css`, and `/assets/app.js` with `Cache-Control: no-cache`.

dashboard capabilities:

- header displays the active `default_repo`, a repository and branch rule summary chip, daemon health, an `API Key` button when auth is active, and a `Poll Now` button
- read-only browsing loads without an API key prompt, while `Watch`, `Remove`, and `Poll Now` prompt lazily when the server requires a key and store it in browser `localStorage`
- watch form registers pull requests or issues using bare numbers, `#number`, `owner/repo#number`, or github URLs
- status tabs filter watched items by `Active`, `Completed`, or `All` with live counts and arrow-key navigation
- instant search filters items by repository, item number, title, base branch, merge commit SHA, or target branch

- item cards show the repository badge, github link, state, base branch, merge commit SHA, milestone pipeline, and `Remove` button
- pull request cards for `NixOS/nixpkgs` also link to the `nixpk.gs` pull request tracker
- milestone event log displays the latest 50 transitions with delivery badges (`Delivered`, `Pending`, `Baseline`, `Muted`) and error details
- background sync refreshes dashboard data every 15 seconds while the browser tab stays visible

## HTTP API

the daemon serves a JSON API under `/api/v1` on the same listener as the web dashboard. when you configure an API key, `POST /api/v1/items`, `DELETE /api/v1/items/*`, and `POST /api/v1/poll` require `Authorization: Bearer <key>` and return HTTP `401` when missing or invalid. failed requests return JSON `{"error": "<message>"}` with HTTP `400`, `401`, `404`, `502`, or `500`.

### endpoints

| method | path | status | description |
| --- | --- | --- | --- |
| `GET` | `/api/v1/health` | `200` | return `{"status": "ok"}` |
| `GET` | `/api/v1/config` | `200` | return `default_repo`, `default_rule`, `repos`, `auth_required`, and `notify_on_add` without secrets |
| `POST` | `/api/v1/items` | `201`, `200`, `401` | accept `{"input": "<item>"}` and return `WatchedItemSummary` (`201` new, `200` existing) |
| `GET` | `/api/v1/items` | `200` | list `WatchedItemSummary` items, supporting `status` (`active`, `completed`, `all`) and `repo` (`owner/repo`) |
| `DELETE` | `/api/v1/items/{number}` | `204`, `401`, `404` | remove item `{number}` in `default_repo` |
| `DELETE` | `/api/v1/items/{owner}/{repo}/{number}` | `204`, `401`, `404` | remove item `{number}` in `{owner}/{repo}` |
| `GET` | `/api/v1/events` | `200` | list `EventLogEntry` objects newest first, supporting `limit` (default `50`, clamped to `1..500`) |
| `POST` | `/api/v1/poll` | `200`, `401` | run a poll cycle and outbox flush and return `PollCycleReport` (`items_checked`, `milestones_recorded`, `notifications_sent`, `notifications_retried`) |

### API examples

```bash
# Check daemon health and public repository rules
curl -s http://127.0.0.1:8787/api/v1/health
curl -s http://127.0.0.1:8787/api/v1/config
# Watch a pull request and list active items in NixOS/nixpkgs
curl -s -X POST http://127.0.0.1:8787/api/v1/items \
  -H 'Content-Type: application/json' \
  -d '{"input": "351234"}'
curl -s 'http://127.0.0.1:8787/api/v1/items?status=active&repo=NixOS/nixpkgs'
# Trigger a manual poll, inspect recent events, and remove an item
curl -s -X POST http://127.0.0.1:8787/api/v1/poll
curl -s 'http://127.0.0.1:8787/api/v1/events?limit=20'
curl -i -X DELETE http://127.0.0.1:8787/api/v1/items/nix-community/home-manager/5432
```

## nixos and home manager modules

`flake.nix` exports `nixosModules.default` (`nixosModules.nixpkgs-notifier`) and `homeManagerModules.default` (`homeManagerModules.nixpkgs-notifier`). both modules install the CLI binary by default (`installCli = true`), configure client endpoint and API key settings, and gate the running systemd daemon behind `enable = true`.

### nixos example

the nixos module runs a hardened systemd service with `DynamicUser = true`, `StateDirectory = "nixpkgs-notifier"`, `LoadCredential`, and `/var/lib/nixpkgs-notifier/state.db`.

```nix
{
  inputs.nixpkgs-notifier.url = "github:redxtech/nixpkgs-notifier";
  outputs = { self, nixpkgs, nixpkgs-notifier }: {
    nixosConfigurations.my-host = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        nixpkgs-notifier.nixosModules.default
        {
          services.nixpkgs-notifier = {
            enable = true;
            listenAddress = "127.0.0.1:8787";
            openFirewall = false;
            pollInterval = 300;
            apiKeyFile = "/run/secrets/nixpkgs-notifier-api-key";
            discordWebhookUrlFile = "/run/secrets/nixpkgs-notifier-discord-webhook";
            githubTokenFile = "/run/secrets/nixpkgs-notifier-github-token";
            defaultRepo = "NixOS/nixpkgs";
            events = [ "pr_merged" "branch:nixos-unstable" "pr_closed" "issue_closed" ];
            repos."nix-community/home-manager" = {
              branches = [ "release-25.05" ];
              baseBranches = [ "master" ];
              events = [ "pr_merged" "pr_branch" ];
            };
            watch = [ 351234 "nix-community/home-manager#5432" ];
          };
        }
      ];
    };
  };
}
```

### home manager example

the home manager module creates `systemd.user.services.nixpkgs-notifier` when `enable = true` and stores sqlite state at `${config.xdg.stateHome}/nixpkgs-notifier/state.db`.

```nix
{
  imports = [ inputs.nixpkgs-notifier.homeManagerModules.default ];
  services.nixpkgs-notifier = {
    enable = true;
    apiKeyFile = "/run/user/1000/secrets/nixpkgs-notifier-api-key";
    discordWebhookUrlFile = "/run/user/1000/secrets/discord-webhook";
    githubTokenFile = "/run/user/1000/secrets/github-token";
    watch = [ "#351234" ];
  };
}
```

### remote CLI client example

leave `enable = false` (the default) on client machines to install the CLI binary without starting a local daemon, and point it at your remote server:

```nix
{
  imports = [ inputs.nixpkgs-notifier.homeManagerModules.default ];
  services.nixpkgs-notifier = {
    apiUrl = "https://notifier.example.com";
    apiKeyFile = "/run/secrets/nixpkgs-notifier-api-key";
  };
}
```

### module options (`services.nixpkgs-notifier`)

| option | type | default | description |
| --- | --- | --- | --- |
| `enable` | `bool` | `false` | enable the background `nixpkgs-notifier` systemd daemon |
| `installCli` | `bool` | `true` | install the CLI binary and write configured client endpoint and API key settings |
| `package` | `package` | `packages.${system}.default` | package to install and run |
| `apiUrl` | `null` or `string` | `null` | daemon HTTP(S) base URL for CLI client commands |
| `apiKey` | `null` or `string` | `null` | inline bearer API key stored in `/nix/store` for daemon auth and CLI commands |
| `apiKeyFile` | `null` or `string` | `null` | runtime bearer API key file path outside `/nix/store` for daemon auth and CLI commands |
| `configFile` | `null`, `path`, or `string` | `null` | existing TOML file path (`null` generates a TOML file from module options) |
| `listenAddress` | `string` | `"127.0.0.1:8787"` | HTTP listener socket address |
| `openFirewall` | `bool` | `false` | open the TCP port from `listenAddress` in `networking.firewall` when `enable = true` (nixos only) |
| `pollInterval` | `positive int` | `300` | seconds between github poll cycles |
| `discordWebhookUrl` | `null` or `string` | `null` | inline discord webhook URL stored in `/nix/store` |
| `discordWebhookUrlFile` | `null` or `string` | `null` | runtime secret file path outside `/nix/store` |
| `githubToken` | `null` or `string` | `null` | inline github token stored in `/nix/store` |
| `githubTokenFile` | `null` or `string` | `null` | runtime github token file path outside `/nix/store` |
| `defaultRepo` | `string` | `"NixOS/nixpkgs"` | default `owner/repo` slug for bare item numbers |
| `branches` | `null` or `list of string` | `null` | target branches for `defaultRepo` (`null` applies repository defaults) |
| `baseBranches` | `null` or `list of string` | `null` | base branches for `defaultRepo` (`null` applies repository defaults) |
| `events` | `list of string` | `["pr_merged" "pr_branch" "pr_closed" "issue_closed"]` | milestone event filter tokens |
| `notifyOnAdd` | `bool` | `true` | send a discord webhook notification when you add a new pull request or issue |
| `repos.<name>` | `attrs of submodule` | `{}` | per-repository submodule with optional `branches`, `baseBranches`, and `events` overrides |
| `watch` | `list of (positive int or string)` | `[]` | startup seed items accepting positive integers or strings |

module evaluation assertions enforce secret and repository rules:

- when `enable = true`, you must set `discordWebhookUrl`, `discordWebhookUrlFile`, or `configFile`.
- you cannot set both an inline secret option (`discordWebhookUrl`, `githubToken`, `apiKey`) and its `*File` counterpart at the same time.
- `discordWebhookUrlFile`, `githubTokenFile`, and `apiKeyFile` must point outside `/nix/store`.
- `defaultRepo` and `repos.<name>` keys must use non-empty `owner/repo` format.

## docker container

on `x86_64-linux` and `aarch64-linux`, the flake builds a layered OCI container image named `nixpkgs-notifier:latest`:

```bash
nix build .#dockerImage
docker load < result
```

the image runs `nixpkgs-notifier serve` with working directory `/data`, volume `/data`, and exposed port `8787/tcp`. it bundles TLS CA certificates and embeds no secrets. default container environment variables set `NIXPKGS_NOTIFIER_LISTEN=0.0.0.0:8787`, `NIXPKGS_NOTIFIER_DB_PATH=/data/state.db`, and `SSL_CERT_FILE`.

run the container with a persistent `/data` volume and environment variables or a mounted `NIXPKGS_NOTIFIER_CONFIG` file:

```bash
# Run with environment variables and a persistent data volume
docker run -d \
  --name nixpkgs-notifier \
  -p 127.0.0.1:8787:8787 \
  -v nixpkgs-notifier-data:/data \
  -e NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL="https://discord.com/api/webhooks/ID/TOKEN" \
  -e NIXPKGS_NOTIFIER_GITHUB_TOKEN="ghp_example" \
  nixpkgs-notifier:latest
# Run CLI client commands against the container
docker exec nixpkgs-notifier nixpkgs-notifier add 351234
docker exec nixpkgs-notifier nixpkgs-notifier list
```

publish `-p 127.0.0.1:8787:8787` to keep the web dashboard and HTTP API on host loopback only. omit `NIXPKGS_NOTIFIER_GITHUB_TOKEN` when you do not use a github token.

## development and testing

enter the nix development shell to get `rustc`, `cargo`, `clippy`, `rustfmt`, `pkg-config`, and `sqlite`:

```bash
nix develop
```

run the automated test suite, linter, formatter check, and nix flake checks:

```bash
cargo test
cargo clippy --all-targets
cargo fmt --check
nix flake check
```

`nix flake check` builds the binary and evaluates home manager module assertions on all supported systems (`x86_64-linux`, `aarch64-linux`, `x86_64-darwin`, `aarch64-darwin`). on linux, it also builds `dockerImage` and evaluates the nixos module.

### live github and discord smoke test

`scripts/live-github-test.sh` runs an end-to-end test against real github repositories and a real discord webhook. it requires `git`, `curl`, an authenticated `gh` CLI (`gh auth login`), and `jq` or `python3`. automatic repository cleanup also needs the `delete_repo` github token scope.

the script executes five automated stages:

1. create and seed a temporary github repository with `master`, `nixpkgs-unstable`, and `nixos-unstable` branches.
2. start a local `nixpkgs-notifier` daemon against that repository (default bind address `127.0.0.1:18787`).
3. create two pull requests and one issue, then register them by bare number, `owner/repo#number`, and URL.
4. merge one pull request, push `master` to both unstable branches, close the second pull request, and close the issue.
5. verify that all three items reach `completed` status and all eight discord notifications reach `delivered` status.

run the live smoke test:

```bash
./scripts/live-github-test.sh --webhook-file ./discord-webhook.txt --delete-repo
```

pass `--host 0.0.0.0` or a tailscale IP with `--pause` to inspect the live web dashboard from another machine.

script options:

- `--webhook-url <URL>` or `--webhook-file <PATH>`: set the discord webhook URL, or export `DISCORD_WEBHOOK_URL` (prompts interactively when unset)
- `--repo-name <NAME>`: set the temporary repository name under your github account (default: `nixpkgs-notifier-test-<YYYYMMDD-HHMMSS>`)
- `--public`: create a public test repository instead of a private repository
- `--host <HOST>` and `--port <PORT>`: set the local daemon bind host and TCP port (defaults: `127.0.0.1` and `18787`)
- `--bin <PATH>`: use a specific binary instead of `./result/bin/nixpkgs-notifier` (runs `nix build` when missing)

- `--keep-repo` or `--delete-repo`: keep or delete the temporary github repository without an interactive prompt
- `--pause`: wait for enter before stopping the daemon so you can inspect the web dashboard
- `-h`, `--help`: show script usage

## license

MIT
