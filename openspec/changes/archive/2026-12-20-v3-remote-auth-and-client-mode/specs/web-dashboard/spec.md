## ADDED Requirements

### Requirement: Support lazy API key entry for protected dashboard actions
When `GET /api/v1/config` reports `auth_required: true`, the web dashboard SHALL load and display watched items and events without an immediate prompt, provide an unobtrusive header control to set or clear a `localStorage` API key, and prompt for the API key lazily when the user initiates a protected action (`Watch`, `Remove`, or `Poll Now`) without a valid key, automatically resuming that action once the key is entered.

#### Scenario: Read-only dashboard visit does not prompt for API key
- **WHEN** a user opens `GET /` on a daemon with `auth_required: true` and has no stored API key
- **THEN** the dashboard renders watched items and milestone events normally without opening a blocking prompt on load

#### Scenario: First protected action prompts for API key and resumes
- **WHEN** a user without a valid stored API key clicks `Watch`, `Remove`, or `Poll Now` on a daemon with `auth_required: true`
- **THEN** the dashboard opens the API key input, saves the entered key in `localStorage`, and executes the requested action with `Authorization: Bearer <key>`
