# Spec Delta

## MODIFIED Requirements

### Requirement: Ingest watched items from the web dashboard
The web dashboard SHALL provide an ingestion form that accepts a bare number, `#number`, `owner/repo#number`, or any GitHub pull request or issue URL, submits it to `POST /api/v1/items`, displays the resolved `owner/repo#number` confirmation or error, and refreshes the watched item list.

#### Scenario: User adds a pull request from the browser form
- **WHEN** a user submits a valid `NixOS/nixpkgs` or external `owner/repo#number` / GitHub pull request identifier in the dashboard form
- **THEN** the dashboard posts `{"input": ...}` to `POST /api/v1/items`, shows confirmation with the resolved `owner/repo#number` and item title, and updates the displayed item list

### Requirement: Display, filter, and remove watched items
The web dashboard SHALL display watched items from `GET /api/v1/items` with repository labels, status tabs (`active`, `completed`, `all`), dynamic branch milestone pipelines derived from each item's `target_branches`, GitHub links (plus `nixpk.gs` links only for `NixOS/nixpkgs`), and an unwatch control calling `DELETE /api/v1/items/{owner}/{repo}/{number}`.

#### Scenario: User switches status filter and unwatches an item
- **WHEN** a user filters watched items in the dashboard or clicks the remove action for an item such as `NixOS/nixpkgs#351234` or `nix-community/home-manager#5432`
- **THEN** the dashboard queries `GET /api/v1/items?status=...` or sends `DELETE /api/v1/items/{owner}/{repo}/{number}` and removes the deleted item from the rendered list
