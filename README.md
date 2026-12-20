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
| `pr_merged` | pull request merges into its target base branch |
| `branch:<name>` | merge commit reaches the configured target branch `<name>` |
| `pr_closed` | pull request closes without a merge |
| `issue_closed` | issue closes |

for `NixOS/nixpkgs`, default `base_branches` are `master`, `staging`, and `staging-next`. default downstream `branches` are `nixpkgs-unstable` and `nixos-unstable`.

when a pull request merges into a matching base branch, the daemon checks each configured target branch. it queries the branch head ref with `If-None-Match` and compares the merge commit only after the branch advances.

when a pull request targets a non-matching base branch, tracking completes immediately at `pr_merged`. other repositories default to `branches = []` and `base_branches = ["*"]` unless you configure custom rules. unconfigured repositories also inherit the top-level `events` filter.

### baseline snapshots and delivery states

when you add an item, the daemon inspects its current github state first. any milestone already reached at registration time receives `skipped_baseline` status and sends no discord alert. if a merged pull request still awaits downstream branches, it stays `active` and alerts on future landings.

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
- `--config <CONFIG>`: set the TOML configuration file path (env: `NIXPKGS_NOTIFIER_CONFIG`)
- `-h`, `--help`: print help output
- `-V`, `--version`: print version information

client commands resolve the daemon URL in this order:

1. `--api-url`
2. `NIXPKGS_NOTIFIER_API_URL`
3. `api_url` in `--config` or `NIXPKGS_NOTIFIER_CONFIG`
4. `http://<listen>` from `listen` in `--config` or `NIXPKGS_NOTIFIER_CONFIG`
5. `http://127.0.0.1:8787`

### subcommands

- `nixpkgs-notifier serve [OPTIONS]`: run the polling daemon, HTTP API server, and web dashboard (`SIGINT` and `SIGTERM` trigger graceful shutdown)
- `nixpkgs-notifier add <INPUT>`: register a pull request or issue by number, `#number`, `owner/repo#number`, or github URL
- `nixpkgs-notifier list [--status <active|completed|all>] [--repo <owner/repo>]`: print watched items in a table (`--status` defaults to `active`)

- `nixpkgs-notifier remove <TARGET>`: delete a watched item by number, `#number`, `owner/repo#number`, or github URL
- `nixpkgs-notifier events [--limit <LIMIT>]`: print recent milestone events and delivery states (`--limit` defaults to `20`)
- `nixpkgs-notifier poll`: run an immediate github poll cycle and flush due webhook notifications

### `serve` options

daemon and storage flags:

- `--listen <ADDR>`: bind address for the HTTP server (default: `127.0.0.1:8787`)
- `--db-path <PATH>`: database file path for sqlite state (default: `state.db`)
- `--poll-interval-secs <SECS>`: seconds between github poll cycles, greater than `0` (default: `300`)

secret flags:

- `--discord-webhook-url <URL>`: webhook URL string for discord alerts (conflicts with `--discord-webhook-url-file`)
- `--discord-webhook-url-file <PATH>`: file containing the discord webhook URL
- `--github-token <TOKEN>`: personal access token string for github (conflicts with `--github-token-file`)
- `--github-token-file <PATH>`: file containing a github personal access token

repository and event flags:

- `--default-repo <OWNER/REPO>`: default repository for bare numbers (default: `NixOS/nixpkgs`)
- `--branches <LIST>`: comma-separated downstream branches to track for `default_repo`
- `--no-branches`: disable downstream branch tracking for `default_repo` (conflicts with `--branches`)
- `--base-branches <LIST>`: comma-separated base branches that trigger downstream tracking in `default_repo`
- `--events <LIST>`: comma-separated notification event tokens (default: `pr_merged,pr_branch,pr_closed,issue_closed`)
- `--watch <ITEM>`: item to seed on startup (repeatable flag)

## configuration

### precedence

daemon options resolve in this order:

1. CLI flags on `nixpkgs-notifier serve`
2. environment variables
3. TOML configuration file (`--config` or `NIXPKGS_NOTIFIER_CONFIG`)
4. built-in defaults

the `watch` list merges entries from the TOML file, `NIXPKGS_NOTIFIER_WATCH`, and `--watch` in order without duplicates. startup seeding logs a warning on invalid or unreachable items and continues starting the daemon.

### TOML configuration file

the parser rejects unknown keys in both top-level settings and `[repos."owner/repo"]` tables.

