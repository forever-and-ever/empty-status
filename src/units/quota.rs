use std::{
    collections::HashMap,
    fmt,
    future::Future,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use chrono::{DateTime, Local, TimeZone, Utc};
use reqwest::Url;
use serde::{Deserialize, de};
use serde_inline_default::serde_inline_default;
use tokio::{process::Command, time::timeout};

use crate::{
    core::{Button, Health, View},
    display::color_by_percent_remaining,
    probe_io::{ProbeIo, TransportError},
    render::{
        color::{GREY, VIOLET},
        markup::Markup,
    },
    units::{Cycle, FiniteCycle, MouseOrbit, ProbeError, Reaction, RestorableCycle, error_view},
};

pub const TIMEOUT: Duration = Duration::from_secs(10);
const SOURCE_TIMEOUT: Duration = Duration::from_secs(8);
const CODEX_TIMEOUT: Duration = Duration::from_secs(6);
const OPENROUTER_CREDITS_ENDPOINT: &str = "https://openrouter.ai/api/v1/credits";
const TOKEN_LIMIT: usize = 16 * 1024;
const RESPONSE_LIMIT: usize = 1 << 20;
const CLAUDE_USAGE_ENDPOINT: &str = "https://api.anthropic.com/api/oauth/usage";
const RETRY_FIRST: Duration = Duration::from_secs(10);
const RETRY_MAX: Duration = Duration::from_secs(600);

cycle!(
    enum Facet {
        Remaining,
        Resets,
    }
);

#[serde_inline_default]
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde_inline_default("quota".to_owned())]
    label: String,
    #[serde(default)]
    providers: Providers,
    #[serde(default)]
    account_nicknames: HashMap<String, String>,
    #[serde_inline_default(PathBuf::from("codex"))]
    codex_binary: PathBuf,
    #[serde_inline_default(1800.0)]
    stale_after_sec: f64,
    #[serde_inline_default(86400.0)]
    error_after_sec: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "source", rename_all = "lowercase", deny_unknown_fields)]
