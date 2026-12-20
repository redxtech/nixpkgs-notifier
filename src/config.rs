use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::{
    DEFAULT_REPO, DomainError, Milestone, PublicConfigResponse, PublicRepoRule, is_nixpkgs_repo,
    validate_repo_slug,
};

pub const DEFAULT_API_URL: &str = "http://127.0.0.1:8787";
pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:8787";
pub const DEFAULT_DB_PATH: &str = "state.db";
pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 300;
pub const SYSTEM_CONFIG_PATH: &str = "/etc/nixpkgs-notifier/config.toml";

pub const NIXPKGS_DEFAULT_BRANCHES: [&str; 2] = ["nixpkgs-unstable", "nixos-unstable"];
pub const NIXPKGS_DEFAULT_BASE_BRANCHES: [&str; 3] = ["master", "staging", "staging-next"];
pub const DEFAULT_EVENT_TOKENS: [&str; 4] = ["pr_merged", "pr_branch", "pr_closed", "issue_closed"];

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file '{path}': {source}")]
    ReadFile {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to parse TOML config '{path}': {source}")]
    ParseToml {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("{0}")]
    Domain(#[from] DomainError),
    #[error(
        "invalid notification event token '{0}': expected pr_merged, pr_branch, branch:<name>, pr_closed, issue_closed, all, or none"
    )]
    InvalidEvent(String),
    #[error("invalid branch name '{0}': branch names must not be empty or contain whitespace")]
    InvalidBranch(String),
    #[error("poll_interval_secs must be greater than 0")]
    InvalidPollInterval,
    #[error(
        "missing Discord webhook URL: set --discord-webhook-url, NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL, or discord_webhook_url in config TOML (or the *_file variants)"
    )]
    MissingDiscordWebhook,
    #[error("invalid integer in environment variable {name}='{value}'")]
    InvalidEnvInt { name: &'static str, value: String },
    #[error(
        "invalid boolean in environment variable {name}='{value}': expected true/false, 1/0, yes/no, or on/off"
    )]
    InvalidEnvBool { name: &'static str, value: String },
    #[error("cannot set both {inline_key} and {file_key} in {layer}")]
    ConflictingSecretSources {
        layer: &'static str,
        inline_key: &'static str,
        file_key: &'static str,
    },
    #[error("API key must not be empty")]
    EmptyApiKey,
    #[error("API key file '{path}' is empty")]
    EmptyApiKeyFile { path: PathBuf },
    #[error("failed to read API key file '{path}': {source}")]
    ReadApiKeyFile {
        path: PathBuf,
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EventMatcher {
    PrMerged,
    PrAnyBranch,
    PrSpecificBranch(String),
    PrClosed,
    IssueClosed,
}

impl EventMatcher {
    fn as_canonical_str(&self) -> String {
        match self {
            Self::PrMerged => "pr_merged".to_string(),
            Self::PrAnyBranch => "pr_branch".to_string(),
            Self::PrSpecificBranch(b) => format!("branch:{b}"),
            Self::PrClosed => "pr_closed".to_string(),
            Self::IssueClosed => "issue_closed".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventFilter {
    matchers: Vec<EventMatcher>,
}

impl Default for EventFilter {
    fn default() -> Self {
        Self::default_all()
    }
}

impl EventFilter {
    pub fn default_all() -> Self {
        Self {
            matchers: vec![
                EventMatcher::PrMerged,
                EventMatcher::PrAnyBranch,
                EventMatcher::PrClosed,
                EventMatcher::IssueClosed,
            ],
        }
    }

    pub fn parse_tokens<I, S>(tokens: I) -> Result<Self, ConfigError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut matchers = Vec::new();
        for raw in tokens {
            let token = raw.as_ref().trim();
            if token.is_empty() {
                continue;
            }
            match token {
                "all" => {
                    for m in Self::default_all().matchers {
                        if !matchers.contains(&m) {
                            matchers.push(m);
                        }
                    }
                }
                "none" => {
                    return Ok(Self {
                        matchers: Vec::new(),
                    });
                }
                "pr_merged" => push_unique(&mut matchers, EventMatcher::PrMerged),
                "pr_branch" | "branch:*" => push_unique(&mut matchers, EventMatcher::PrAnyBranch),
                "pr_closed" => push_unique(&mut matchers, EventMatcher::PrClosed),
                "issue_closed" => push_unique(&mut matchers, EventMatcher::IssueClosed),
                "pr_nixpkgs_unstable" => push_unique(
                    &mut matchers,
                    EventMatcher::PrSpecificBranch("nixpkgs-unstable".to_string()),
                ),
                "pr_nixos_unstable" => push_unique(
                    &mut matchers,
                    EventMatcher::PrSpecificBranch("nixos-unstable".to_string()),
                ),
                other => {
                    if let Some(branch) = other.strip_prefix("branch:") {
                        let branch = validate_branch_name(branch)?;
                        push_unique(&mut matchers, EventMatcher::PrSpecificBranch(branch));
                    } else {
                        return Err(ConfigError::InvalidEvent(other.to_string()));
                    }
                }
            }
        }
        Ok(Self { matchers })
    }

    pub fn matches(&self, milestone: &Milestone) -> bool {
        self.matchers.iter().any(|m| match (m, milestone) {
            (EventMatcher::PrMerged, Milestone::PrMerged) => true,
            (EventMatcher::PrAnyBranch, Milestone::PrBranch(_)) => true,
            (EventMatcher::PrSpecificBranch(expected), Milestone::PrBranch(actual)) => {
                expected == actual
            }
            (EventMatcher::PrClosed, Milestone::PrClosed) => true,
            (EventMatcher::IssueClosed, Milestone::IssueClosed) => true,
            _ => false,
        })
    }

    pub fn as_strings(&self) -> Vec<String> {
        self.matchers
            .iter()
            .map(EventMatcher::as_canonical_str)
            .collect()
    }
}

fn push_unique<T: PartialEq>(vec: &mut Vec<T>, item: T) {
    if !vec.contains(&item) {
        vec.push(item);
    }
}

fn validate_branch_name(raw: &str) -> Result<String, ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err(ConfigError::InvalidBranch(raw.to_string()));
    }
    Ok(trimmed.to_string())
}

fn validate_branch_list(list: &[String]) -> Result<Vec<String>, ConfigError> {
    let mut out = Vec::new();
    for entry in list {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let validated = validate_branch_name(trimmed)?;
        push_unique(&mut out, validated);
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRule {
    pub repo: String,
    pub branches: Vec<String>,
    pub base_branches: Vec<String>,
    pub events: EventFilter,
}

impl RepoRule {
    pub fn nixpkgs_default() -> Self {
        Self {
            repo: DEFAULT_REPO.to_string(),
            branches: NIXPKGS_DEFAULT_BRANCHES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            base_branches: NIXPKGS_DEFAULT_BASE_BRANCHES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            events: EventFilter::default_all(),
        }
    }

    pub fn base_branch_tracks_downstream(&self, base_ref: &str) -> bool {
        if self.branches.is_empty() {
            return false;
        }
        self.base_branches.iter().any(|b| b == "*" || b == base_ref)
    }

    pub fn target_branches_for_item(&self, tracks_branches: bool) -> Vec<String> {
        if tracks_branches {
            self.branches.clone()
        } else {
            Vec::new()
        }
    }

    pub fn should_notify(&self, milestone: &Milestone) -> bool {
        self.events.matches(milestone)
    }

    pub fn to_public(&self) -> PublicRepoRule {
        PublicRepoRule {
            branches: self.branches.clone(),
            base_branches: self.base_branches.clone(),
            events: self.events.as_strings(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileRepoConfig {
    pub branches: Option<Vec<String>>,
    pub base_branches: Option<Vec<String>>,
    pub events: Option<Vec<String>>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum SecretSource {
    Value(String),
    File(PathBuf),
}

impl fmt::Debug for SecretSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value(_) => f.debug_tuple("Value").field(&"<redacted>").finish(),
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
    pub api_url: Option<String>,
    pub listen: Option<String>,
    pub db_path: Option<PathBuf>,
    pub poll_interval_secs: Option<u64>,
    pub discord_webhook_url: Option<String>,
    pub discord_webhook_url_file: Option<PathBuf>,
    pub github_token: Option<String>,
    pub github_token_file: Option<PathBuf>,
    pub api_key: Option<String>,
    pub api_key_file: Option<PathBuf>,
    pub default_repo: Option<String>,
    pub branches: Option<Vec<String>>,
    pub base_branches: Option<Vec<String>>,
    pub events: Option<Vec<String>>,
    pub notify_on_add: Option<bool>,
    pub watch: Option<Vec<String>>,
    #[serde(default)]
    pub repos: BTreeMap<String, FileRepoConfig>,
}

impl fmt::Debug for FileConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileConfig")
            .field("api_url", &self.api_url)
            .field("listen", &self.listen)
            .field("db_path", &self.db_path)
            .field("poll_interval_secs", &self.poll_interval_secs)
            .field(
                "discord_webhook_url",
                &self.discord_webhook_url.as_ref().map(|_| "<redacted>"),
            )
            .field("discord_webhook_url_file", &self.discord_webhook_url_file)
            .field(
                "github_token",
                &self.github_token.as_ref().map(|_| "<redacted>"),
            )
            .field("github_token_file", &self.github_token_file)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("api_key_file", &self.api_key_file)
            .field("default_repo", &self.default_repo)
            .field("branches", &self.branches)
            .field("base_branches", &self.base_branches)
            .field("events", &self.events)
            .field("notify_on_add", &self.notify_on_add)
            .field("watch", &self.watch)
            .field("repos", &self.repos)
            .finish()
    }
}

impl FileConfig {
    fn parse_toml_str(raw: &str, path: &Path) -> Result<Self, ConfigError> {
        let parsed: Self = toml::from_str(raw).map_err(|source| ConfigError::ParseToml {
            path: path.to_path_buf(),
            source,
        })?;
        if parsed.api_key.is_some() && parsed.api_key_file.is_some() {
            return Err(ConfigError::ConflictingSecretSources {
                layer: "config TOML",
                inline_key: "api_key",
                file_key: "api_key_file",
            });
        }
        Ok(parsed)
    }

    pub fn load_from_path(path: &Path) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::ReadFile {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse_toml_str(&raw, path)
    }
}

#[derive(Debug, Clone, Default)]
pub struct CliServeOverrides {
    pub config_file: Option<PathBuf>,
    pub listen: Option<String>,
    pub db_path: Option<PathBuf>,
    pub poll_interval_secs: Option<u64>,
    pub discord_webhook_url: Option<String>,
    pub discord_webhook_url_file: Option<PathBuf>,
    pub github_token: Option<String>,
    pub github_token_file: Option<PathBuf>,
    pub api_key: Option<String>,
    pub api_key_file: Option<PathBuf>,
    pub default_repo: Option<String>,
    pub branches: Option<Vec<String>>,
    pub no_branches: bool,
    pub base_branches: Option<Vec<String>>,
    pub events: Option<Vec<String>>,
    pub notify_on_add: Option<bool>,
    pub watch: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub listen: String,
    pub db_path: PathBuf,
    pub poll_interval_secs: u64,
    pub discord_webhook: SecretSource,
    pub github_token: Option<SecretSource>,
    pub api_key: Option<SecretSource>,
    pub default_repo: String,
    pub default_rule: RepoRule,
    pub global_events: EventFilter,
    pub notify_on_add: bool,
    pub repos: BTreeMap<String, RepoRule>,
    pub watch: Vec<String>,
}

fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn non_empty_env<F>(env_fn: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    env_fn(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_env_bool(name: &'static str, raw: &str) -> Result<bool, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(ConfigError::InvalidEnvBool {
            name,
            value: raw.to_string(),
        }),
    }
}

pub fn default_config_path_with_env<F>(env_fn: &F) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<String>,
{
    let base = non_empty_env(env_fn, "XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            non_empty_env(env_fn, "HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".config"))
        })?;
    Some(base.join("nixpkgs-notifier").join("config.toml"))
}

fn try_load_implicit_config(path: &Path) -> Result<Option<FileConfig>, ConfigError> {
    match fs::read_to_string(path) {
        Ok(raw) => FileConfig::parse_toml_str(&raw, path).map(Some),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfigError::ReadFile {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn load_config_with_paths<F>(
    cli_config_file: Option<&Path>,
    system_config_path: Option<&Path>,
    env_fn: &F,
) -> Result<Option<FileConfig>, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(explicit_path) = cli_config_file
        .map(Path::to_path_buf)
        .or_else(|| non_empty_env(env_fn, "NIXPKGS_NOTIFIER_CONFIG").map(PathBuf::from))
    {
        return FileConfig::load_from_path(&explicit_path).map(Some);
    }

    if let Some(default_path) = default_config_path_with_env(env_fn)
        && let Some(parsed) = try_load_implicit_config(&default_path)?
    {
        return Ok(Some(parsed));
    }

    if let Some(sys_path) = system_config_path
        && let Some(parsed) = try_load_implicit_config(sys_path)?
    {
        return Ok(Some(parsed));
    }

    Ok(None)
}

fn parse_inline_or_file_api_key(
    inline: Option<String>,
    file: Option<PathBuf>,
) -> Result<Option<SecretSource>, ConfigError> {
    if let Some(raw) = inline {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ConfigError::EmptyApiKey);
        }
        return Ok(Some(SecretSource::Value(trimmed.to_string())));
    }
    if let Some(path) = file {
        if path.to_string_lossy().trim().is_empty() {
            return Err(ConfigError::EmptyApiKey);
        }
        return Ok(Some(SecretSource::File(path)));
    }
    Ok(None)
}

fn resolve_api_key_source<F>(
    cli_api_key: Option<String>,
    cli_api_key_file: Option<PathBuf>,
    file_api_key: Option<String>,
    file_api_key_file: Option<PathBuf>,
    env_fn: &F,
) -> Result<Option<SecretSource>, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    if cli_api_key.is_some() && cli_api_key_file.is_some() {
        return Err(ConfigError::ConflictingSecretSources {
            layer: "CLI flags",
            inline_key: "--api-key",
            file_key: "--api-key-file",
        });
    }

    let env_inline = env_fn("NIXPKGS_NOTIFIER_API_KEY");
    let env_file_raw = env_fn("NIXPKGS_NOTIFIER_API_KEY_FILE");
    if env_inline.is_some() && env_file_raw.is_some() {
        return Err(ConfigError::ConflictingSecretSources {
            layer: "environment",
            inline_key: "NIXPKGS_NOTIFIER_API_KEY",
            file_key: "NIXPKGS_NOTIFIER_API_KEY_FILE",
        });
    }

    if file_api_key.is_some() && file_api_key_file.is_some() {
        return Err(ConfigError::ConflictingSecretSources {
            layer: "config TOML",
            inline_key: "api_key",
            file_key: "api_key_file",
        });
    }

    if cli_api_key.is_some() || cli_api_key_file.is_some() {
        return parse_inline_or_file_api_key(cli_api_key, cli_api_key_file);
    }

    if env_inline.is_some() || env_file_raw.is_some() {
        let env_file = match env_file_raw {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(ConfigError::EmptyApiKey);
                }
                Some(PathBuf::from(trimmed))
            }
            None => None,
        };
        return parse_inline_or_file_api_key(env_inline, env_file);
    }

    parse_inline_or_file_api_key(file_api_key, file_api_key_file)
}

