## ADDED Requirements

### Requirement: Protect mutating and poll HTTP routes with optional Bearer API key
When an API key is configured on the daemon, the HTTP server SHALL require a matching `Authorization: Bearer <key>` header on `POST /api/v1/items`, `DELETE /api/v1/items/{number}`, `DELETE /api/v1/items/{owner}/{repo}/{number}`, and `POST /api/v1/poll`, returning HTTP `401 Unauthorized` with JSON `{"error": ...}` when missing or invalid, while keeping `GET` routes accessible without authentication.

#### Scenario: Reject unauthenticated mutation when API key is configured
- **WHEN** the daemon runs with an API key configured and a client sends `POST /api/v1/items`, `DELETE /api/v1/items/351234`, or `POST /api/v1/poll` without a matching `Authorization: Bearer <key>` header
- **THEN** the daemon returns HTTP 401 with `WWW-Authenticate: Bearer` and a JSON error body without modifying state or polling GitHub

#### Scenario: Allow read routes without API key and mutations with valid Bearer token
- **WHEN** the daemon runs with an API key configured
- **THEN** `GET /api/v1/items`, `GET /api/v1/events`, `GET /api/v1/config`, and `GET /api/v1/health` succeed without an `Authorization` header, and write or poll requests succeed when they supply `Authorization: Bearer <key>`

## MODIFIED Requirements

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

### Requirement: Expose active repository and event configuration through HTTP API
The daemon SHALL expose `GET /api/v1/config` returning non-secret public configuration metadata (`default_repo`, default branch and event rules, per-repository overrides, and `auth_required` boolean) as JSON.

#### Scenario: Client fetches daemon configuration metadata
- **WHEN** a browser or HTTP client sends `GET /api/v1/config`
- **THEN** the daemon returns HTTP 200 with `default_repo`, configured target branches, enabled event filters, and `auth_required` without exposing secret file paths, webhook URLs, or API key values
