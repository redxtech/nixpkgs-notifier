# Spec Delta

## ADDED Requirements

### Requirement: Filter notifications according to configured event triggers
When a watched item reaches a non-baseline milestone that is excluded from the effective `events` configuration for its repository, the daemon SHALL record the milestone with delivery status `skipped_disabled` and MUST NOT send a webhook message.

#### Scenario: Muted merge event skips webhook while branch landing notifies
- **WHEN** a repository configures `events = ["branch:nixos-unstable"]` and a watched pull request merges and later lands in `nixos-unstable`
- **THEN** the daemon records `pr_merged` as `skipped_disabled` without sending a webhook and delivers a webhook when `branch:nixos-unstable` is reached

## MODIFIED Requirements

### Requirement: Deliver Discord webhook embeds for new milestones
When a watched item reaches a non-baseline milestone enabled by the repository's `events` filter, the daemon SHALL send an HTTP POST request to the configured Discord webhook URL containing an embed with `owner/repo#number`, title, milestone label, timestamp, and GitHub link, including the `nixpk.gs` tracker link only when the repository is `NixOS/nixpkgs`.

#### Scenario: Pull request lands in nixos-unstable
- **WHEN** watched pull request `NixOS/nixpkgs#351234` newly reaches `branch:nixos-unstable` with branch notifications enabled
- **THEN** the daemon posts a Discord webhook embed naming `NixOS/nixpkgs#351234`, linking to `https://github.com/NixOS/nixpkgs/pull/351234` and `nixpk.gs`, and indicating that it landed in `nixos-unstable`

#### Scenario: Issue closes
- **WHEN** watched issue `NixOS/nixpkgs#351235` newly reaches the `issue_closed` milestone with issue notifications enabled
- **THEN** the daemon posts a Discord webhook embed naming `NixOS/nixpkgs#351235`, linking to `https://github.com/NixOS/nixpkgs/issues/351235`, and indicating that the issue closed

#### Scenario: External repository pull request merges
- **WHEN** watched pull request `nix-community/home-manager#5432` newly reaches `pr_merged` with merge notifications enabled
- **THEN** the daemon posts a Discord webhook embed naming `nix-community/home-manager#5432` and linking to GitHub without attaching a `nixpk.gs` tracker field