fn load_secret_api_key(source: &SecretSource) -> Result<String, ConfigError> {
    match source {
        SecretSource::Value(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(ConfigError::EmptyApiKey);
            }
            Ok(trimmed.to_string())
        }
        SecretSource::File(path) => {
            let raw = fs::read_to_string(path).map_err(|source| ConfigError::ReadApiKeyFile {
                path: path.clone(),
                source,
            })?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(ConfigError::EmptyApiKeyFile { path: path.clone() });
            }
            Ok(trimmed.to_string())
        }
    }
}

impl AppConfig {
    pub fn default_nixpkgs(discord_webhook_url_file: PathBuf) -> Self {
        let default_rule = RepoRule::nixpkgs_default();
        Self {
            listen: DEFAULT_LISTEN_ADDR.to_string(),
            db_path: PathBuf::from(DEFAULT_DB_PATH),
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
            discord_webhook: SecretSource::File(discord_webhook_url_file),
            github_token: None,
            api_key: None,
            default_repo: DEFAULT_REPO.to_string(),
            default_rule,
            global_events: EventFilter::default_all(),
            notify_on_add: true,
            repos: BTreeMap::new(),
            watch: Vec::new(),
        }
    }

    pub fn default_nixpkgs_with_webhook_url(webhook_url: impl Into<String>) -> Self {
        let default_rule = RepoRule::nixpkgs_default();
        Self {
            listen: DEFAULT_LISTEN_ADDR.to_string(),
            db_path: PathBuf::from(DEFAULT_DB_PATH),
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
            discord_webhook: SecretSource::Value(webhook_url.into()),
            github_token: None,
            api_key: None,
            default_repo: DEFAULT_REPO.to_string(),
            default_rule,
            global_events: EventFilter::default_all(),
            notify_on_add: true,
            repos: BTreeMap::new(),
            watch: Vec::new(),
        }
    }

