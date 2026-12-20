# Spec Delta

## ADDED Requirements

### Requirement: Trigger on-demand poll cycle through HTTP API and CLI
The daemon SHALL expose `POST /api/v1/poll` to execute an immediate GitHub poll cycle and webhook outbox flush and return JSON summary counts (`items_checked`, `milestones_recorded`, `notifications_sent`, `notifications_retried`), and the CLI SHALL provide a `poll` subcommand calling that endpoint.

#### Scenario: Client triggers an immediate poll cycle
- **WHEN** a client sends `POST /api/v1/poll` or runs `nixpkgs-notifier poll`
- **THEN** the daemon runs a poll cycle and outbox flush and returns HTTP 200 with the JSON poll summary counts