```toml
# Optional client URL override for CLI commands sharing this file
api_url = "http://127.0.0.1:8787"
listen = "127.0.0.1:8787"
db_path = "/var/lib/nixpkgs-notifier/state.db"
poll_interval_secs = 300
discord_webhook_url_file = "/run/secrets/discord-webhook"
github_token_file = "/run/secrets/github-token"
default_repo = "NixOS/nixpkgs"
branches = ["nixpkgs-unstable", "nixos-unstable"]
base_branches = ["master", "staging", "staging-next"]
events = ["pr_merged", "pr_branch", "pr_closed", "issue_closed"]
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
- `listen`: bind address for the TCP listener (default: `"127.0.0.1:8787"`)
- `db_path`: file path for sqlite state (default: `"state.db"`)
- `poll_interval_secs`: positive integer poll interval in seconds (default: `300`)

- `discord_webhook_url` or `discord_webhook_url_file`: required discord webhook source
- `github_token` or `github_token_file`: optional github token to raise rate limits from 60 to 5,000 requests per hour
- `default_repo`: repository slug in `owner/repo` format for bare item numbers (default: `"NixOS/nixpkgs"`)

- `branches`: downstream target branches for `default_repo`
- `base_branches`: base branches eligible for downstream tracking in `default_repo` (`"*"` matches every base branch)
- `events`: global milestone notification filter tokens (default: `["pr_merged", "pr_branch", "pr_closed", "issue_closed"]`)
- `watch`: list of item identifiers or URLs to register at daemon startup
- `[repos."owner/repo"]`: per-repository table accepting optional `branches`, `base_branches`, and `events` keys (omitted `events` inherit top-level `events`)

### event filter tokens

valid values for `events`, `--events`, and `NIXPKGS_NOTIFIER_EVENTS`:

- `pr_merged`: notify when a pull request merges
- `pr_branch` or `branch:*`: notify when a merge commit lands in any tracked target branch
- `branch:<name>`: notify when a merge commit lands in `<name>` (legacy aliases: `pr_nixpkgs_unstable`, `pr_nixos_unstable`)
- `pr_closed`: notify when a pull request closes without a merge

- `issue_closed`: notify when an issue closes
- `all`: enable `pr_merged`, `pr_branch`, `pr_closed`, and `issue_closed`
- `none`: mute all discord notifications while recording milestones as `skipped_disabled`

### environment variables

daemon and client variables:

- `NIXPKGS_NOTIFIER_CONFIG`: path to the TOML configuration file
- `NIXPKGS_NOTIFIER_API_URL`: daemon base URL for CLI client commands
- `NIXPKGS_NOTIFIER_LISTEN`: socket address for the HTTP server
- `NIXPKGS_NOTIFIER_DB_PATH`: file path for the sqlite database
- `NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS`: positive integer poll interval in seconds

secret variables:

- `NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL`: webhook URL string for discord
- `NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL_FILE`: path to a file containing the discord webhook URL
- `NIXPKGS_NOTIFIER_GITHUB_TOKEN`: personal access token string for github
- `NIXPKGS_NOTIFIER_GITHUB_TOKEN_FILE`: path to a file containing the github token

repository and runtime variables:

- `NIXPKGS_NOTIFIER_DEFAULT_REPO`: default `owner/repo` slug
- `NIXPKGS_NOTIFIER_BRANCHES`: comma-separated target branches for `default_repo` (set `""` or `"none"` to clear)
- `NIXPKGS_NOTIFIER_BASE_BRANCHES`: comma-separated base branches for `default_repo`
- `NIXPKGS_NOTIFIER_EVENTS`: comma-separated event filter tokens
- `NIXPKGS_NOTIFIER_WATCH`: comma-separated items to register at startup

upstream and logging variables:

- `NIXPKGS_NOTIFIER_GITHUB_API_URL`: override the github REST API root URL (default: `https://api.github.com`)
- `NIXPKGS_NOTIFIER_GITHUB_API_BASE`: fallback github REST API root URL when `NIXPKGS_NOTIFIER_GITHUB_API_URL` is unset
- `RUST_LOG`: `tracing` log filter for `serve` (default: `info`)

## web dashboard

the daemon embeds all frontend assets in the binary and serves the dashboard at `GET /`. static asset routes are `/favicon.svg`, `/assets/icon.svg`, `/assets/styles.css`, and `/assets/app.js` with `Cache-Control: no-cache`.

dashboard capabilities:

- header displays the active `default_repo`, a repository and branch rule summary chip, daemon health, and a `Poll Now` button
- watch form registers pull requests or issues using bare numbers, `#number`, `owner/repo#number`, or github URLs
- status tabs filter watched items by `Active`, `Completed`, or `All` with live counts and arrow-key navigation
- instant search filters items by repository, item number, title, base branch, merge commit SHA, or target branch