    pub fn load_discord_webhook_url(&self) -> anyhow::Result<String> {
        match &self.discord_webhook {
            SecretSource::Value(url) => Ok(url.trim().to_string()),
            SecretSource::File(path) => {
                let raw = fs::read_to_string(path).map_err(|err| {
                    anyhow::anyhow!(
                        "failed to read Discord webhook URL file '{}': {err}",
                        path.display()
                    )
                })?;
                Ok(raw.trim().to_string())
            }
        }
    }

    pub fn load_github_token(&self) -> Result<Option<String>, crate::github::GitHubError> {
        match &self.github_token {
            None => Ok(None),
            Some(SecretSource::Value(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(crate::github::GitHubError::Http(
                        "GitHub token must not be empty".to_string(),
                    ));
                }
                Ok(Some(trimmed.to_string()))
            }
            Some(SecretSource::File(path)) => {
                let raw = fs::read_to_string(path).map_err(|err| {
                    crate::github::GitHubError::Http(format!(
                        "failed to read GitHub token file '{}': {err}",
                        path.display()
                    ))
                })?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(crate::github::GitHubError::Http(format!(
                        "GitHub token file '{}' is empty",
                        path.display()
                    )));
                }
                Ok(Some(trimmed.to_string()))
            }
        }
    }

    pub fn load_api_key(&self) -> Result<Option<String>, ConfigError> {
        self.api_key.as_ref().map(load_secret_api_key).transpose()
    }

    pub fn resolve(cli: CliServeOverrides) -> Result<Self, ConfigError> {
        Self::resolve_with_paths(cli, Some(Path::new(SYSTEM_CONFIG_PATH)), |key| {
            std::env::var(key).ok()
        })
    }

    pub fn resolve_with_env<F>(cli: CliServeOverrides, env_fn: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::resolve_with_paths(cli, None, env_fn)
    }

    pub fn resolve_with_paths<F>(
        cli: CliServeOverrides,
        system_config_path: Option<&Path>,
        env_fn: F,
    ) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let file_cfg =
            load_config_with_paths(cli.config_file.as_deref(), system_config_path, &env_fn)?
                .unwrap_or_default();

        let listen = cli
            .listen
            .or_else(|| non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_LISTEN"))
            .or(file_cfg.listen)
            .unwrap_or_else(|| DEFAULT_LISTEN_ADDR.to_string());

        let db_path = cli
            .db_path
            .or_else(|| non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_DB_PATH").map(PathBuf::from))
            .or(file_cfg.db_path)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_DB_PATH));

        let env_poll = match non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS") {
            Some(val) => Some(val.parse::<u64>().map_err(|_| ConfigError::InvalidEnvInt {
                name: "NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS",
                value: val,
            })?),
            None => None,
        };
        let poll_interval_secs = cli
            .poll_interval_secs
            .or(env_poll)
            .or(file_cfg.poll_interval_secs)
            .unwrap_or(DEFAULT_POLL_INTERVAL_SECS);
        if poll_interval_secs == 0 {
            return Err(ConfigError::InvalidPollInterval);
        }

        let cli_webhook = cli
            .discord_webhook_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(SecretSource::Value)
            .or_else(|| cli.discord_webhook_url_file.map(SecretSource::File));
        let env_webhook = non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL")
            .map(SecretSource::Value)
            .or_else(|| {
                non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL_FILE")
                    .map(PathBuf::from)
                    .map(SecretSource::File)
            });
        let file_webhook = file_cfg
            .discord_webhook_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(SecretSource::Value)
            .or_else(|| file_cfg.discord_webhook_url_file.map(SecretSource::File));
        let discord_webhook = cli_webhook
            .or(env_webhook)
            .or(file_webhook)
            .ok_or(ConfigError::MissingDiscordWebhook)?;

        let cli_token = cli
            .github_token
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(SecretSource::Value)
            .or_else(|| cli.github_token_file.map(SecretSource::File));
        let env_token = non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_GITHUB_TOKEN")
            .map(SecretSource::Value)
            .or_else(|| {
                non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_GITHUB_TOKEN_FILE")
                    .map(PathBuf::from)
                    .map(SecretSource::File)
            });
        let file_token = file_cfg
            .github_token
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(SecretSource::Value)
            .or_else(|| file_cfg.github_token_file.map(SecretSource::File));
        let github_token = cli_token.or(env_token).or(file_token);

        let api_key = resolve_api_key_source(
            cli.api_key,
            cli.api_key_file,
            file_cfg.api_key,
            file_cfg.api_key_file,
            &env_fn,
        )?;

        let raw_default_repo = cli
            .default_repo
            .or_else(|| non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_DEFAULT_REPO"))
            .or(file_cfg.default_repo)
            .unwrap_or_else(|| DEFAULT_REPO.to_string());
        let default_repo = validate_repo_slug(&raw_default_repo)?;

        // Global event filter: CLI > env > TOML > default_all.
        let has_cli_events = cli.events.is_some();
        let raw_events = cli
            .events
            .or_else(|| non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_EVENTS").map(|s| split_csv(&s)))
            .or(file_cfg.events);
        let global_events = match raw_events {
            Some(tokens) => EventFilter::parse_tokens(&tokens)?,
            None => EventFilter::default_all(),
        };

        let env_notify_on_add = match non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_NOTIFY_ON_ADD") {
            Some(val) => Some(parse_env_bool("NIXPKGS_NOTIFIER_NOTIFY_ON_ADD", &val)?),
            None => None,
        };
        let notify_on_add = cli
            .notify_on_add
            .or(env_notify_on_add)
            .or(file_cfg.notify_on_add)
            .unwrap_or(true);

        // Check if `[repos.<default_repo>]` also exists in file_cfg.
        let file_default_repo_entry = file_cfg
            .repos
            .iter()
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(&default_repo))
            .map(|(_, v)| v);

        // Branches for default_repo: CLI (`--no-branches` or `--branches`) > env (`NIXPKGS_NOTIFIER_BRANCHES`, allowing empty "" to clear) > TOML `branches` > `[repos.<default_repo>].branches` > repo-aware built-in default.
        let env_branches_raw = env_fn("NIXPKGS_NOTIFIER_BRANCHES");
        let resolved_default_branches = if cli.no_branches {
            Vec::new()
        } else if let Some(ref list) = cli.branches {
            validate_branch_list(list)?
        } else if let Some(ref env_str) = env_branches_raw {
            let trimmed = env_str.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                Vec::new()
            } else {
                validate_branch_list(&split_csv(trimmed))?
            }
        } else if let Some(ref list) = file_cfg.branches {
            validate_branch_list(list)?
        } else if let Some(list) = file_default_repo_entry.and_then(|r| r.branches.as_ref()) {
            validate_branch_list(list)?
        } else if is_nixpkgs_repo(&default_repo) {
            NIXPKGS_DEFAULT_BRANCHES
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        } else {
            Vec::new()
        };

        let resolved_default_bases = if let Some(ref list) = cli.base_branches {
            validate_branch_list(list)?
        } else if let Some(env_str) = non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_BASE_BRANCHES") {
            validate_branch_list(&split_csv(&env_str))?
        } else if let Some(ref list) = file_cfg.base_branches {
            validate_branch_list(list)?
        } else if let Some(list) = file_default_repo_entry.and_then(|r| r.base_branches.as_ref()) {
            validate_branch_list(list)?
        } else if is_nixpkgs_repo(&default_repo) {
            NIXPKGS_DEFAULT_BASE_BRANCHES
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        } else {
            vec!["*".to_string()]
        };

        let default_repo_events =
            if has_cli_events || non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_EVENTS").is_some() {
                global_events.clone()
            } else if let Some(tokens) = file_default_repo_entry.and_then(|r| r.events.as_ref()) {
                EventFilter::parse_tokens(tokens)?
            } else {
                global_events.clone()
            };

        let default_rule = RepoRule {
            repo: default_repo.clone(),
            branches: resolved_default_branches,
            base_branches: resolved_default_bases,
            events: default_repo_events,
        };

        let mut repos = BTreeMap::new();
        for (raw_slug, repo_cfg) in &file_cfg.repos {
            let slug = validate_repo_slug(raw_slug)?;
            if slug.eq_ignore_ascii_case(&default_repo) {
                continue;
            }
            let branches = match &repo_cfg.branches {
                Some(list) => validate_branch_list(list)?,
                None if is_nixpkgs_repo(&slug) => NIXPKGS_DEFAULT_BRANCHES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                None => Vec::new(),
            };
            let base_branches = match &repo_cfg.base_branches {
                Some(list) => validate_branch_list(list)?,
                None if is_nixpkgs_repo(&slug) => NIXPKGS_DEFAULT_BASE_BRANCHES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                None => vec!["*".to_string()],
            };
            let events = match &repo_cfg.events {
                Some(tokens) => EventFilter::parse_tokens(tokens)?,
                None => global_events.clone(),
            };
            repos.insert(
                slug.to_ascii_lowercase(),
                RepoRule {
                    repo: slug,
                    branches,
                    base_branches,
                    events,
                },
            );
        }

        // Watch seed items: combine TOML watch + env watch + CLI watch (deduplicated in order).
        let mut watch = Vec::new();
        if let Some(file_watch) = file_cfg.watch {
            for item in file_watch {
                let t = item.trim();
                if !t.is_empty() {
                    push_unique(&mut watch, t.to_string());
                }
            }
        }
        if let Some(env_watch) = non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_WATCH") {
            for item in split_csv(&env_watch) {
                push_unique(&mut watch, item);
            }
        }
        for item in cli.watch {
            let t = item.trim();
            if !t.is_empty() {
                push_unique(&mut watch, t.to_string());
            }
        }

        Ok(Self {
            listen,
            db_path,
            poll_interval_secs,
            discord_webhook,
            github_token,
            api_key,
            default_repo,
            default_rule,
            global_events,
            notify_on_add,
            repos,
            watch,
        })
    }

    pub fn canonical_repo(&self, repo: &str) -> String {
        if repo.eq_ignore_ascii_case(&self.default_repo) {
            return self.default_repo.clone();
        }
        if let Some(rule) = self.repos.get(&repo.to_ascii_lowercase()) {
            return rule.repo.clone();
        }
        repo.to_string()
    }

    pub fn rule_for_repo(&self, repo: &str) -> RepoRule {
        if repo.eq_ignore_ascii_case(&self.default_repo) {
            return self.default_rule.clone();
        }
        if let Some(rule) = self.repos.get(&repo.to_ascii_lowercase()) {
            return rule.clone();
        }
        if is_nixpkgs_repo(repo) {
            return RepoRule {
                repo: DEFAULT_REPO.to_string(),
                branches: NIXPKGS_DEFAULT_BRANCHES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                base_branches: NIXPKGS_DEFAULT_BASE_BRANCHES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                events: self.global_events.clone(),
            };
        }
        RepoRule {
            repo: repo.to_string(),
            branches: Vec::new(),
            base_branches: Vec::new(),
            events: self.global_events.clone(),
        }
    }

    pub fn to_public_config(&self) -> PublicConfigResponse {
        let mut public_repos = BTreeMap::new();
        for rule in self.repos.values() {
            public_repos.insert(rule.repo.clone(), rule.to_public());
        }
        PublicConfigResponse {
            default_repo: self.default_repo.clone(),
            default_rule: self.default_rule.to_public(),
            repos: public_repos,
            auth_required: self.api_key.is_some(),
            notify_on_add: self.notify_on_add,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ClientConnectionConfig {
    pub api_url: String,
    pub api_key: Option<String>,
}

impl fmt::Debug for ClientConnectionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientConnectionConfig")
            .field("api_url", &self.api_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

fn resolve_api_url_from_layers<F>(
    cli_api_url: Option<String>,
    file_cfg: Option<&FileConfig>,
    env_fn: &F,
) -> String
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(url) = cli_api_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return url;
    }
    if let Some(url) = non_empty_env(env_fn, "NIXPKGS_NOTIFIER_API_URL") {
        return url;
    }
    if let Some(cfg) = file_cfg {
        if let Some(url) = cfg
            .api_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return url.to_string();
        }
        if let Some(listen) = cfg
            .listen
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("http://{listen}");
        }
    }
    DEFAULT_API_URL.to_string()
}

