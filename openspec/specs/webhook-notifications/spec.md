# webhook-notifications Specification

## Purpose

Delivers milestone alerts to a configured Discord webhook with structured embeds while preventing duplicate alerts and retrying transient delivery failures.

## Requirements

### Requirement: Deliver Discord webhook embeds for new milestones
When a watched item reaches a non-baseline milestone, the daemon SHALL send an HTTP POST request to the configured Discord webhook URL containing an embed with the item number, title, milestone label, timestamp, and GitHub link.

#### Scenario: Pull request lands in nixos-unstable
- **WHEN** watched pull request `351234` newly reaches the `pr_nixos_unstable` milestone
- **THEN** the daemon posts a Discord webhook embed linking to `https://github.com/NixOS/nixpkgs/pull/351234`, naming the pull request title, and indicating that it landed in `nixos-unstable`

#### Scenario: Issue closes
- **WHEN** watched issue `351235` newly reaches the `issue_closed` milestone
- **THEN** the daemon posts a Discord webhook embed linking to `https://github.com/NixOS/nixpkgs/issues/351235`, naming the issue title, and indicating that the issue closed

### Requirement: Deduplicate milestone notifications across restarts
The daemon SHALL persist notification state per `(item_number, milestone)` and MUST NOT send a second webhook message for a milestone already marked delivered.

#### Scenario: Daemon restarts after delivering a milestone
- **WHEN** the daemon delivers the `pr_merged` webhook for item `351234` and restarts before the next poll cycle
- **THEN** subsequent poll cycles do not resend the `pr_merged` webhook for item `351234`

### Requirement: Retry failed or rate-limited webhook deliveries
When a Discord webhook request fails due to a network error, HTTP 5xx response, or HTTP 429 rate limit, the daemon SHALL keep the event pending in the persistent outbox and retry delivery with backoff without losing the milestone event.

#### Scenario: Discord returns HTTP 429 or transient 5xx
- **WHEN** Discord responds to a webhook delivery attempt with HTTP 429 or HTTP 503
- **THEN** the daemon keeps the milestone notification marked pending, records the failure attempt, and retries delivery on a later outbox pass
