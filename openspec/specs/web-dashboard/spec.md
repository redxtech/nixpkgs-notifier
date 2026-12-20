# web-dashboard Specification

## Purpose

Serves an embedded browser dashboard from the `nixpkgs-notifier` daemon so users can add pull requests and issues, monitor active and completed items, trigger polls, and inspect milestone history without external static files.

## Requirements

### Requirement: Serve embedded dashboard HTML and static assets
The daemon SHALL serve the web dashboard HTML document at `GET /` and its embedded stylesheet, JavaScript bundle, and icon assets under `/assets/` directly from the compiled binary with matching `Content-Type` headers.

#### Scenario: Browser loads root dashboard page
- **WHEN** a browser or HTTP client sends `GET /` to the running daemon
- **THEN** the daemon returns HTTP 200 with `text/html; charset=utf-8` containing the web dashboard shell

#### Scenario: Browser loads embedded static assets
- **WHEN** a browser requests `/assets/styles.css`, `/assets/app.js`, or `/assets/icon.svg`
- **THEN** the daemon returns HTTP 200 with the corresponding CSS, JavaScript, or SVG `Content-Type` header from embedded binary data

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

### Requirement: Display milestone event log and manual poll trigger
The web dashboard SHALL render recent milestone transitions and webhook delivery statuses from `GET /api/v1/events` and provide a control that calls `POST /api/v1/poll` to run an immediate poll cycle and refresh displayed data.

#### Scenario: User triggers manual poll from the dashboard
- **WHEN** a user clicks the manual poll button in the dashboard header
- **THEN** the dashboard sends `POST /api/v1/poll`, displays the returned poll summary counts, and reloads watched items and milestone events

### Requirement: Support lazy API key entry for protected dashboard actions
When `GET /api/v1/config` reports `auth_required: true`, the web dashboard SHALL load and display watched items and events without an immediate prompt, provide an unobtrusive header control to set or clear a `localStorage` API key, and prompt for the API key lazily when the user initiates a protected action (`Watch`, `Remove`, or `Poll Now`) without a valid key, automatically resuming that action once the key is entered.

#### Scenario: Read-only dashboard visit does not prompt for API key
- **WHEN** a user opens `GET /` on a daemon with `auth_required: true` and has no stored API key
- **THEN** the dashboard renders watched items and milestone events normally without opening a blocking prompt on load

#### Scenario: First protected action prompts for API key and resumes
- **WHEN** a user without a valid stored API key clicks `Watch`, `Remove`, or `Poll Now` on a daemon with `auth_required: true`
- **THEN** the dashboard opens the API key input, saves the entered key in `localStorage`, and executes the requested action with `Authorization: Bearer <key>`