pub fn resolve_client_connection(
    cli_api_url: Option<String>,
    cli_api_key: Option<String>,
    cli_api_key_file: Option<PathBuf>,
    cli_config_file: Option<&Path>,
) -> Result<ClientConnectionConfig, ConfigError> {
    resolve_client_connection_with_paths(
        cli_api_url,
        cli_api_key,
        cli_api_key_file,
        cli_config_file,
        Some(Path::new(SYSTEM_CONFIG_PATH)),
        |key| std::env::var(key).ok(),
    )
}

pub fn resolve_client_connection_with_env<F>(
    cli_api_url: Option<String>,
    cli_api_key: Option<String>,
    cli_api_key_file: Option<PathBuf>,
    cli_config_file: Option<&Path>,
    env_fn: F,
) -> Result<ClientConnectionConfig, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    resolve_client_connection_with_paths(
        cli_api_url,
        cli_api_key,
        cli_api_key_file,
        cli_config_file,
        None,
        env_fn,
    )
}

pub fn resolve_client_connection_with_paths<F>(
    cli_api_url: Option<String>,
    cli_api_key: Option<String>,
    cli_api_key_file: Option<PathBuf>,
    cli_config_file: Option<&Path>,
    system_config_path: Option<&Path>,
    env_fn: F,
) -> Result<ClientConnectionConfig, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let file_cfg = load_config_with_paths(cli_config_file, system_config_path, &env_fn)?;
    let api_url = resolve_api_url_from_layers(cli_api_url, file_cfg.as_ref(), &env_fn);
    let (file_api_key, file_api_key_file) = match file_cfg {
        Some(cfg) => (cfg.api_key, cfg.api_key_file),
        None => (None, None),
    };
    let api_key_source = resolve_api_key_source(
        cli_api_key,
        cli_api_key_file,
        file_api_key,
        file_api_key_file,
        &env_fn,
    )?;
    let api_key = api_key_source
        .as_ref()
        .map(load_secret_api_key)
        .transpose()?;
    Ok(ClientConnectionConfig { api_url, api_key })
}

