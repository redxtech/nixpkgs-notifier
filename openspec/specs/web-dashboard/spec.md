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
The web dashboard SHALL provide an ingestion form that submits a bare number, `#number`, or `NixOS/nixpkgs` GitHub URL to `POST /api/v1/items`, displays the registration outcome or validation error, and refreshes the watched item list.

#### Scenario: User adds a pull request from the browser form
- **WHEN** a user submits a valid `NixOS/nixpkgs` pull request identifier in the dashboard form
- **THEN** the dashboard posts `{"input": ...}` to `POST /api/v1/items`, shows confirmation with the resolved item title, and updates the displayed item list

### Requirement: Display, filter, and remove watched items
The web dashboard SHALL display watched items from `GET /api/v1/items` with status tabs (`active`, `completed`, `all`), milestone progress badges, GitHub and PR tracker links, and an unwatch control calling `DELETE /api/v1/items/{number}`.

#### Scenario: User switches status filter and unwatches an item
- **WHEN** a user filters watched items in the dashboard or clicks the remove action for item `351234`
- **THEN** the dashboard queries `GET /api/v1/items?status=...` or sends `DELETE /api/v1/items/351234` and removes the deleted item from the rendered list

### Requirement: Display milestone event log and manual poll trigger
The web dashboard SHALL render recent milestone transitions and webhook delivery statuses from `GET /api/v1/events` and provide a control that calls `POST /api/v1/poll` to run an immediate poll cycle and refresh displayed data.

#### Scenario: User triggers manual poll from the dashboard
- **WHEN** a user clicks the manual poll button in the dashboard header
- **THEN** the dashboard sends `POST /api/v1/poll`, displays the returned poll summary counts, and reloads watched items and milestone events
