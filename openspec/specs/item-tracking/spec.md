# item-tracking Specification

## Purpose

Tracks `NixOS/nixpkgs` pull requests and issues on GitHub, evaluates lifecycle and channel propagation milestones, and stops polling items once they reach a terminal state.

## Requirements

### Requirement: Resolve item kind from number or URL
The system SHALL accept a bare item number or `#`-prefixed number (resolving against `default_repo`), an `owner/repo#number` shorthand, or a GitHub pull request or issue URL for any repository and automatically determine whether the target item is a pull request or an issue.

#### Scenario: Bare number resolves to a pull request
- **WHEN** a user submits `351234` with `default_repo` set to `NixOS/nixpkgs` and GitHub item `351234` in `NixOS/nixpkgs` includes pull request metadata
- **THEN** the system stores `(NixOS/nixpkgs, 351234)` with kind `pr` and records its title, state, and base branch

#### Scenario: Bare number resolves to an issue
- **WHEN** a user submits `#351235` with `default_repo` set to `NixOS/nixpkgs` and GitHub item `351235` in `NixOS/nixpkgs` has no pull request metadata
- **THEN** the system stores `(NixOS/nixpkgs, 351235)` with kind `issue` and records its title and state

#### Scenario: Shorthand or URL resolves against another GitHub repository
- **WHEN** a user submits `nix-community/home-manager#5432` or `https://github.com/nix-community/home-manager/pull/5432`
- **THEN** the system resolves item `5432` against `nix-community/home-manager` and stores it alongside items from other repositories

#### Scenario: Reject non-nixpkgs or missing item
- **WHEN** a user submits a non-GitHub URL, malformed identifier, or an item number that returns HTTP 404 from GitHub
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
The system SHALL poll active unmerged pull requests and distinguish between a pull request closed without merging and a pull request merged with a merge commit SHA, consulting the repository's configured `branches` and `base_branches` rules to decide whether downstream branch tracking applies.

#### Scenario: Pull request closes without merging
- **WHEN** a watched open pull request changes state to `closed` with `merged_at` unset
- **THEN** the system records the `pr_closed` milestone, evaluates notification delivery against configured event filters, and marks the pull request completed

#### Scenario: Pull request merges into main pipeline branch
- **WHEN** a watched open pull request targeting a base branch matched by the repository's `base_branches` (such as `master`, `staging`, or `staging-next` for `NixOS/nixpkgs`) merges with a `merge_commit_sha` and the repository configures non-empty `branches`
- **THEN** the system records the `pr_merged` milestone with `merge_commit_sha`, evaluates notification delivery, and keeps the item active for target branch checks

#### Scenario: Pull request targeting non-unstable release branch merges
- **WHEN** a watched open pull request merges into a base branch outside `base_branches` (such as `release-26.05` on `NixOS/nixpkgs`) or in a repository with `branches = []`
- **THEN** the system records the `pr_merged` milestone, evaluates notification delivery, and marks the pull request completed without polling downstream branches

### Requirement: Track pull request propagation to unstable channels
For merged pull requests with applicable configured downstream `branches` (defaulting to `nixpkgs-unstable` and `nixos-unstable` for `NixOS/nixpkgs`), the system SHALL check whether `merge_commit_sha` is an ancestor of each configured target branch and mark the pull request completed once every configured target branch contains the commit.

#### Scenario: Merged pull request lands in nixpkgs-unstable first
- **WHEN** the first configured target branch (such as `nixpkgs-unstable`) advances to include `merge_commit_sha` while a remaining configured target branch (such as `nixos-unstable`) does not yet include it
- **THEN** the system records `branch:<name>` for the reached branch, evaluates notification delivery, and continues checking remaining configured target branches

#### Scenario: Merged pull request lands in remaining unstable channel
- **WHEN** every configured target branch for the pull request's repository contains `merge_commit_sha`
- **THEN** the system records any newly reached `branch:<name>` milestone, evaluates notification delivery, and marks the pull request completed

### Requirement: Minimize GitHub API quota usage
The system SHALL cache HTTP conditional request validators or branch HEAD commit SHAs per `(repo, branch)` so poll cycles skip redundant compare queries when a repository's target branch HEAD commits have not changed.

#### Scenario: Channel branch HEAD is unchanged between poll cycles
- **WHEN** a poll cycle runs and the HEAD commit SHA of `(repo, branch)` matches the cached SHA from the previous cycle
- **THEN** the system skips ancestor compare requests against `(repo, branch)` for previously checked merged pull requests in that repository
