## MODIFIED Requirements

### Requirement: Merge TOML config file, environment variables, and CLI flags by precedence
The daemon and CLI client SHALL load configuration with precedence `CLI flags > environment variables > TOML config file > built-in defaults`, resolving the TOML file from `--config`, `NIXPKGS_NOTIFIER_CONFIG`, `$XDG_CONFIG_HOME/nixpkgs-notifier/config.toml` (`$HOME/.config/nixpkgs-notifier/config.toml` when `XDG_CONFIG_HOME` is unset or relative), or `/etc/nixpkgs-notifier/config.toml` when present, including optional `api_key` and `api_key_file` credentials.

#### Scenario: CLI flag overrides environment variable and TOML file
- **WHEN** a TOML file sets `default_repo = "org/one"`, `NIXPKGS_NOTIFIER_DEFAULT_REPO` sets `"org/two"`, and the CLI passes `--default-repo org/three`
- **THEN** the daemon resolves `default_repo` to `"org/three"`

#### Scenario: Environment variable overrides TOML file
- **WHEN** a TOML file sets `poll_interval_secs = 600` and `NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS=120` is set without `--poll-interval-secs`
- **THEN** the daemon resolves `poll_interval_secs` to `120`

#### Scenario: XDG default config file loads automatically when present
- **WHEN** `--config` and `NIXPKGS_NOTIFIER_CONFIG` are unset and `$XDG_CONFIG_HOME/nixpkgs-notifier/config.toml` (or `$HOME/.config/nixpkgs-notifier/config.toml`) exists
- **THEN** the daemon and CLI client load settings from that TOML file without requiring an explicit path flag

#### Scenario: Resolve optional API key from string or runtime file
- **WHEN** `api_key` or `api_key_file` is configured via CLI flags (`--api-key` / `--api-key-file`), environment variables (`NIXPKGS_NOTIFIER_API_KEY` / `NIXPKGS_NOTIFIER_API_KEY_FILE`), or TOML configuration
- **THEN** both the daemon and CLI client resolve the non-empty API key using `CLI > environment > TOML` precedence and redact inline values from debug output