pub fn resolve_client_api_url_with_env<F>(
    cli_api_url: Option<String>,
    cli_config_file: Option<&Path>,
    env_fn: F,
) -> Result<String, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(url) = cli_api_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Ok(url);
    }
    if let Some(url) = non_empty_env(&env_fn, "NIXPKGS_NOTIFIER_API_URL") {
        return Ok(url);
    }
    let file_cfg = load_config_with_paths(cli_config_file, None, &env_fn)?;
    Ok(resolve_api_url_from_layers(
        None,
        file_cfg.as_ref(),
        &env_fn,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::{NamedTempFile, TempDir};

    #[test]
    fn zero_config_defaults_to_nixpkgs_and_all_events() {
        let cli = CliServeOverrides {
            discord_webhook_url: Some("https://discord.com/api/webhooks/1/abc".to_string()),
            ..Default::default()
        };
        let cfg = AppConfig::resolve_with_env(cli, |_| None).unwrap();
        assert_eq!(
            cfg.discord_webhook,
            SecretSource::Value("https://discord.com/api/webhooks/1/abc".to_string())
        );
        assert_eq!(cfg.default_repo, "NixOS/nixpkgs");
        assert_eq!(
            cfg.default_rule.branches,
            vec!["nixpkgs-unstable", "nixos-unstable"]
        );
        assert_eq!(
            cfg.default_rule.base_branches,
            vec!["master", "staging", "staging-next"]
        );
        assert!(cfg.default_rule.should_notify(&Milestone::PrMerged));
        assert!(
            cfg.default_rule
                .should_notify(&Milestone::branch("nixos-unstable"))
        );
        assert!(cfg.default_rule.should_notify(&Milestone::PrClosed));
        assert!(cfg.default_rule.should_notify(&Milestone::IssueClosed));
        assert!(cfg.notify_on_add);
        assert!(cfg.to_public_config().notify_on_add);

        // Unconfigured external repository defaults to branches = [] and global events.
        let ext = cfg.rule_for_repo("tokio-rs/axum");
        assert!(ext.branches.is_empty());
        assert!(ext.should_notify(&Milestone::PrMerged));
    }

    #[test]
    fn resolves_cli_over_env_over_toml_precedence_and_per_repo_rules() {
        let toml_file = NamedTempFile::new().unwrap();
        fs::write(
            toml_file.path(),
            r#"
listen = "127.0.0.1:9001"
poll_interval_secs = 600
discord_webhook_url_file = "/tmp/toml-webhook"
default_repo = "org/one"
branches = ["staging", "prod"]
events = ["branch:prod", "pr_closed"]
watch = ["10"]

[repos."nix-community/home-manager"]
branches = ["release-25.05"]
base_branches = ["master"]
events = ["pr_merged", "pr_branch"]
"#,
        )
        .unwrap();

        let mut env_map = HashMap::new();
        env_map.insert("NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS", "120");
        env_map.insert("NIXPKGS_NOTIFIER_DEFAULT_REPO", "org/two");

        let cli = CliServeOverrides {
            config_file: Some(toml_file.path().to_path_buf()),
            default_repo: Some("org/three".to_string()),
            watch: vec!["20".to_string()],
            ..Default::default()
        };

        let cfg =
            AppConfig::resolve_with_env(cli, |k| env_map.get(k).map(|v| (*v).to_string())).unwrap();

        // CLI beat env and TOML:
        assert_eq!(cfg.default_repo, "org/three");
        // Env beat TOML:
        assert_eq!(cfg.poll_interval_secs, 120);
        // TOML beat built-in default:
        assert_eq!(cfg.listen, "127.0.0.1:9001");
        assert_eq!(
            cfg.discord_webhook,
            SecretSource::File(PathBuf::from("/tmp/toml-webhook"))
        );
        assert_eq!(cfg.default_rule.branches, vec!["staging", "prod"]);
        assert!(!cfg.default_rule.should_notify(&Milestone::PrMerged));
        assert!(
            !cfg.default_rule
                .should_notify(&Milestone::branch("staging"))
        );
        assert!(cfg.default_rule.should_notify(&Milestone::branch("prod")));
        assert!(cfg.default_rule.should_notify(&Milestone::PrClosed));
        assert_eq!(cfg.watch, vec!["10", "20"]);

        // Per-repo override:
        let hm = cfg.rule_for_repo("Nix-Community/Home-Manager");
        assert_eq!(hm.repo, "nix-community/home-manager");
        assert_eq!(hm.branches, vec!["release-25.05"]);
        assert!(hm.base_branch_tracks_downstream("master"));
        assert!(!hm.base_branch_tracks_downstream("release-24.11"));
        assert!(hm.should_notify(&Milestone::PrMerged));
        assert!(hm.should_notify(&Milestone::branch("release-25.05")));
        assert!(!hm.should_notify(&Milestone::IssueClosed));
    }

    #[test]
    fn resolves_webhook_url_strings_across_toml_env_and_cli_and_redacts_debug() {
        let toml_file = NamedTempFile::new().unwrap();
        fs::write(
            toml_file.path(),
            r#"
discord_webhook_url = "https://discord.com/api/webhooks/100/from-toml"
github_token = "ghp_from_toml"
"#,
        )
        .unwrap();

        let from_toml = AppConfig::resolve_with_env(
            CliServeOverrides {
                config_file: Some(toml_file.path().to_path_buf()),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        assert_eq!(
            from_toml.load_discord_webhook_url().unwrap(),
            "https://discord.com/api/webhooks/100/from-toml"
        );
        assert_eq!(
            from_toml.load_github_token().unwrap().as_deref(),
            Some("ghp_from_toml")
        );
        let debug_str = format!("{from_toml:?}");
        assert!(!debug_str.contains("from-toml"));
        assert!(!debug_str.contains("ghp_from_toml"));

        let mut env_map = HashMap::new();
        env_map.insert(
            "NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL",
            "https://discord.com/api/webhooks/200/from-env",
        );
        let from_env = AppConfig::resolve_with_env(
            CliServeOverrides {
                config_file: Some(toml_file.path().to_path_buf()),
                ..Default::default()
            },
            |k| env_map.get(k).map(|v| (*v).to_string()),
        )
        .unwrap();
        assert_eq!(
            from_env.load_discord_webhook_url().unwrap(),
            "https://discord.com/api/webhooks/200/from-env"
        );

        let from_cli = AppConfig::resolve_with_env(
            CliServeOverrides {
                config_file: Some(toml_file.path().to_path_buf()),
                discord_webhook_url: Some(
                    "https://discord.com/api/webhooks/300/from-cli".to_string(),
                ),
                ..Default::default()
            },
            |k| env_map.get(k).map(|v| (*v).to_string()),
        )
        .unwrap();
        assert_eq!(
            from_cli.load_discord_webhook_url().unwrap(),
            "https://discord.com/api/webhooks/300/from-cli"
        );
    }

    #[test]
    fn rejects_invalid_event_tokens_and_bad_repo_slugs() {
        assert!(EventFilter::parse_tokens(["pr_merge_typo"]).is_err());
        let cli = CliServeOverrides {
            discord_webhook_url_file: Some(PathBuf::from("/tmp/w")),
            default_repo: Some("not-a-slug".to_string()),
            ..Default::default()
        };
        assert!(AppConfig::resolve_with_env(cli, |_| None).is_err());
    }

    #[test]
    fn discovers_xdg_config_home_and_home_fallback_for_daemon_and_client() {
        let xdg_dir = TempDir::new().unwrap();
        let xdg_cfg_dir = xdg_dir.path().join("nixpkgs-notifier");
        fs::create_dir_all(&xdg_cfg_dir).unwrap();
        fs::write(
            xdg_cfg_dir.join("config.toml"),
            r#"
api_url = "http://bastion:8787"
listen = "127.0.0.1:9191"
discord_webhook_url = "https://discord.com/api/webhooks/1/xdg"
default_repo = "nix-community/home-manager"
"#,
        )
        .unwrap();

        let home_dir = TempDir::new().unwrap();
        let home_cfg_dir = home_dir.path().join(".config").join("nixpkgs-notifier");
        fs::create_dir_all(&home_cfg_dir).unwrap();
        fs::write(
            home_cfg_dir.join("config.toml"),
            r#"
api_url = "http://home-fallback:8787"
discord_webhook_url = "https://discord.com/api/webhooks/2/home"
"#,
        )
        .unwrap();

        // Absolute XDG_CONFIG_HOME takes priority over HOME/.config.
        let xdg_str = xdg_dir.path().to_str().unwrap().to_string();
        let home_str = home_dir.path().to_str().unwrap().to_string();
        let mut env_map = HashMap::new();
        env_map.insert("XDG_CONFIG_HOME", xdg_str);
        env_map.insert("HOME", home_str.clone());

        let cfg =
            AppConfig::resolve_with_env(CliServeOverrides::default(), |k| env_map.get(k).cloned())
                .unwrap();
        assert_eq!(cfg.listen, "127.0.0.1:9191");
        assert_eq!(cfg.default_repo, "nix-community/home-manager");
        assert_eq!(
            cfg.load_discord_webhook_url().unwrap(),
            "https://discord.com/api/webhooks/1/xdg"
        );

        let client_url =
            resolve_client_api_url_with_env(None, None, |k| env_map.get(k).cloned()).unwrap();
        assert_eq!(client_url, "http://bastion:8787");

        // Relative XDG_CONFIG_HOME is ignored per XDG Base Directory Specification, falling back to HOME/.config.
        let mut rel_env = HashMap::new();
        rel_env.insert("XDG_CONFIG_HOME", "relative/config".to_string());
        rel_env.insert("HOME", home_str);

        let fallback_url =
            resolve_client_api_url_with_env(None, None, |k| rel_env.get(k).cloned()).unwrap();
        assert_eq!(fallback_url, "http://home-fallback:8787");
    }

    #[test]
    fn ignores_missing_xdg_config_and_enforces_explicit_and_syntax_errors() {
        let empty_xdg = TempDir::new().unwrap();
        let empty_xdg_str = empty_xdg.path().to_str().unwrap().to_string();
        let mut env_map = HashMap::new();
        env_map.insert("XDG_CONFIG_HOME", empty_xdg_str);

        // Missing implicit XDG file falls back cleanly to built-in defaults.
        let url = resolve_client_api_url_with_env(None, None, |k| env_map.get(k).cloned()).unwrap();
        assert_eq!(url, DEFAULT_API_URL);

        let cfg = AppConfig::resolve_with_env(
            CliServeOverrides {
                discord_webhook_url: Some("https://discord.com/api/webhooks/1/cli".to_string()),
                ..Default::default()
            },
            |k| env_map.get(k).cloned(),
        )
        .unwrap();
        assert_eq!(cfg.default_repo, "NixOS/nixpkgs");

        // Explicit missing --config still fails fast.
        let missing_explicit = empty_xdg.path().join("does-not-exist.toml");
        assert!(matches!(
            resolve_client_api_url_with_env(None, Some(&missing_explicit), |k| {
                env_map.get(k).cloned()
            }),
            Err(ConfigError::ReadFile { .. })
        ));

        // Existing XDG config with invalid TOML fails fast instead of being silently ignored.
        let bad_cfg_dir = empty_xdg.path().join("nixpkgs-notifier");
        fs::create_dir_all(&bad_cfg_dir).unwrap();
        fs::write(bad_cfg_dir.join("config.toml"), "listen = [broken").unwrap();
        assert!(matches!(
            resolve_client_api_url_with_env(None, None, |k| env_map.get(k).cloned()),
            Err(ConfigError::ParseToml { .. })
        ));

        // Explicit --config overrides the XDG file.
        let explicit_toml = NamedTempFile::new().unwrap();
        fs::write(explicit_toml.path(), "api_url = \"http://override:9999\"\n").unwrap();
        let overridden = resolve_client_api_url_with_env(None, Some(explicit_toml.path()), |k| {
            env_map.get(k).cloned()
        })
        .unwrap();
        assert_eq!(overridden, "http://override:9999");
    }

    #[test]
    fn resolves_api_key_and_file_precedence_redaction_and_public_auth_required() {
        let dir = TempDir::new().unwrap();
        let toml_key_file = dir.path().join("toml-key");
        let env_key_file = dir.path().join("env-key");
        let cli_key_file = dir.path().join("cli-key");
        fs::write(&toml_key_file, "  key-from-toml-file \n").unwrap();
        fs::write(&env_key_file, "key-from-env-file\n").unwrap();
        fs::write(&cli_key_file, "  key-from-cli-file\t\n").unwrap();

        // 1. No API key configured -> auth_required is false.
        let open_cfg = AppConfig::resolve_with_env(
            CliServeOverrides {
                discord_webhook_url: Some("https://discord.com/api/webhooks/1/abc".to_string()),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        assert!(open_cfg.api_key.is_none());
        assert_eq!(open_cfg.load_api_key().unwrap(), None);
        assert!(!open_cfg.to_public_config().auth_required);

        // 2. Inline TOML api_key -> redacted in FileConfig, AppConfig, and ClientConnectionConfig Debug.
        let inline_toml = dir.path().join("inline.toml");
        fs::write(
            &inline_toml,
            r#"
api_url = "https://notify.example.com"
discord_webhook_url = "https://discord.com/api/webhooks/1/abc"
api_key = "  top-secret-inline-key  "
"#,
        )
        .unwrap();

        let parsed_file = FileConfig::load_from_path(&inline_toml).unwrap();
        let file_debug = format!("{parsed_file:?}");
        assert!(file_debug.contains("<redacted>"));
        assert!(!file_debug.contains("top-secret-inline-key"));

        let app_from_inline = AppConfig::resolve_with_env(
            CliServeOverrides {
                config_file: Some(inline_toml.clone()),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        assert!(app_from_inline.to_public_config().auth_required);
        assert_eq!(
            app_from_inline.load_api_key().unwrap().as_deref(),
            Some("top-secret-inline-key")
        );
        let app_debug = format!("{app_from_inline:?}");
        assert!(!app_debug.contains("top-secret-inline-key"));

        let client_from_inline =
            resolve_client_connection_with_env(None, None, None, Some(&inline_toml), |_| None)
                .unwrap();
        assert_eq!(client_from_inline.api_url, "https://notify.example.com");
        assert_eq!(
            client_from_inline.api_key.as_deref(),
            Some("top-secret-inline-key")
        );
        let client_debug = format!("{client_from_inline:?}");
        assert!(client_debug.contains("<redacted>"));
        assert!(!client_debug.contains("top-secret-inline-key"));

        // 3. TOML api_key_file -> env NIXPKGS_NOTIFIER_API_KEY / _FILE -> CLI --api-key / --api-key-file.
        let file_toml = dir.path().join("file.toml");
        fs::write(
            &file_toml,
            format!(
                "listen = '127.0.0.1:8899'\n\
                 discord_webhook_url = 'https://discord.com/api/webhooks/1/abc'\n\
                 api_key_file = '{}'\n",
                toml_key_file.display()
            ),
        )
        .unwrap();

        let from_toml_file = AppConfig::resolve_with_env(
            CliServeOverrides {
                config_file: Some(file_toml.clone()),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        assert_eq!(
            from_toml_file.load_api_key().unwrap().as_deref(),
            Some("key-from-toml-file")
        );

        let mut env_map = HashMap::new();
        env_map.insert(
            "NIXPKGS_NOTIFIER_API_KEY_FILE",
            env_key_file.to_str().unwrap().to_string(),
        );
        let from_env_file = AppConfig::resolve_with_env(
            CliServeOverrides {
                config_file: Some(file_toml.clone()),
                ..Default::default()
            },
            |k| env_map.get(k).cloned(),
        )
        .unwrap();
        assert_eq!(
            from_env_file.load_api_key().unwrap().as_deref(),
            Some("key-from-env-file")
        );

        let client_from_env =
            resolve_client_connection_with_env(None, None, None, Some(&file_toml), |k| {
                env_map.get(k).cloned()
            })
            .unwrap();
        assert_eq!(client_from_env.api_url, "http://127.0.0.1:8899");
        assert_eq!(
            client_from_env.api_key.as_deref(),
            Some("key-from-env-file")
        );

        // CLI --api-key-file overrides env and TOML.
        let from_cli_file = AppConfig::resolve_with_env(
            CliServeOverrides {
                config_file: Some(file_toml.clone()),
                api_key_file: Some(cli_key_file.clone()),
                ..Default::default()
            },
            |k| env_map.get(k).cloned(),
        )
        .unwrap();
        assert_eq!(
            from_cli_file.load_api_key().unwrap().as_deref(),
            Some("key-from-cli-file")
        );

        // CLI --api-key overrides unreadable TOML api_key_file without touching the TOML key file.
        let unreadable_ref_toml = dir.path().join("unreadable-ref.toml");
        fs::write(
            &unreadable_ref_toml,
            "api_key_file = '/nonexistent/daemon-only/secret'\n",
        )
        .unwrap();
        let client_cli_override = resolve_client_connection_with_env(
            Some("https://override.example.com".to_string()),
            Some("  cli-inline-override  ".to_string()),
            None,
            Some(&unreadable_ref_toml),
            |_| None,
        )
        .unwrap();
        assert_eq!(client_cli_override.api_url, "https://override.example.com");
        assert_eq!(
            client_cli_override.api_key.as_deref(),
            Some("cli-inline-override")
        );
    }

    #[test]
    fn rejects_conflicting_empty_and_unreadable_api_key_configs() {
        let dir = TempDir::new().unwrap();

        // 1. Conflicting api_key and api_key_file in the same TOML file.
        let conflicting_toml = dir.path().join("conflict.toml");
        fs::write(
            &conflicting_toml,
            r#"
discord_webhook_url = "https://discord.com/api/webhooks/1/abc"
api_key = "inline-secret"
api_key_file = "/tmp/file-secret"
"#,
        )
        .unwrap();
        assert!(matches!(
            FileConfig::load_from_path(&conflicting_toml),
            Err(ConfigError::ConflictingSecretSources {
                layer: "config TOML",
                ..
            })
        ));
        assert!(matches!(
            resolve_client_connection_with_env(None, None, None, Some(&conflicting_toml), |_| None),
            Err(ConfigError::ConflictingSecretSources {
                layer: "config TOML",
                ..
            })
        ));

        // 2. Conflicting NIXPKGS_NOTIFIER_API_KEY and NIXPKGS_NOTIFIER_API_KEY_FILE in env.
        let mut bad_env = HashMap::new();
        bad_env.insert("NIXPKGS_NOTIFIER_API_KEY", "inline".to_string());
        bad_env.insert("NIXPKGS_NOTIFIER_API_KEY_FILE", "/tmp/file".to_string());
        assert!(matches!(
            AppConfig::resolve_with_env(
                CliServeOverrides {
                    discord_webhook_url: Some("https://discord.com/api/webhooks/1/abc".to_string()),
                    ..Default::default()
                },
                |k| bad_env.get(k).cloned(),
            ),
            Err(ConfigError::ConflictingSecretSources {
                layer: "environment",
                ..
            })
        ));

        // 3. Conflicting --api-key and --api-key-file in CLI layer.
        assert!(matches!(
            resolve_client_connection_with_env(
                None,
                Some("inline".to_string()),
                Some(PathBuf::from("/tmp/file")),
                None,
                |_| None,
            ),
            Err(ConfigError::ConflictingSecretSources {
                layer: "CLI flags",
                ..
            })
        ));

        // 4. Empty or whitespace-only inline key.
        assert!(matches!(
            resolve_client_connection_with_env(None, Some("   ".to_string()), None, None, |_| None),
            Err(ConfigError::EmptyApiKey)
        ));
        let mut manual_cfg =
            AppConfig::default_nixpkgs_with_webhook_url("https://discord.com/api/webhooks/1/abc");
        manual_cfg.api_key = Some(SecretSource::Value("  \n\t ".to_string()));
        assert!(matches!(
            manual_cfg.load_api_key(),
            Err(ConfigError::EmptyApiKey)
        ));

        // 5. Empty or whitespace-only key file.
        let empty_key_file = dir.path().join("empty.key");
        fs::write(&empty_key_file, "  \n\t  ").unwrap();
        manual_cfg.api_key = Some(SecretSource::File(empty_key_file.clone()));
        assert!(matches!(
            manual_cfg.load_api_key(),
            Err(ConfigError::EmptyApiKeyFile { .. })
        ));
        assert!(matches!(
            resolve_client_connection_with_env(None, None, Some(empty_key_file), None, |_| None),
            Err(ConfigError::EmptyApiKeyFile { .. })
        ));

        // 6. Unreadable / missing key file.
        let missing_key_file = dir.path().join("missing.key");
        manual_cfg.api_key = Some(SecretSource::File(missing_key_file.clone()));
        assert!(matches!(
            manual_cfg.load_api_key(),
            Err(ConfigError::ReadApiKeyFile { .. })
        ));
        assert!(matches!(
            resolve_client_connection_with_env(None, None, Some(missing_key_file), None, |_| None),
            Err(ConfigError::ReadApiKeyFile { .. })
        ));
    }

    #[test]
    fn discovers_system_config_fallback_and_prefers_xdg_over_system() {
        let dir = TempDir::new().unwrap();
        let etc_cfg = dir.path().join("etc-config.toml");
        let etc_key = dir.path().join("etc.key");
        fs::write(&etc_key, "system-api-key\n").unwrap();
        fs::write(
            &etc_cfg,
            format!(
                "api_url = 'https://system.example.com'\n\
                 listen = '0.0.0.0:8787'\n\
                 discord_webhook_url = 'https://discord.com/api/webhooks/1/system'\n\
                 api_key_file = '{}'\n\
                 default_repo = 'org/system-repo'\n",
                etc_key.display()
            ),
        )
        .unwrap();

        // 1. With no XDG/HOME env (e.g. systemd service), falls back to system_config_path.
        let sys_app =
            AppConfig::resolve_with_paths(CliServeOverrides::default(), Some(&etc_cfg), |_| None)
                .unwrap();
        assert_eq!(sys_app.listen, "0.0.0.0:8787");
        assert_eq!(sys_app.default_repo, "org/system-repo");
        assert_eq!(
            sys_app.load_api_key().unwrap().as_deref(),
            Some("system-api-key")
        );

        let sys_client =
            resolve_client_connection_with_paths(None, None, None, None, Some(&etc_cfg), |_| None)
                .unwrap();
        assert_eq!(sys_client.api_url, "https://system.example.com");
        assert_eq!(sys_client.api_key.as_deref(), Some("system-api-key"));

        // 2. When XDG_CONFIG_HOME exists, XDG config overrides system_config_path.
        let xdg_dir = TempDir::new().unwrap();
        let xdg_pkg_dir = xdg_dir.path().join("nixpkgs-notifier");
        fs::create_dir_all(&xdg_pkg_dir).unwrap();
        fs::write(
            xdg_pkg_dir.join("config.toml"),
            r#"
api_url = "https://xdg.example.com"
discord_webhook_url = "https://discord.com/api/webhooks/1/xdg"
api_key = "xdg-api-key"
default_repo = "org/xdg-repo"
"#,
        )
        .unwrap();

        let xdg_str = xdg_dir.path().to_str().unwrap().to_string();
        let mut env_map = HashMap::new();
        env_map.insert("XDG_CONFIG_HOME", xdg_str);

        let xdg_app =
            AppConfig::resolve_with_paths(CliServeOverrides::default(), Some(&etc_cfg), |k| {
                env_map.get(k).cloned()
            })
            .unwrap();
        assert_eq!(xdg_app.default_repo, "org/xdg-repo");
        assert_eq!(
            xdg_app.load_api_key().unwrap().as_deref(),
            Some("xdg-api-key")
        );

        let xdg_client =
            resolve_client_connection_with_paths(None, None, None, None, Some(&etc_cfg), |k| {
                env_map.get(k).cloned()
            })
            .unwrap();
        assert_eq!(xdg_client.api_url, "https://xdg.example.com");
        assert_eq!(xdg_client.api_key.as_deref(), Some("xdg-api-key"));

        // 3. When neither XDG nor system_config_path exists, falls back cleanly to built-in defaults.
        let missing_etc = dir.path().join("nonexistent-etc.toml");
        let default_client = resolve_client_connection_with_paths(
            None,
            None,
            None,
            None,
            Some(&missing_etc),
            |_| None,
        )
        .unwrap();
        assert_eq!(default_client.api_url, DEFAULT_API_URL);
        assert_eq!(default_client.api_key, None);
    }

    #[test]
    fn resolves_notify_on_add_default_toml_env_and_cli_precedence() {
        let toml_false = NamedTempFile::new().unwrap();
        fs::write(
            toml_false.path(),
            r#"
discord_webhook_url = "https://discord.com/api/webhooks/1/abc"
notify_on_add = false
"#,
        )
        .unwrap();

        // TOML `notify_on_add = false` overrides default `true`.
        let from_toml = AppConfig::resolve_with_env(
            CliServeOverrides {
                config_file: Some(toml_false.path().to_path_buf()),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        assert!(!from_toml.notify_on_add);
        assert!(!from_toml.to_public_config().notify_on_add);

        // Env `NIXPKGS_NOTIFIER_NOTIFY_ON_ADD` overrides TOML.
        for (raw, expected) in [
            ("true", true),
            ("1", true),
            ("YES", true),
            ("on", true),
            ("false", false),
            ("0", false),
            ("No", false),
            ("OFF", false),
        ] {
            let from_env = AppConfig::resolve_with_env(
                CliServeOverrides {
                    config_file: Some(toml_false.path().to_path_buf()),
                    ..Default::default()
                },
                |k| (k == "NIXPKGS_NOTIFIER_NOTIFY_ON_ADD").then(|| raw.to_string()),
            )
            .unwrap();
            assert_eq!(from_env.notify_on_add, expected, "raw env={raw}");
        }

        // CLI overrides env and TOML.
        let from_cli_false = AppConfig::resolve_with_env(
            CliServeOverrides {
                config_file: Some(toml_false.path().to_path_buf()),
                notify_on_add: Some(false),
                ..Default::default()
            },
            |k| (k == "NIXPKGS_NOTIFIER_NOTIFY_ON_ADD").then(|| "true".to_string()),
        )
        .unwrap();
        assert!(!from_cli_false.notify_on_add);

        let from_cli_true = AppConfig::resolve_with_env(
            CliServeOverrides {
                config_file: Some(toml_false.path().to_path_buf()),
                notify_on_add: Some(true),
                ..Default::default()
            },
            |k| (k == "NIXPKGS_NOTIFIER_NOTIFY_ON_ADD").then(|| "false".to_string()),
        )
        .unwrap();
        assert!(from_cli_true.notify_on_add);

        // Invalid boolean env fails fast.
        let err = AppConfig::resolve_with_env(
            CliServeOverrides {
                discord_webhook_url: Some("https://discord.com/api/webhooks/1/abc".to_string()),
                ..Default::default()
            },
            |k| (k == "NIXPKGS_NOTIFIER_NOTIFY_ON_ADD").then(|| "maybe".to_string()),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidEnvBool {
                name: "NIXPKGS_NOTIFIER_NOTIFY_ON_ADD",
                ..
            }
        ));
    }
}