enum ProviderConfig {
    Claude,
    Codex,
    OpenRouter { token_file: PathBuf },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Provider {
    Claude,
    Codex,
    OpenRouter,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Providers(FiniteCycle<ProviderConfig>);

#[derive(Debug)]
pub struct Sample {
    feeds: HashMap<Provider, Feed>,
}

type Feed = Result<Snapshot, ProbeError>;

#[derive(Debug)]
struct Snapshot {
    captured_at: DateTime<Utc>,
    limits: Vec<Limit>,
}

#[derive(Debug)]
struct Limit {
    account: Option<String>,
    window: Option<Window>,
    remaining: Quantity,
    resets_at: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
enum Quantity {
    Unavailable,
    Percent(u8),
    Dollars { remaining: f64, capacity: f64 },
}

#[derive(Debug, Clone, Copy)]
enum Window {
    FiveHours,
    Week,
}

#[derive(Debug)]
pub struct Model {
    codex_binary: PathBuf,
    account_nicknames: HashMap<String, String>,
    label: String,
    modes: MouseOrbit<Facet, Providers>,
    stale_after: Duration,
    error_after: Duration,
    latest: Option<Sample>,
    polls: HashMap<Provider, Poll>,
}

persist!(Model.modes, orbit);

#[derive(Debug, Clone)]
pub struct Request {
    cooling: Vec<Provider>,
    codex_binary: PathBuf,
    account_nicknames: HashMap<String, String>,
    providers: Providers,
}

pub type Reply = Result<Sample, ProbeError>;

#[derive(Debug)]
struct Poll {
    completed: Instant,
    failures: u8,
    retry: Duration,
}

impl Poll {
    fn record(&mut self, feed: &Feed, now: Instant) {
        self.completed = now;
        let failed = match feed {
            Err(_) => true,
            Ok(snapshot) => snapshot
                .limits
                .iter()
                .any(|limit| matches!(limit.remaining, Quantity::Unavailable)),
        };
        if failed {
            self.failures = self.failures.saturating_add(1).min(7);
            self.retry = (RETRY_FIRST * (1 << (self.failures - 1))).min(RETRY_MAX);
            if let Err(ProbeError::Transport(TransportError::RateLimited(delay))) = feed {
                // Server-directed cooldowns outrank the client's exponential cap.
                self.retry = self.retry.max(*delay);
            }
        } else {
            self.failures = 0;
            self.retry = Duration::ZERO;
        }
    }

    fn due(&self, cadence: Duration) -> Instant {
        let delay = if self.failures == 0 {
            cadence
        } else {
            self.retry
        };
        self.completed
            .checked_add(delay)
            .unwrap_or_else(|| self.completed + RETRY_MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceState {
    Fresh,
    Stale,
    Expired,
    Missing,
}

impl Default for Providers {
    fn default() -> Self {
        Self(FiniteCycle::new(
            ProviderConfig::Claude,
            [ProviderConfig::Codex],
        ))
    }
}

impl Providers {
    fn new(providers: Vec<ProviderConfig>) -> Result<Self, String> {
        let mut providers = providers.into_iter();
        let first = providers
            .next()
            .ok_or_else(|| "quota provider set cannot be empty".to_owned())?;
        let cycle = FiniteCycle::new(first, providers);
        for (index, provider) in cycle.points().iter().enumerate() {
            if cycle.points()[..index]
                .iter()
                .any(|other| other.provider() == provider.provider())
            {
                return Err(format!(
                    "duplicate quota provider `{}`",
                    provider.provider()
                ));
            }
            if let ProviderConfig::OpenRouter { token_file } = provider
                && !token_file.is_absolute()
            {
                return Err("OpenRouter token_file must be an absolute path".to_owned());
            }
        }
        Ok(Self(cycle))
    }

    fn selected(&self) -> Provider {
        self.0.focus().provider()
    }

    fn contains(&self, provider: Provider) -> bool {
        self.0
            .points()
            .iter()
            .any(|configured| configured.provider() == provider)
    }

    fn openrouter_token_file(&self) -> Option<&Path> {
        self.0.points().iter().find_map(|provider| match provider {
            ProviderConfig::OpenRouter { token_file } => Some(token_file.as_path()),
            ProviderConfig::Claude | ProviderConfig::Codex => None,
        })
    }
}

impl Cycle for Providers {
    fn advance(&mut self) {
        self.0.advance();
    }
}

impl RestorableCycle for Providers {
    fn point(&self) -> &'static str {
        self.selected().key()
    }

    fn seek(&mut self, point: &str) -> bool {
        self.0.seek(|provider| provider.provider().key() == point)
    }
}

impl<'de> Deserialize<'de> for Providers {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        Self::new(Vec::<ProviderConfig>::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

impl ProviderConfig {
    const fn provider(&self) -> Provider {
        match self {
            Self::Claude => Provider::Claude,
            Self::Codex => Provider::Codex,
            Self::OpenRouter { .. } => Provider::OpenRouter,
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenRouter => "openrouter",
        })
    }
}

impl Provider {
    const fn key(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::OpenRouter => "OpenRouter",
        }
    }

    const fn sigil(self) -> &'static str {
        match self {
            Self::Claude => "cc",
            Self::Codex => "cx",
            Self::OpenRouter => "or",
        }
    }
}

impl Window {
    const fn label(self) -> &'static str {
        match self {
            Self::FiveHours => "5h",
            Self::Week => "1w",
        }
    }
}

impl Quantity {
    fn markup(self) -> Markup {
        let (text, percent) = match self {
            Self::Unavailable => return Markup::text("unavailable").fg(VIOLET),
            Self::Percent(remaining) => (format!("{remaining:>3}%"), f64::from(remaining)),
            Self::Dollars {
                remaining,
                capacity,
            } => {
                let text = if remaining < 0.0 {
                    format!("-${:.2}", -remaining)
                } else {
                    format!("${remaining:.2}")
                };
                let percent = if capacity > 0.0 {
                    remaining / capacity * 100.0
                } else {
                    0.0
                };
                (text, percent)
            }
        };
        Markup::text(text).fg(color_by_percent_remaining(percent))
    }
}

impl Model {
    pub fn new(config: Config) -> Result<Self, String> {
        if config.label.is_empty() {
            return Err("quota label must not be empty".to_owned());
        }
        if config
            .account_nicknames
            .values()
            .any(|name| name.trim().is_empty())
        {
            return Err("account nicknames must not be empty".to_owned());
        }
        let stale_after = Duration::try_from_secs_f64(config.stale_after_sec)
            .map_err(|error| format!("stale_after_sec is not a duration: {error}"))?;
        let error_after = Duration::try_from_secs_f64(config.error_after_sec)
            .map_err(|error| format!("error_after_sec is not a duration: {error}"))?;
        if error_after <= stale_after {
            return Err(
                "quota ages must be finite and error_after_sec must exceed stale_after_sec"
                    .to_owned(),
            );
        }
        Ok(Self {
            codex_binary: config.codex_binary,
            account_nicknames: config.account_nicknames,
            label: config.label,
            modes: MouseOrbit::new(Facet::Remaining, config.providers),
            stale_after,
            error_after,
            latest: None,
            polls: HashMap::new(),
        })
    }

    pub fn request(&self, cadence: Duration) -> Request {
        let now = Instant::now();
        Request {
            cooling: self
                .polls
                .iter()
                .filter_map(|(provider, poll)| (poll.due(cadence) > now).then_some(*provider))
                .collect(),
            codex_binary: self.codex_binary.clone(),
            account_nicknames: self.account_nicknames.clone(),
            providers: self.modes.right().clone(),
        }
    }

    pub fn poll_after(&self, cadence: Duration) -> Duration {
        let now = Instant::now();
        self.modes
            .right()
            .0
            .points()
            .iter()
            .map(|provider| {
                self.polls
                    .get(&provider.provider())
                    .map_or(Duration::ZERO, |poll| {
                        poll.due(cadence).saturating_duration_since(now)
                    })
            })
            .min()
            .unwrap_or(cadence)
    }

    pub fn apply(&mut self, reply: Reply) -> View {
        match reply {
            Ok(mut sample) => {
                let now = Instant::now();
                for (provider, feed) in &sample.feeds {
                    self.polls
                        .entry(*provider)
                        .or_insert(Poll {
                            completed: now,
                            failures: 0,
                            retry: Duration::ZERO,
                        })
                        .record(feed, now);
                }
                if let Some(previous) = self.latest.take() {
                    for (provider, feed) in previous.feeds {
                        if feed.is_ok() && !sample.feeds.get(&provider).is_some_and(Result::is_ok) {
                            let _ = sample.feeds.insert(provider, feed);
                        }
                    }
                }
                self.latest = Some(sample);
                self.render()
            }
            Err(error) => {
                // A failed whole probe must not leave already-due sources spinning.
                let now = Instant::now();
                for provider in self.modes.right().0.points() {
                    self.polls
                        .entry(provider.provider())
                        .or_insert(Poll {
                            completed: now,
                            failures: 0,
                            retry: Duration::ZERO,
                        })
                        .record(&Err(ProbeError::Transport(TransportError::Timeout)), now);
                }
                error_view(&self.label, error)
            }
        }
    }

    pub fn click(&mut self, button: Button) -> Reaction {
        match button {
            Button::Middle => Reaction::Poll,
            _ if self.modes.act(button) => Reaction::publish(self.render()),
            _ => Reaction::inert(),
        }
    }

    fn render(&self) -> View {
        let Some(sample) = self.latest.as_ref() else {
            return View::loading(&self.label);
        };
        let provider = self.modes.right().selected();
        let prefix = Markup::text(format!("{} ", self.label))
            + Markup::text(provider.sigil()).fg(GREY)
            + Markup::text(" ");
        let payload = match sample.feeds.get(&provider) {
            Some(Ok(snapshot)) => render_snapshot(snapshot, *self.modes.left()),
            Some(Err(_)) | None => Markup::bracketed(Markup::text("unavailable").fg(VIOLET)),
        };
        View::new(prefix + payload, self.health(sample))
    }

    fn health(&self, sample: &Sample) -> Health {
        let health = match self.source_state(sample, self.modes.right().selected()) {
            SourceState::Fresh => Health::Ok,
            SourceState::Stale => Health::Degraded,
            SourceState::Expired | SourceState::Missing => Health::Error,
        };
        if let Some(Ok(snapshot)) = sample.feeds.get(&self.modes.right().selected()) {
            let failed = snapshot
                .limits
                .iter()
                .filter(|limit| matches!(limit.remaining, Quantity::Unavailable))
                .count();
            if failed > 0 && failed == snapshot.limits.len() {
                return Health::Error;
            }
            if failed > 0 && matches!(health, Health::Ok) {
                return Health::Degraded;
            }
        }
        health
    }

    fn source_state(&self, sample: &Sample, provider: Provider) -> SourceState {
        let Some(Ok(snapshot)) = sample.feeds.get(&provider) else {
            return SourceState::Missing;
        };
        let age = Utc::now()
            .signed_duration_since(snapshot.captured_at)
            .to_std()
            .unwrap_or(Duration::ZERO);
        if age > self.error_after {
            SourceState::Expired
        } else if age > self.stale_after {
            SourceState::Stale
        } else {
            SourceState::Fresh
        }
    }
}

fn render_snapshot(snapshot: &Snapshot, facet: Facet) -> Markup {
    match facet {
        Facet::Remaining => {
            if snapshot.limits.is_empty() {
                Markup::bracketed(Markup::text("no quota").fg(VIOLET))
            } else {
                Markup::join(" ", snapshot.limits.iter().map(render_remaining))
            }
        }
        Facet::Resets => {
            let resets = snapshot
                .limits
                .iter()
                .filter(|limit| limit.window.is_some())
                .map(render_reset)
                .collect::<Vec<_>>();
            if resets.is_empty() {
                Markup::bracketed(Markup::text("no reset").fg(GREY))
            } else {
                Markup::join(" ", resets)
            }
        }
    }
}

fn render_remaining(limit: &Limit) -> Markup {
    let account = limit
        .account
        .as_ref()
        .map_or_else(Markup::empty, |name| Markup::text(format!("{name} ")));
    let window = limit.window.map_or_else(Markup::empty, |window| {
        Markup::text(window.label()).fg(GREY) + Markup::text(" ")
    });
    Markup::bracketed(account + window + limit.remaining.markup())
}

fn render_reset(limit: &Limit) -> Markup {
    let account = limit
        .account
        .as_ref()
        .map_or_else(Markup::empty, |name| Markup::text(format!("{name} ")));
    let window = limit.window.map_or("", Window::label);
    let reset = limit
        .resets_at
        .and_then(|timestamp| Local.timestamp_opt(timestamp, 0).single())
        .map_or_else(
            || Markup::text("--").fg(VIOLET),
            |at| Markup::text(at.format("%a %m-%d %H:%M").to_string()),
        );
    Markup::bracketed(account + Markup::text(format!("{window}@")).fg(GREY) + reset)
}

pub async fn probe(request: Request, io: &ProbeIo) -> Reply {
    let codex_enabled =
        request.providers.contains(Provider::Codex) && !request.cooling.contains(&Provider::Codex);
    let claude_enabled = request.providers.contains(Provider::Claude)
        && !request.cooling.contains(&Provider::Claude);
    let openrouter_token = request
        .providers
        .openrouter_token_file()
        .filter(|_| !request.cooling.contains(&Provider::OpenRouter))
        .map(Path::to_path_buf);
    let codex = async {
        if codex_enabled {
            Some((
                Provider::Codex,
                sever(
                    SOURCE_TIMEOUT,
                    read_codex_quota(&request.codex_binary, &request.account_nicknames),
                )
                .await,
            ))
        } else {
            None
        }
    };
    let claude = async {
        if claude_enabled {
            Some((
                Provider::Claude,
                sever(SOURCE_TIMEOUT, Box::pin(read_claude_quota(io))).await,
            ))
        } else {
            None
        }
    };
    let openrouter = async {
        if let Some(token_file) = openrouter_token {
            Some((
                Provider::OpenRouter,
                sever(SOURCE_TIMEOUT, read_openrouter_quota(&token_file, io)).await,
            ))
        } else {
            None
        }
    };
    let (codex, claude, openrouter) = tokio::join!(codex, claude, openrouter);
    let mut feeds = HashMap::new();
    for (provider, feed) in [codex, claude, openrouter].into_iter().flatten() {
        if let Err(error) = &feed {
            tracing::warn!(%provider, %error, "quota source failed");
        }
        let _ = feeds.insert(provider, feed);
    }
    Ok(Sample { feeds })
}

async fn sever<T>(
    limit: Duration,
    future: impl Future<Output = Result<T, ProbeError>>,
) -> Result<T, ProbeError> {
    timeout(limit, future)
        .await
        .map_err(|_| ProbeError::Transport(TransportError::Timeout))?
}

async fn read_codex_quota(binary: &Path, nicknames: &HashMap<String, String>) -> Feed {
    let mut command = Command::new(binary);
    let _ = command
        .arg("quota")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = timeout(CODEX_TIMEOUT, command.output())
        .await
        .map_err(|_| ProbeError::Transport(TransportError::Timeout))?
        .map_err(|error| ProbeError::Unit(format!("cannot read Codex quotas: {error}")))?;
    if !output.status.success() {
        return Err(ProbeError::Unit(format!(
            "{} quota failed: {}",
            binary.display(),
            output.status
        )));
    }
    if output.stdout.len() > RESPONSE_LIMIT {
        return Err(ProbeError::Unit(
            "Codex quota response exceeds size limit".to_owned(),
        ));
    }
    let envelope: CodexEnvelope = serde_json::from_slice(&output.stdout)
        .map_err(|error| ProbeError::Unit(format!("invalid Codex quota response: {error}")))?;
    Ok(envelope.snapshot(nicknames, Utc::now()))
}

#[derive(Debug, Deserialize)]
struct CodexEnvelope {
    accounts: Vec<CodexAccount>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexAccount {
    id: String,
    email: Option<String>,
    remaining_percent: Option<f64>,
    resets_at: Option<i64>,
}

impl CodexEnvelope {
    fn snapshot(self, nicknames: &HashMap<String, String>, captured_at: DateTime<Utc>) -> Snapshot {
        Snapshot {
            captured_at,
            limits: self
                .accounts
                .into_iter()
                .map(|account| {
                    let email = account.email.unwrap_or(account.id);
                    let name = nicknames.get(&email).cloned().unwrap_or(email);
                    Limit {
                        account: Some(name),
                        window: Some(Window::Week),
                        remaining: account
                            .remaining_percent
                            .and_then(percent)
                            .map_or(Quantity::Unavailable, Quantity::Percent),
                        resets_at: account.resets_at,
                    }
                })
                .collect(),
        }
    }
}

async fn read_openrouter_quota(token_file: &Path, io: &ProbeIo) -> Feed {
    let raw = io.read(token_file).await?;
    if raw.len() > TOKEN_LIMIT {
        return Err(ProbeError::Unit(format!(
            "OpenRouter token exceeds {TOKEN_LIMIT} bytes"
        )));
    }
    let token = std::str::from_utf8(&raw)
        .map_err(|_| ProbeError::Unit("OpenRouter token is not UTF-8".to_owned()))?
        .trim();
    if token.is_empty() {
        return Err(ProbeError::Unit("OpenRouter token is empty".to_owned()));
    }
    let url = Url::parse(OPENROUTER_CREDITS_ENDPOINT)
        .map_err(|error| ProbeError::Unit(format!("invalid OpenRouter endpoint: {error}")))?;
    let body = io.get_bearer(url, token).await?;
    let envelope = serde_json::from_slice::<OpenRouterEnvelope>(&body)
        .map_err(|error| ProbeError::Unit(format!("invalid OpenRouter response: {error}")))?;
    envelope.snapshot(Utc::now())
}

#[derive(Debug, Deserialize)]
struct OpenRouterEnvelope {
    data: OpenRouterCredits,
}

#[derive(Debug, Deserialize)]
struct OpenRouterCredits {
    total_credits: f64,
    total_usage: f64,
}

impl OpenRouterEnvelope {
    fn snapshot(self, captured_at: DateTime<Utc>) -> Feed {
        let credits = self.data;
        if !credits.total_credits.is_finite()
            || !credits.total_usage.is_finite()
            || credits.total_credits < 0.0
            || credits.total_usage < 0.0
        {
            return Err(ProbeError::Unit(
                "OpenRouter returned invalid credit totals".to_owned(),
            ));
        }
        Ok(Snapshot {
            captured_at,
            limits: vec![Limit {
                account: None,
                window: None,
                remaining: Quantity::Dollars {
                    remaining: credits.total_credits - credits.total_usage,
                    capacity: credits.total_credits,
                },
                resets_at: None,
            }],
        })
    }
}

// Read Claude-owned credentials afresh; never race its rotating refresh token.
async fn read_claude_quota(io: &ProbeIo) -> Feed {
    let root = nonempty_env_path("CLAUDE_CONFIG_DIR")
        .or_else(|| nonempty_env_path("HOME").map(|home| home.join(".claude")))
        .ok_or_else(|| {
            ProbeError::Unit("Claude credentials directory is unavailable".to_owned())
        })?;
    let raw = io.read(root.join(".credentials.json")).await?;
    if raw.len() > TOKEN_LIMIT {
        return Err(ProbeError::Unit(
            "Claude credentials exceed size limit".to_owned(),
        ));
    }
    let credentials: ClaudeCredentials = serde_json::from_slice(&raw).map_err(|_| {
        ProbeError::Unit("invalid Claude credentials; log in with Claude Code".to_owned())
    })?;
    let oauth = credentials.claude_ai_oauth;
    if oauth.access_token.trim().is_empty() || oauth.expires_at <= Utc::now().timestamp_millis() {
        return Err(ProbeError::Unit(
            "Claude credentials expired or empty; renew through Claude Code".to_owned(),
        ));
    }
    let url =
        Url::parse(CLAUDE_USAGE_ENDPOINT).map_err(|error| ProbeError::Unit(error.to_string()))?;
    let body = io
        .get_bearer_headers(
            url,
            &oauth.access_token,
            [("anthropic-beta", "oauth-2025-04-20")],
        )
        .await?;
    let usage: ClaudeUsage = serde_json::from_slice(&body)
        .map_err(|_| ProbeError::Unit("invalid Claude usage response".to_owned()))?;
    usage.snapshot(Utc::now())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeCredentials {
    claude_ai_oauth: ClaudeOauth,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeOauth {
    access_token: String,
    expires_at: i64,
}

#[derive(Debug, Deserialize)]
struct ClaudeUsage {
    five_hour: Option<ClaudeWindow>,
    seven_day: Option<ClaudeWindow>,
}

#[derive(Debug, Deserialize)]
struct ClaudeWindow {
    utilization: f64,
    resets_at: Option<DateTime<Utc>>,
}

impl ClaudeUsage {
    fn snapshot(self, captured_at: DateTime<Utc>) -> Feed {
        let limits = [
            (Window::FiveHours, self.five_hour),
            (Window::Week, self.seven_day),
        ]
        .into_iter()
        .map(|(window, usage)| {
            // An absent window is unknown, never an invented 100% remaining.
            let remaining = usage
                .as_ref()
                .and_then(|limit| percent(limit.utilization))
                .map_or(Quantity::Unavailable, |used| Quantity::Percent(100 - used));
            Limit {
                account: None,
                window: Some(window),
                remaining,
                resets_at: usage
                    .and_then(|limit| limit.resets_at)
                    .map(|at| at.timestamp()),
            }
        })
        .collect::<Vec<_>>();
        if limits
            .iter()
            .all(|limit| matches!(limit.remaining, Quantity::Unavailable))
        {
            return Err(ProbeError::Unit(
                "Claude usage response contains no limits".to_owned(),
            ));
        }
        Ok(Snapshot {
            captured_at,
            limits,
        })
    }
}

fn nonempty_env_path(name: &str) -> Option<PathBuf> {
    let value = std::env::var_os(name)?;
    (!value.is_empty()).then(|| PathBuf::from(value))
}

fn percent(value: f64) -> Option<u8> {
    value
        .is_finite()
        .then(|| value.round().clamp(0.0, 100.0) as u8)
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, future, path::PathBuf, time::Duration};

    use chrono::Utc;

    use super::ClaudeUsage;
    use super::{
        CodexEnvelope, Config, Facet, Limit, Model, OpenRouterEnvelope, Provider, ProviderConfig,
        Providers, Quantity, Snapshot, Window, sever,
    };
    use crate::{
        core::{Button, Health},
        probe_io::TransportError,
        units::{ProbeError, Reaction},
    };

    #[test]
    fn provider_retries_back_off_independently_and_recover() {
        use std::time::Instant;
        let now = Instant::now();
        let mut failed = super::Poll {
            completed: now,
            failures: 0,
            retry: Duration::ZERO,
        };
        let healthy = super::Poll {
            completed: now,
            failures: 0,
            retry: Duration::ZERO,
        };
        let cadence = Duration::from_secs(60);
        for seconds in [10, 20, 40, 80, 160, 320, 600, 600] {
            failed.record(&Err(ProbeError::Transport(TransportError::Timeout)), now);
            assert_eq!(failed.due(cadence) - now, Duration::from_secs(seconds));
            assert_eq!(healthy.due(cadence) - now, cadence);
        }
        failed.record(
            &Err(ProbeError::Transport(TransportError::RateLimited(
                Duration::from_mins(15),
            ))),
            now,
        );
        assert_eq!(failed.due(cadence) - now, Duration::from_mins(15));
        failed.record(
            &Ok(Snapshot {
                captured_at: Utc::now(),
                limits: Vec::new(),
            }),
            now,
        );
        assert_eq!(failed.due(cadence) - now, cadence);
        // A CLI may exit zero yet return unavailable accounts: this is still failure.
        failed.record(
            &Ok(Snapshot {
                captured_at: Utc::now(),
                limits: vec![Limit {
                    account: None,
                    window: Some(Window::Week),
                    remaining: Quantity::Unavailable,
                    resets_at: None,
                }],
            }),
            now,
        );
        assert_eq!(failed.due(cadence) - now, Duration::from_secs(10));
    }

    #[test]
    fn provider_set_rejects_duplicates_and_relative_secrets() {
        assert!(Providers::new(vec![ProviderConfig::Codex, ProviderConfig::Codex]).is_err());
        assert!(
            Providers::new(vec![ProviderConfig::OpenRouter {
                token_file: PathBuf::from("token"),
            }])
            .is_err()
        );
    }

    #[test]
    fn codex_accounts_keep_separate_labels_and_failures() {
        let raw = r#"{"accounts":[
            {"id":"a","email":"a@example.com","remainingPercent":73,"resetsAt":1776967090},
            {"id":"b","email":"b@example.com","remainingPercent":null,"resetsAt":null}
        ]}"#;
        let envelope = serde_json::from_str::<CodexEnvelope>(raw);
        assert!(envelope.is_ok());
        let Ok(envelope) = envelope else { return };
        let names = HashMap::from([
            ("a@example.com".into(), "main".into()),
            ("b@example.com".into(), "alt".into()),
        ]);
        let snapshot = envelope.snapshot(&names, Utc::now());
        assert_eq!(
            snapshot
                .limits
                .iter()
                .map(|limit| limit.account.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("main"), Some("alt")]
        );
        assert!(matches!(
            snapshot.limits[0].remaining,
            Quantity::Percent(73)
        ));
        assert!(matches!(
            snapshot.limits[1].remaining,
            Quantity::Unavailable
        ));
        let rendered = super::render_snapshot(&snapshot, Facet::Remaining).to_string();
        assert!(
            rendered.contains("main ")
                && rendered.contains("alt ")
                && rendered.contains("unavailable")
        );
    }

    #[test]
    fn parses_openrouter_dollars_without_fabricating_a_window() {
        let envelope = serde_json::from_str::<OpenRouterEnvelope>(
            r#"{"data":{"total_credits":100.5,"total_usage":25.75}}"#,
        );
        assert!(envelope.is_ok());
        let Ok(envelope) = envelope else { return };
        let snapshot = envelope.snapshot(Utc::now());
        assert!(snapshot.is_ok());
        let Ok(snapshot) = snapshot else { return };
        assert!(snapshot.limits[0].window.is_none());
        assert!(matches!(
            snapshot.limits[0].remaining,
            Quantity::Dollars {
                remaining: 74.75,
                capacity: 100.5,
            }
        ));
    }

    #[test]
    fn claude_usage_keeps_exhausted_and_unknown_windows_distinct() {
        // Session telemetry omitted exhausted windows; account usage must not hide them.
        let usage = serde_json::from_str::<ClaudeUsage>(
            r#"{
            "five_hour":{"utilization":100,"resets_at":"2026-09-10T18:49:59.997744+00:00"},
            "seven_day":{"utilization":38,"resets_at":null}
        }"#,
        );
        assert!(usage.is_ok());
        let Ok(usage) = usage else { return };
        let snapshot = usage.snapshot(Utc::now());
        assert!(snapshot.is_ok());
        let Ok(snapshot) = snapshot else { return };
        assert!(matches!(snapshot.limits[0].remaining, Quantity::Percent(0)));
        assert!(matches!(
            snapshot.limits[1].remaining,
            Quantity::Percent(62)
        ));
        assert!(snapshot.limits[0].resets_at.is_some());
        let partial = ClaudeUsage {
            five_hour: None,
            seven_day: Some(super::ClaudeWindow {
                utilization: 38.0,
                resets_at: None,
            }),
        };
        let snapshot = partial.snapshot(Utc::now());
        assert!(snapshot.is_ok());
        let Ok(snapshot) = snapshot else { return };
        assert!(matches!(
            snapshot.limits[0].remaining,
            Quantity::Unavailable
        ));
    }

    #[test]
    fn provider_and_facet_generators_traverse_the_product() {
        let providers = Providers::new(vec![
            ProviderConfig::Claude,
            ProviderConfig::Codex,
            ProviderConfig::OpenRouter {
                token_file: PathBuf::from("/run/secrets/openrouter"),
            },
        ]);
        assert!(providers.is_ok());
        let Ok(providers) = providers else { return };
        let model = Model::new(Config {
            codex_binary: PathBuf::from("codex"),
            account_nicknames: HashMap::new(),
            label: "quota".to_owned(),
            providers,
            stale_after_sec: 60.0,
            error_after_sec: 120.0,
        });
        assert!(model.is_ok());
        let Ok(mut model) = model else { return };
        let now = Utc::now();
        let percent_limit = |window| Limit {
            account: None,
            window: Some(window),
            remaining: Quantity::Percent(50),
            resets_at: Some(now.timestamp() + 60),
        };
        model.latest = Some(super::Sample {
            feeds: HashMap::from([
                (
                    Provider::Claude,
                    Ok(Snapshot {
                        captured_at: now,
                        limits: vec![
                            percent_limit(Window::FiveHours),
                            percent_limit(Window::Week),
                        ],
                    }),
                ),
                (
                    Provider::Codex,
                    Ok(Snapshot {
                        captured_at: now,
                        limits: vec![percent_limit(Window::Week)],
                    }),
                ),
                (
                    Provider::OpenRouter,
                    Ok(Snapshot {
                        captured_at: now,
                        limits: vec![Limit {
                            account: None,
                            window: None,
                            remaining: Quantity::Dollars {
                                remaining: 4.25,
                                capacity: 10.0,
                            },
                            resets_at: None,
                        }],
                    }),
                ),
            ]),
        });

        assert!(model.render().body.to_string().contains("cc"));
        assert!(model.render().body.to_string().contains("5h"));
        assert!(matches!(model.click(Button::Left), Reaction::Publish(_)));
        assert_eq!(*model.modes.left(), Facet::Resets);
        assert!(model.render().body.to_string().contains('@'));
        assert!(matches!(model.click(Button::Right), Reaction::Publish(_)));
        assert!(model.render().body.to_string().contains("cx"));
        assert!(matches!(model.click(Button::Right), Reaction::Publish(_)));
        assert!(model.render().body.to_string().contains("or"));
        assert!(model.render().body.to_string().contains("no reset"));
        assert!(matches!(model.click(Button::Left), Reaction::Publish(_)));
        assert!(model.render().body.to_string().contains("$4.25"));
        assert!(matches!(model.click(Button::Right), Reaction::Publish(_)));
        assert!(model.render().body.to_string().contains("cc"));
        let _ = model.apply(Ok(super::Sample {
            feeds: HashMap::from([
                (
                    Provider::Claude,
                    Err(ProbeError::Transport(TransportError::RateLimited(
                        Duration::from_secs(300),
                    ))),
                ),
                (Provider::Codex, Err(ProbeError::Unit("severed".to_owned()))),
                (
                    Provider::OpenRouter,
                    Err(ProbeError::Unit("severed".to_owned())),
                ),
            ]),
        }));
        assert!(model.render().body.to_string().contains("5h"));
        assert!(matches!(model.click(Button::Middle), Reaction::Poll));
        // A repaint or explicit refresh must neither re-age old data nor evade a 429.
        assert!(
            model
                .request(Duration::from_secs(60))
                .cooling
                .contains(&Provider::Claude)
        );
        assert!(
            model.polls[&Provider::Claude]
                .due(Duration::from_secs(60))
                .duration_since(std::time::Instant::now())
                > Duration::from_secs(299)
        );
        assert!(
            model
                .request(Duration::from_secs(60))
                .cooling
                .contains(&Provider::Codex)
        );
        let _ = model.apply(Ok(super::Sample {
            feeds: HashMap::new(),
        }));
        let Some(Ok(snapshot)) = model
            .latest
            .as_ref()
            .and_then(|sample| sample.feeds.get(&Provider::Claude))
        else {
            unreachable!("last successful sample must survive suppression")
        };
        assert_eq!(snapshot.captured_at, now);
    }

    #[test]
    fn border_health_belongs_only_to_the_selected_provider() {
        let providers = Providers::new(vec![
            ProviderConfig::Claude,
            ProviderConfig::Codex,
            ProviderConfig::OpenRouter {
                token_file: PathBuf::from("/run/secrets/openrouter"),
            },
        ]);
        assert!(providers.is_ok());
        let Ok(providers) = providers else { return };
        let model = Model::new(Config {
            codex_binary: PathBuf::from("codex"),
            account_nicknames: HashMap::new(),
            label: "quota".to_owned(),
            providers,
            stale_after_sec: 60.0,
            error_after_sec: 120.0,
        });
        assert!(model.is_ok());
        let Ok(mut model) = model else { return };
        let now = Utc::now();
        model.latest = Some(super::Sample {
            feeds: HashMap::from([
                (
                    Provider::Claude,
                    Ok(Snapshot {
                        captured_at: now - chrono::Duration::seconds(90),
                        limits: Vec::new(),
                    }),
                ),
                (Provider::Codex, Err(ProbeError::Unit("severed".to_owned()))),
                (
                    Provider::OpenRouter,
                    Ok(Snapshot {
                        captured_at: now,
                        limits: Vec::new(),
                    }),
                ),
            ]),
        });

        assert_eq!(model.render().health, Health::Degraded);
        assert!(matches!(model.click(Button::Right), Reaction::Publish(_)));
        assert_eq!(model.render().health, Health::Error);
        assert!(matches!(model.click(Button::Right), Reaction::Publish(_)));
        assert_eq!(model.render().health, Health::Ok);

        let Some(sample) = model.latest.as_mut() else {
            return;
        };
        let Some(Ok(claude)) = sample.feeds.get_mut(&Provider::Claude) else {
            return;
        };
        claude.captured_at = now - chrono::Duration::seconds(180);
        assert_eq!(model.render().health, Health::Ok);
        assert!(matches!(model.click(Button::Right), Reaction::Publish(_)));
        assert_eq!(model.render().health, Health::Error);
    }

    #[tokio::test]
    async fn one_stalled_source_cannot_suppress_its_peers() {
        let fast = sever(Duration::from_millis(5), async {
            Ok::<_, ProbeError>("alive")
        });
        let stalled = sever(
            Duration::from_millis(5),
            future::pending::<Result<&str, ProbeError>>(),
        );
        let (fast, stalled) = tokio::join!(fast, stalled);
        assert_eq!(fast.ok(), Some("alive"));
        assert!(matches!(
            stalled,
            Err(ProbeError::Transport(TransportError::Timeout))
        ));
    }
}
