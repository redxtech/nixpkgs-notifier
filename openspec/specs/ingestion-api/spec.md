# ingestion-api Specification

## Purpose

Exposes a local HTTP JSON API and matching CLI subcommands so users and future web interfaces can register, inspect, and remove watched `NixOS/nixpkgs` items and view recorded milestone events.

## Requirements

### Requirement: Register watched items through HTTP API
The daemon SHALL expose `POST /api/v1/items` accepting a JSON payload with an item identifier (number, `#number`, or GitHub URL), validate and baseline the item against GitHub, persist it, and return its current metadata and milestone states as JSON.

#### Scenario: Add a new watched item
- **WHEN** a client sends `POST /api/v1/items` with `{"input": "https://github.com/NixOS/nixpkgs/pull/351234"}`
- **THEN** the daemon returns HTTP 201 with the resolved item number, kind, title, tracking status, and reached baseline milestones

#### Scenario: Add an item that is already watched
- **WHEN** a client sends `POST /api/v1/items` for an item number that is already stored as active
- **THEN** the daemon returns HTTP 200 with the existing item state without creating a duplicate record or duplicate baseline events

### Requirement: List and filter watched items through HTTP API
The daemon SHALL expose `GET /api/v1/items` returning watched items as JSON, supporting filtering by status (`active`, `completed`, or `all`).

#### Scenario: List active watched items by default
- **WHEN** a client sends `GET /api/v1/items` without query parameters or with `?status=active`
- **THEN** the daemon returns HTTP 200 with all currently active watched items and their reached milestones

#### Scenario: List completed watched items
- **WHEN** a client sends `GET /api/v1/items?status=completed`
- **THEN** the daemon returns HTTP 200 with items that have reached a terminal state

### Requirement: Remove watched items through HTTP API
The daemon SHALL expose `DELETE /api/v1/items/{owner}/{repo}/{number}` to remove a watched item in an explicit repository and `DELETE /api/v1/items/{number}` to remove an item in `default_repo`, and the CLI `remove` subcommand SHALL accept bare numbers, `owner/repo#number`, or GitHub URLs.

#### Scenario: Delete an existing watched item
- **WHEN** a client sends `DELETE /api/v1/items/351234` for an item stored under `default_repo`
- **THEN** the daemon removes item `351234` in `default_repo` from active monitoring and returns HTTP 204

#### Scenario: Delete an explicit repository item
- **WHEN** a client sends `DELETE /api/v1/items/nix-community/home-manager/5432` for a stored item
- **THEN** the daemon removes `nix-community/home-manager#5432` and returns HTTP 204

#### Scenario: Delete an unknown item
- **WHEN** a client sends `DELETE /api/v1/items/99999999` or `DELETE /api/v1/items/owner/repo/99999999` for an item that is not stored
- **THEN** the daemon returns HTTP 404 with a JSON error message

### Requirement: Query milestone event log through HTTP API
The daemon SHALL expose `GET /api/v1/events` returning recorded milestone transitions and their notification delivery states in reverse chronological order, with an optional limit query parameter.

#### Scenario: Fetch recent milestone events
- **WHEN** a client sends `GET /api/v1/events?limit=20`
- **THEN** the daemon returns HTTP 200 with up to 20 milestone events ordered newest first, including item number, milestone kind, timestamp, and delivery state

### Requirement: Provide CLI subcommands backed by the HTTP API
The binary SHALL provide `serve` to run the daemon and `add`, `list`, `remove`, `events`, and `poll` subcommands that talk to the configured daemon HTTP address and attach `Authorization: Bearer <key>` when an API key or API key file is configured.

#### Scenario: Add and list items from the CLI
- **WHEN** a user runs `nixpkgs-notifier add 351234` followed by `nixpkgs-notifier list`
- **THEN** `add` prints the resolved item title and current milestone summary, and `list` displays item `351234` in the active table

#### Scenario: CLI reports unreachable daemon clearly
- **WHEN** a user runs `nixpkgs-notifier list` while the daemon is not listening on the configured HTTP address
- **THEN** the CLI exits with a non-zero status code and prints an error stating the target daemon URL that refused connection

#### Scenario: CLI authenticates against an API-key-protected daemon
- **WHEN** the daemon requires an API key and the CLI resolves a matching key from `--api-key`, `--api-key-file`, environment variables, or TOML configuration
- **THEN** `nixpkgs-notifier add`, `remove`, and `poll` send `Authorization: Bearer <key>` and complete without HTTP 401 errors

### Requirement: Trigger on-demand poll cycle through HTTP API and CLI
The daemon SHALL expose `POST /api/v1/poll` to execute an immediate GitHub poll cycle and webhook outbox flush and return JSON summary counts (`items_checked`, `milestones_recorded`, `notifications_sent`, `notifications_retried`), and the CLI SHALL provide a `poll` subcommand calling that endpoint.

#### Scenario: Client triggers an immediate poll cycle
- **WHEN** a client sends `POST /api/v1/poll` or runs `nixpkgs-notifier poll`
- **THEN** the daemon runs a poll cycle and outbox flush and returns HTTP 200 with the JSON poll summary counts

### Requirement: Expose active repository and event configuration through HTTP API
The daemon SHALL expose `GET /api/v1/config` returning non-secret public configuration metadata (`default_repo`, default branch and event rules, per-repository overrides, and `auth_required` boolean) as JSON.

#### Scenario: Client fetches daemon configuration metadata
- **WHEN** a browser or HTTP client sends `GET /api/v1/config`
- **THEN** the daemon returns HTTP 200 with `default_repo`, configured target branches, enabled event filters, and `auth_required` without exposing secret file paths, webhook URLs, or API key values

### Requirement: Protect mutating and poll HTTP routes with optional Bearer API key
When an API key is configured on the daemon, the HTTP server SHALL require a matching `Authorization: Bearer <key>` header on `POST /api/v1/items`, `DELETE /api/v1/items/{number}`, `DELETE /api/v1/items/{owner}/{repo}/{number}`, and `POST /api/v1/poll`, returning HTTP `401 Unauthorized` with JSON `{"error": ...}` when missing or invalid, while keeping `GET` routes accessible without authentication.

#### Scenario: Reject unauthenticated mutation when API key is configured
- **WHEN** the daemon runs with an API key configured and a client sends `POST /api/v1/items`, `DELETE /api/v1/items/351234`, or `POST /api/v1/poll` without a matching `Authorization: Bearer <key>` header
- **THEN** the daemon returns HTTP 401 with `WWW-Authenticate: Bearer` and a JSON error body without modifying state or polling GitHub

#### Scenario: Allow read routes without API key and mutations with valid Bearer token
- **WHEN** the daemon runs with an API key configured
- **THEN** `GET /api/v1/items`, `GET /api/v1/events`, `GET /api/v1/config`, and `GET /api/v1/health` succeed without an `Authorization` header, and write or poll requests succeed when they supply `Authorization: Bearer <key>`
