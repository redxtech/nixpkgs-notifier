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
    pub default_repo: Option<String>,
    pub branches: Option<Vec<String>>,
    pub base_branches: Option<Vec<String>>,
    pub events: Option<Vec<String>>,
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
            .field("default_repo", &self.default_repo)
            .field("branches", &self.branches)
            .field("base_branches", &self.base_branches)
            .field("events", &self.events)
            .field("watch", &self.watch)
            .field("repos", &self.repos)
            .finish()
    }
}

impl FileConfig {
    pub fn load_from_path(path: &Path) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::ReadFile {
            path: path.to_path_buf(),
            source,
        })?;
        toml::from_str(&raw).map_err(|source| ConfigError::ParseToml {
            path: path.to_path_buf(),
            source,
        })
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
    pub default_repo: Option<String>,
    pub branches: Option<Vec<String>>,
    pub no_branches: bool,
    pub base_branches: Option<Vec<String>>,
    pub events: Option<Vec<String>>,
    pub watch: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub listen: String,
    pub db_path: PathBuf,
    pub poll_interval_secs: u64,
    pub discord_webhook: SecretSource,
    pub github_token: Option<SecretSource>,
    pub default_repo: String,
    pub default_rule: RepoRule,
    pub global_events: EventFilter,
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

fn load_config_with_env<F>(
    cli_config_file: Option<&Path>,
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

    if let Some(default_path) = default_config_path_with_env(env_fn) {
        match fs::read_to_string(&default_path) {
            Ok(raw) => {
                let parsed = toml::from_str(&raw).map_err(|source| ConfigError::ParseToml {
                    path: default_path,
                    source,
                })?;
                return Ok(Some(parsed));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(source) => {
                return Err(ConfigError::ReadFile {
                    path: default_path,
                    source,
                });
            }
        }
    }

    Ok(None)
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
            default_repo: DEFAULT_REPO.to_string(),
            default_rule,
            global_events: EventFilter::default_all(),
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
            default_repo: DEFAULT_REPO.to_string(),
            default_rule,
            global_events: EventFilter::default_all(),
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

    pub fn resolve(cli: CliServeOverrides) -> Result<Self, ConfigError> {
        Self::resolve_with_env(cli, |key| std::env::var(key).ok())
    }

    pub fn resolve_with_env<F>(cli: CliServeOverrides, env_fn: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let file_cfg =
            load_config_with_env(cli.config_file.as_deref(), &env_fn)?.unwrap_or_default();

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
            default_repo,
            default_rule,
            global_events,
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
        }
    }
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
    if let Some(file_cfg) = load_config_with_env(cli_config_file, &env_fn)? {
        if let Some(url) = file_cfg
            .api_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return Ok(url);
        }
        if let Some(listen) = file_cfg
            .listen
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return Ok(format!("http://{listen}"));
        }
    }
    Ok(DEFAULT_API_URL.to_string())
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
}
