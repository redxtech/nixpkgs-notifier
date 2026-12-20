# webhook-notifications specification

## Purpose

delivers milestone alerts to a configured discord webhook with structured embeds while preventing duplicate alerts and retrying transient delivery failures.

## Requirements

### Requirement: deliver discord webhook embeds for new milestones
when a watched item reaches a non-baseline milestone enabled by the repository's `events` filter, the daemon SHALL send an HTTP POST request to the configured discord webhook URL containing an embed with `owner/repo#number`, title, milestone label, timestamp, and github link, including the `nixpk.gs` tracker link only when the repository is `NixOS/nixpkgs`.

#### Scenario: pull request lands in nixos-unstable
- **WHEN** watched pull request `NixOS/nixpkgs#351234` newly reaches `branch:nixos-unstable` with branch notifications enabled
- **THEN** the daemon posts a discord webhook embed naming `NixOS/nixpkgs#351234`, linking to `https://github.com/NixOS/nixpkgs/pull/351234` and `nixpk.gs`, and indicating that it landed in `nixos-unstable`

#### Scenario: issue closes
- **WHEN** watched issue `NixOS/nixpkgs#351235` newly reaches the `issue_closed` milestone with issue notifications enabled
- **THEN** the daemon posts a discord webhook embed naming `NixOS/nixpkgs#351235`, linking to `https://github.com/NixOS/nixpkgs/issues/351235`, and indicating that the issue closed

#### Scenario: external repository pull request merges
- **WHEN** watched pull request `nix-community/home-manager#5432` newly reaches `pr_merged` with merge notifications enabled
- **THEN** the daemon posts a discord webhook embed naming `nix-community/home-manager#5432` and linking to github without attaching a `nixpk.gs` tracker field

### Requirement: deduplicate milestone notifications across restarts
the daemon SHALL persist notification state per `(item_number, milestone)` and MUST NOT send a second webhook message for a milestone already marked delivered.

#### Scenario: daemon restarts after delivering a milestone
- **WHEN** the daemon delivers the `pr_merged` webhook for item `351234` and restarts before the next poll cycle
- **THEN** subsequent poll cycles do not resend the `pr_merged` webhook for item `351234`

### Requirement: retry failed or rate-limited webhook deliveries
when a discord webhook request fails due to a network error, HTTP 5xx response, or HTTP 429 rate limit, the daemon SHALL keep the event pending in the persistent outbox and retry delivery with backoff without losing the milestone event.

#### Scenario: discord returns HTTP 429 or transient 5xx
- **WHEN** discord responds to a webhook delivery attempt with HTTP 429 or HTTP 503
- **THEN** the daemon keeps the milestone notification marked pending, records the failure attempt, and retries delivery on a later outbox pass

### Requirement: filter notifications according to configured event triggers
when a watched item reaches a non-baseline milestone that is excluded from the effective `events` configuration for its repository, the daemon SHALL record the milestone with delivery status `skipped_disabled` and MUST NOT send a webhook message.

#### Scenario: muted merge event skips webhook while branch landing notifies
- **WHEN** a repository configures `events = ["branch:nixos-unstable"]` and a watched pull request merges and later lands in `nixos-unstable`
- **THEN** the daemon records `pr_merged` as `skipped_disabled` without sending a webhook and delivers a webhook when `branch:nixos-unstable` is reached