- item cards show the repository badge, github link, state, base branch, merge commit SHA, milestone pipeline, and `Remove` button
- pull request cards for `NixOS/nixpkgs` also link to the `nixpk.gs` pull request tracker
- milestone event log displays the latest 50 transitions with delivery badges (`Delivered`, `Pending`, `Baseline`, `Muted`) and error details
- background sync refreshes dashboard data every 15 seconds while the browser tab stays visible

## HTTP API

the daemon serves a JSON API under `/api/v1` on the same listener as the web dashboard. failed requests return JSON `{"error": "<message>"}` with HTTP `400`, `404`, `502`, or `500`.

### endpoints

- `GET /api/v1/health`: return `200 OK` with `{"status": "ok"}`
- `GET /api/v1/config`: return `200 OK` with `default_repo`, `default_rule`, and configured `repos` (never exposes secrets)
- `POST /api/v1/items`: accept `{"input": "<item>"}` and return `WatchedItemSummary` (`201 Created` when new, `200 OK` when existing)
- `GET /api/v1/items`: return `WatchedItemSummary` list, supporting `status` (`active`, `completed`, `all`) and `repo` (`owner/repo`) query parameters

- `DELETE /api/v1/items/{number}`: remove item `{number}` in `default_repo` (`204 No Content`, or `404 Not Found`)
- `DELETE /api/v1/items/{owner}/{repo}/{number}`: remove item `{number}` in `{owner}/{repo}` (`204 No Content`, or `404 Not Found`)
- `GET /api/v1/events`: return `EventLogEntry` objects newest first, supporting `limit` (default `50`, clamped to `1..500`)
- `POST /api/v1/poll`: run a poll cycle and outbox flush, returning `PollCycleReport` (`items_checked`, `milestones_recorded`, `notifications_sent`, `notifications_retried`)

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

`flake.nix` exports `nixosModules.default` (`nixosModules.nixpkgs-notifier`) and `homeManagerModules.default` (`homeManagerModules.nixpkgs-notifier`). both modules configure `services.nixpkgs-notifier`, install the CLI binary, and set `NIXPKGS_NOTIFIER_API_URL` when `listenAddress` differs from `127.0.0.1:8787`.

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
            pollInterval = 300;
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

the home manager module creates `systemd.user.services.nixpkgs-notifier` and stores sqlite state at `${config.xdg.stateHome}/nixpkgs-notifier/state.db`.

```nix
{
  imports = [ inputs.nixpkgs-notifier.homeManagerModules.default ];
  services.nixpkgs-notifier = {
    enable = true;
    discordWebhookUrlFile = "/run/user/1000/secrets/discord-webhook";
    githubTokenFile = "/run/user/1000/secrets/github-token";
    watch = [ "#351234" ];
  };
}
```

### module options (`services.nixpkgs-notifier`)

- `enable`: enable the `nixpkgs-notifier` service (boolean, default: `false`)
- `package`: package to install and run (default: flake `packages.${system}.default`)
- `configFile`: optional path to an existing TOML file (`null` generates a TOML file from module options)
- `listenAddress`: HTTP listener socket address (string, default: `"127.0.0.1:8787"`)
- `pollInterval`: seconds between github poll cycles (positive integer, default: `300`)

- `discordWebhookUrl`: inline discord webhook URL stored in `/nix/store` (`null` or string, default: `null`)
- `discordWebhookUrlFile`: runtime secret file path outside `/nix/store` (`null` or string, default: `null`)
- `githubToken`: inline github token stored in `/nix/store` (`null` or string, default: `null`)
- `githubTokenFile`: runtime github token file path outside `/nix/store` (`null` or string, default: `null`)
- `defaultRepo`: default `owner/repo` slug (string, default: `"NixOS/nixpkgs"`)

- `branches`: target branches for `defaultRepo`, or repository defaults when `null` (`null` or list of strings, default: `null`)
- `baseBranches`: base branches for `defaultRepo`, or repository defaults when `null` (`null` or list of strings, default: `null`)
- `events`: milestone event tokens (list of strings, default: `["pr_merged", "pr_branch", "pr_closed", "issue_closed"]`)
- `repos.<name>`: per-repository submodule with optional `branches`, `baseBranches`, and `events` overrides (default: `{}`)
- `watch`: startup seed items accepting positive integers or strings (list, default: `[]`)

module evaluation assertions enforce secret and repository rules:

- you must set `discordWebhookUrl`, `discordWebhookUrlFile`, or `configFile`.
- you cannot set both an inline secret option and its `*File` counterpart at the same time.
- `discordWebhookUrlFile` and `githubTokenFile` must point outside `/nix/store`.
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
5. verify that all three items reach `completed` status and all five discord notifications reach `delivered` status.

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
