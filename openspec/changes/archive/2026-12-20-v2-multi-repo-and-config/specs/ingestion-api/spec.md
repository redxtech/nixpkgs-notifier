# Spec Delta

## ADDED Requirements

### Requirement: Expose active repository and event configuration through HTTP API
The daemon SHALL expose `GET /api/v1/config` returning non-secret public configuration metadata (`default_repo`, default branch and event rules, and per-repository overrides) as JSON.

#### Scenario: Client fetches daemon configuration metadata
- **WHEN** a browser or HTTP client sends `GET /api/v1/config`
- **THEN** the daemon returns HTTP 200 with `default_repo`, configured target branches, and enabled event filters without exposing secret file paths or token values

## MODIFIED Requirements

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
