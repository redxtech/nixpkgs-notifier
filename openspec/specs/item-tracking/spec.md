# item-tracking Specification

## Purpose

Tracks `NixOS/nixpkgs` pull requests and issues on GitHub, evaluates lifecycle and channel propagation milestones, and stops polling items once they reach a terminal state.

## Requirements

### Requirement: Resolve item kind from number or URL
The system SHALL accept a bare item number, a `#`-prefixed number, or a `NixOS/nixpkgs` GitHub pull request or issue URL and automatically determine whether the target item is a pull request or an issue.

#### Scenario: Bare number resolves to a pull request
- **WHEN** a user submits `351234` and GitHub item `351234` in `NixOS/nixpkgs` includes pull request metadata
- **THEN** the system stores item `351234` with kind `pr` and records its title, state, and base branch

#### Scenario: Bare number resolves to an issue
- **WHEN** a user submits `#351235` and GitHub item `351235` in `NixOS/nixpkgs` has no pull request metadata
- **THEN** the system stores item `351235` with kind `issue` and records its title and state

#### Scenario: Reject non-nixpkgs or missing item
- **WHEN** a user submits a URL for another repository or an item number that returns HTTP 404 from GitHub
- **THEN** the system rejects the submission with a validation or not-found error and stores nothing

### Requirement: Baseline existing milestones on initial registration
When a user adds a watched item, the system SHALL evaluate its current GitHub state and channel presence immediately. The system SHALL record already-reached milestones as baseline history without queuing notifications and monitor only unreached future milestones.

#### Scenario: Already-merged pull request not yet in unstable channels
- **WHEN** a user adds a pull request that is already merged into `master` and has not yet landed in `nixpkgs-unstable` or `nixos-unstable`
- **THEN** the system marks the `merged` milestone as reached at baseline without queuing a notification
- **AND** the system keeps the pull request active to monitor `nixpkgs-unstable` and `nixos-unstable`

#### Scenario: Already-terminal item added
- **WHEN** a user adds an issue that is already closed or a pull request that has already landed in both `nixpkgs-unstable` and `nixos-unstable`
- **THEN** the system records the current terminal milestones at baseline without queuing notifications and marks the item completed

### Requirement: Detect issue closure
The system SHALL poll active watched issues and record the `closed` milestone when an issue transitions from open to closed.

#### Scenario: Open issue closes on GitHub
- **WHEN** a watched open issue changes state to `closed` during a poll cycle
- **THEN** the system records the `issue_closed` milestone, queues a notification event, and marks the issue completed so future cycles do not poll it

### Requirement: Detect pull request closure and merge
The system SHALL poll active unmerged pull requests and distinguish between a pull request closed without merging and a pull request merged with a merge commit SHA.

#### Scenario: Pull request closes without merging
- **WHEN** a watched open pull request changes state to `closed` with `merged_at` unset
- **THEN** the system records the `pr_closed` milestone, queues a notification event, and marks the pull request completed

#### Scenario: Pull request merges into main pipeline branch
- **WHEN** a watched open pull request targeting `master`, `staging`, or `staging-next` merges with a `merge_commit_sha`
- **THEN** the system records the `pr_merged` milestone with `merge_commit_sha`, queues a notification event, and keeps the item active for unstable channel checks

#### Scenario: Pull request targeting non-unstable release branch merges
- **WHEN** a watched open pull request targeting a release branch such as `release-26.05` merges
- **THEN** the system records the `pr_merged` milestone, queues a notification event, and marks the pull request completed without polling `nixpkgs-unstable` or `nixos-unstable`

### Requirement: Track pull request propagation to unstable channels
For merged pull requests targeting main pipeline branches, the system SHALL check whether `merge_commit_sha` is an ancestor of `nixpkgs-unstable` and `nixos-unstable` and mark the pull request completed once both channels contain the commit.

#### Scenario: Merged pull request lands in nixpkgs-unstable first
- **WHEN** `nixpkgs-unstable` advances to include `merge_commit_sha` while `nixos-unstable` does not yet include it
- **THEN** the system records the `pr_nixpkgs_unstable` milestone, queues a notification event, and continues checking `nixos-unstable`

#### Scenario: Merged pull request lands in remaining unstable channel
- **WHEN** both `nixpkgs-unstable` and `nixos-unstable` contain `merge_commit_sha`
- **THEN** the system records any newly reached channel milestone, queues its notification event, and marks the pull request completed

### Requirement: Minimize GitHub API quota usage
The system SHALL cache HTTP conditional request validators or channel branch HEAD commit SHAs so poll cycles skip redundant compare queries when `nixpkgs-unstable` and `nixos-unstable` HEAD commits have not changed.

#### Scenario: Channel branch HEAD is unchanged between poll cycles
- **WHEN** a poll cycle runs and the HEAD commit SHA of `nixos-unstable` matches the cached SHA from the previous cycle
- **THEN** the system skips ancestor compare requests against `nixos-unstable` for previously checked merged pull requests
