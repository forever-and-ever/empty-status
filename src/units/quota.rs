use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use jiff::{Timestamp, tz::TimeZone};
use reqwest::Url;
use serde::Deserialize;
use serde_inline_default::serde_inline_default;
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
    time::Instant,
};

use crate::{
    core::{Button, Health, View},
    display::color_by_percent_remaining,
    probe_io::{ProbeIo, TransportError},
    render::{
        color::{GREY, VIOLET},
        markup::Markup,
    },
    units::{
        Cycle, FiniteCycle, Gauge, MouseOrbit, ProbeError, Reaction, RestorableCycle, sever,
    },
};

const SOURCE_TIMEOUT: Duration = Duration::from_secs(8);
const CODEX_TIMEOUT: Duration = Duration::from_secs(6);
const OPENROUTER_CREDITS_ENDPOINT: &str = "https://openrouter.ai/api/v1/credits";
const TOKEN_LIMIT: usize = 16 * 1024;
const RESPONSE_LIMIT: usize = 1 << 20;
const DIAGNOSTIC_LIMIT: u64 = 4 * 1024;
const RETRY_FIRST: Duration = Duration::from_secs(10);
const RETRY_MAX: Duration = Duration::from_secs(600);

cycle!(
    enum Facet {
        Remaining,
        Resets,
    }
);

/// Every provider table present joins the right-click cycle.
#[serde_inline_default]
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde_inline_default("quota".to_owned())]
    label: String,
    #[serde_inline_default(PathBuf::from("codex"))]
    codex_binary: PathBuf,
    #[serde_inline_default(1800.0)]
    stale_after_sec: f64,
    #[serde_inline_default(86400.0)]
    error_after_sec: f64,
    anthropic: Option<Accounts>,
    openai: Option<Accounts>,
    openrouter: Option<TokenFile>,
}

/// Saved Codex accounts a subscription shows, in display order.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "AccountsTable")]
enum Accounts {
    Every,
    /// Codex selectors, each a saved nickname, email or account ID.
    Named(Box<[String]>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountsTable {
    accounts: Option<Vec<String>>,
}

/// The absolute path of a management key: the bar's working directory is arbitrary.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "OpenRouterTable")]
struct TokenFile(PathBuf);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenRouterTable {
    token_file: PathBuf,
}

/// Who meters a quota; right click cycles the declared ones in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Provider {
    Anthropic,
    OpenAI,
    OpenRouter,
}

/// A provider whose saved accounts Codex owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subscription {
    Anthropic,
    OpenAI,
}

/// A declared provider and what its read requires.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    Subscription(Subscription, Accounts),
    OpenRouter(TokenFile),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Sources(FiniteCycle<Source>);

#[derive(Debug)]
pub struct Sample {
    feeds: HashMap<Provider, Feed>,
}

type Feed = Result<Snapshot, ProbeError>;

#[derive(Debug)]
struct Snapshot {
    captured_at: Timestamp,
    limits: Vec<Limit>,
    refresh: Refresh,
}

/// When a source may next be read.
#[derive(Debug, Clone, Copy)]
enum Refresh {
    Cadence,
    /// No earlier than the cadence or the shared cache's next refresh.
    Deferred(Duration),
    /// After a failure, once the server's or the client's delay has passed.
    Retry(Duration),
}

#[derive(Debug)]
struct Limit {
    account: Option<String>,
    /// The one model a limit confines, as the provider labels it; usage also counts against
    /// the unscoped limit of the same window.
    model: Option<String>,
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
    label: String,
    modes: MouseOrbit<Facet, Sources>,
    stale_after: Duration,
    error_after: Duration,
    latest: Option<Sample>,
    polls: HashMap<Provider, Poll>,
}

persist!(Model.modes, orbit);

#[derive(Debug, Clone)]
pub struct Request {
    codex_binary: PathBuf,
    /// Declared sources whose cooldowns have elapsed.
    due: Vec<Source>,
}

#[derive(Debug)]
struct Poll {
    completed: Instant,
    failures: u8,
    refresh: Refresh,
}

impl Poll {
    fn new(completed: Instant) -> Self {
        Self {
            completed,
            failures: 0,
            refresh: Refresh::Cadence,
        }
    }

    fn record(&mut self, feed: &Feed, now: Instant) {
        self.completed = now;
        if let Ok(snapshot) = feed
            && !matches!(snapshot.refresh, Refresh::Cadence)
        {
            // The shared credential owner schedules its accounts independently.
            self.failures = 0;
            self.refresh = snapshot.refresh;
            return;
        }
        let failed = match feed {
            Err(_) => true,
            Ok(snapshot) => snapshot
                .limits
                .iter()
                .any(|limit| matches!(limit.remaining, Quantity::Unavailable)),
        };
        if failed {
            self.failures = self.failures.saturating_add(1).min(7);
            let mut retry = (RETRY_FIRST * (1 << (self.failures - 1))).min(RETRY_MAX);
            if let Err(ProbeError::Transport(TransportError::RateLimited(delay))) = feed {
                // Server-directed cooldowns outrank the client's exponential cap.
                retry = retry.max(*delay);
            }
            self.refresh = Refresh::Retry(retry);
        } else {
            self.failures = 0;
            self.refresh = Refresh::Cadence;
        }
    }

    fn due(&self, cadence: Duration) -> Instant {
        let delay = match self.refresh {
            Refresh::Cadence => cadence,
            Refresh::Deferred(delay) => cadence.max(delay),
            Refresh::Retry(delay) => RETRY_FIRST.max(delay),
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

impl TryFrom<AccountsTable> for Accounts {
    type Error = &'static str;

    fn try_from(AccountsTable { accounts }: AccountsTable) -> Result<Self, Self::Error> {
        match accounts {
            None => Ok(Self::Every),
            Some(selectors) if selectors.is_empty() => {
                Err("accounts cannot be empty; omit it to show every saved account")
            }
            Some(selectors) if selectors.iter().any(|selector| selector.trim().is_empty()) => {
                Err("account selectors cannot be blank")
            }
            Some(selectors) => Ok(Self::Named(selectors.into())),
        }
    }
}

impl TryFrom<OpenRouterTable> for TokenFile {
    type Error = &'static str;

    fn try_from(OpenRouterTable { token_file }: OpenRouterTable) -> Result<Self, Self::Error> {
        if token_file.is_absolute() {
            Ok(Self(token_file))
        } else {
            Err("OpenRouter token_file must be an absolute path")
        }
    }
}

impl Sources {
    fn new(sources: impl IntoIterator<Item = Source>) -> Result<Self, &'static str> {
        let mut sources = sources.into_iter();
        let first = sources
            .next()
            .ok_or("declare at least one quota provider: anthropic, openai or openrouter")?;
        Ok(Self(FiniteCycle::new(first, sources)))
    }

    fn selected(&self) -> Provider {
        self.0.focus().provider()
    }
}

impl Cycle for Sources {
    fn advance(&mut self) {
        self.0.advance();
    }
}

impl RestorableCycle for Sources {
    fn point(&self) -> &'static str {
        self.selected().key()
    }

    fn seek(&mut self, point: &str) -> bool {
        self.0.seek(|source| source.provider().key() == point)
    }
}

impl Source {
    const fn provider(&self) -> Provider {
        match self {
            Self::Subscription(subscription, _) => subscription.provider(),
            Self::OpenRouter(_) => Provider::OpenRouter,
        }
    }

    async fn read(&self, codex_binary: &Path, io: &ProbeIo) -> Feed {
        match self {
            Self::Subscription(subscription, accounts) => {
                read_subscription(codex_binary, *subscription, accounts).await
            }
            Self::OpenRouter(TokenFile(token_file)) => read_openrouter(token_file, io).await,
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.key())
    }
}

impl Provider {
    /// Configuration key, posture point and Codex `--provider` value.
    const fn key(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAI => "openai",
            Self::OpenRouter => "openrouter",
        }
    }

    const fn sigil(self) -> &'static str {
        match self {
            Self::Anthropic => "cc",
            Self::OpenAI => "cx",
            Self::OpenRouter => "or",
        }
    }
}

impl Subscription {
    const fn provider(self) -> Provider {
        match self {
            Self::Anthropic => Provider::Anthropic,
            Self::OpenAI => Provider::OpenAI,
        }
    }

    /// Windows the bar shows per account where the provider imposes them.
    const fn windows(self) -> &'static [Window] {
        match self {
            Self::Anthropic => &[Window::FiveHours, Window::Week],
            Self::OpenAI => &[Window::Week],
        }
    }

    fn snapshot(self, reads: Vec<Read<'_>>, now: Timestamp) -> Feed {
        let windows = self.windows();
        let mut limits = Vec::with_capacity(reads.len() * windows.len());
        let (mut captured_at, mut refresh_after, mut outage) = (None, None, None);
        let mut failed = false;
        for read in reads {
            let account = match read {
                Ok(account) => account,
                Err((selector, error)) => {
                    tracing::warn!(provider = %self.provider(), selector, %error, "quota account unreadable");
                    failed = true;
                    outage = outage.or(Some(error));
                    limits.extend(windows.iter().map(|&window| Limit {
                        account: Some(selector.to_owned()),
                        model: None,
                        window: Some(window),
                        remaining: Quantity::Unavailable,
                        resets_at: None,
                    }));
                    continue;
                }
            };
            let captured = account
                .captured_at
                .map(|epoch| {
                    Timestamp::from_second(epoch).map_err(|_| {
                        ProbeError::Unit("invalid subscription quota capture timestamp".to_owned())
                    })
                })
                .transpose()?;
            captured_at = captured_at.into_iter().chain(captured).min();
            refresh_after = refresh_after
                .into_iter()
                .chain([Duration::from_secs(account.retry_after_sec)])
                .min();
            failed |= account.error.is_some();
            let fixed = windows
                .iter()
                .map(|&window| (None, window, account.window(window)));
            // Model-scoped weeks exist only where the provider reports them.
            let scoped = account
                .seven_day_models
                .iter()
                .map(|scoped| (Some(scoped.model.to_lowercase()), Window::Week, Some(&scoped.window)));
            for (model, window, usage) in fixed.chain(scoped) {
                match (captured, usage) {
                    // A successful read without the window: the provider imposes no such limit.
                    (Some(_), None) => continue,
                    (None, Some(_)) => {
                        return Err(ProbeError::Unit(
                            "subscription quota has no capture timestamp".to_owned(),
                        ));
                    }
                    _ => {}
                }
                let remaining = usage
                    .and_then(|usage| percent(usage.remaining_percent))
                    .map_or(Quantity::Unavailable, Quantity::Percent);
                failed |= matches!(remaining, Quantity::Unavailable);
                limits.push(Limit {
                    account: Some(account.label().to_owned()),
                    model,
                    window: Some(window),
                    remaining,
                    resets_at: usage.and_then(|usage| usage.resets_at),
                });
            }
        }
        let refresh = match (refresh_after, outage) {
            // Every read failed, as in a shared-server outage: keep the last snapshot.
            (None, Some(error)) => return Err(error),
            (Some(delay), _) if failed => Refresh::Retry(delay),
            (Some(delay), _) => Refresh::Deferred(delay),
            (None, None) => Refresh::Cadence,
        };
        Ok(Snapshot {
            // A cache read is not a new acquisition of its retained quota.
            captured_at: captured_at.unwrap_or(now),
            limits,
            refresh,
        })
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

impl Gauge for Model {
    type Config = Config;
    type Request = Request;
    type Sample = Sample;

    const TIMEOUT: Duration = Duration::from_secs(10);
    const CADENCE: Duration = Duration::from_mins(1);
    const CADENCE_FLOOR: Duration = Duration::from_secs(10);

    fn new(config: Config) -> Result<Self, String> {
        let Config {
            label,
            codex_binary,
            stale_after_sec,
            error_after_sec,
            anthropic,
            openai,
            openrouter,
        } = config;
        if label.is_empty() {
            return Err("quota label must not be empty".to_owned());
        }
        let stale_after = Duration::try_from_secs_f64(stale_after_sec)
            .map_err(|error| format!("stale_after_sec is not a duration: {error}"))?;
        let error_after = Duration::try_from_secs_f64(error_after_sec)
            .map_err(|error| format!("error_after_sec is not a duration: {error}"))?;
        if error_after <= stale_after {
            return Err(
                "quota ages must be finite and error_after_sec must exceed stale_after_sec"
                    .to_owned(),
            );
        }
        let sources = Sources::new(
            [
                anthropic.map(|accounts| Source::Subscription(Subscription::Anthropic, accounts)),
                openai.map(|accounts| Source::Subscription(Subscription::OpenAI, accounts)),
                openrouter.map(Source::OpenRouter),
            ]
            .into_iter()
            .flatten(),
        )?;
        Ok(Self {
            codex_binary,
            label,
            modes: MouseOrbit::new(Facet::Remaining, sources),
            stale_after,
            error_after,
            latest: None,
            polls: HashMap::new(),
        })
    }

    fn request(&self, cadence: Duration) -> Request {
        let now = Instant::now();
        Request {
            codex_binary: self.codex_binary.clone(),
            due: self
                .modes
                .right()
                .0
                .points()
                .iter()
                .filter(|source| {
                    self.polls
                        .get(&source.provider())
                        .is_none_or(|poll| poll.due(cadence) <= now)
                })
                .cloned()
                .collect(),
        }
    }

    async fn probe(request: Request, io: &ProbeIo) -> Result<Sample, ProbeError> {
        let Request { codex_binary, due } = &request;
        let deadline = Instant::now() + SOURCE_TIMEOUT;
        let read = |provider: Provider| async move {
            let source = due.iter().find(|source| source.provider() == provider)?;
            let feed = sever(deadline, Box::pin(source.read(codex_binary, io))).await;
            if let Err(error) = &feed {
                tracing::warn!(%provider, %error, "quota source failed");
            }
            Some((provider, feed))
        };
        let (anthropic, openai, openrouter) = tokio::join!(
            read(Provider::Anthropic),
            read(Provider::OpenAI),
            read(Provider::OpenRouter)
        );
        Ok(Sample {
            feeds: [anthropic, openai, openrouter]
                .into_iter()
                .flatten()
                .collect(),
        })
    }

    fn apply(&mut self, reply: Result<Sample, ProbeError>) -> View {
        match reply {
            Ok(mut sample) => {
                let now = Instant::now();
                for (provider, feed) in &sample.feeds {
                    self.polls
                        .entry(*provider)
                        .or_insert_with(|| Poll::new(now))
                        .record(feed, now);
                }
                if let Some(previous) = self.latest.take() {
                    for (provider, feed) in previous.feeds {
                        if feed.is_ok() && !sample.feeds.get(&provider).is_some_and(Result::is_ok) {
                            sample.feeds.insert(provider, feed);
                        }
                    }
                }
                self.latest = Some(sample);
                self.render()
            }
            Err(error) => {
                // A failed whole probe must not leave already-due sources spinning.
                let now = Instant::now();
                for source in self.modes.right().0.points() {
                    self.polls
                        .entry(source.provider())
                        .or_insert_with(|| Poll::new(now))
                        .record(&Err(ProbeError::Transport(TransportError::Timeout)), now);
                }
                View::error(&self.label, error)
            }
        }
    }

    fn click(&mut self, button: Button) -> Reaction {
        match button {
            Button::Middle => Reaction::Poll,
            _ if self.modes.act(button) => Reaction::Publish(self.render()),
            _ => Reaction::Inert,
        }
    }

    fn poll_at(&self, _epoch: Instant, now: Instant, cadence: Duration) -> Instant {
        // The earliest source due, never later than one cadence.
        let delay = self
            .modes
            .right()
            .0
            .points()
            .iter()
            .map(|source| {
                self.polls
                    .get(&source.provider())
                    .map_or(Duration::ZERO, |poll| {
                        poll.due(cadence).saturating_duration_since(now)
                    })
            })
            .min()
            .unwrap_or(cadence);
        now + delay
    }
}

impl Model {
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
            if (failed > 0 || matches!(snapshot.refresh, Refresh::Retry(_)))
                && matches!(health, Health::Ok)
            {
                return Health::Degraded;
            }
        }
        health
    }

    fn source_state(&self, sample: &Sample, provider: Provider) -> SourceState {
        let Some(Ok(snapshot)) = sample.feeds.get(&provider) else {
            return SourceState::Missing;
        };
        let age = Duration::try_from(Timestamp::now().duration_since(snapshot.captured_at))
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
    let window = limit.window.map_or_else(Markup::empty, |window| {
        Markup::text(window.label()).fg(GREY) + Markup::text(" ")
    });
    Markup::bracketed(owner(limit) + window + limit.remaining.markup())
}

/// The account and model a limit belongs to, each followed by a space.
fn owner(limit: &Limit) -> Markup {
    [&limit.account, &limit.model]
        .into_iter()
        .flatten()
        .map(|name| Markup::text(format!("{name} ")))
        .fold(Markup::empty(), |owner, name| owner + name)
}

fn render_reset(limit: &Limit) -> Markup {
    let window = limit.window.map_or("", Window::label);
    let reset = limit
        .resets_at
        .and_then(|timestamp| Timestamp::from_second(timestamp).ok())
        .map_or_else(
            || Markup::text("--").fg(VIOLET),
            |at| {
                Markup::text(
                    at.to_zoned_datetime(TimeZone::system())
                        .strftime("%a %m-%d %H:%M")
                        .to_string(),
                )
            },
        );
    Markup::bracketed(owner(limit) + Markup::text(format!("{window}@")).fg(GREY) + reset)
}

async fn read_subscription(binary: &Path, subscription: Subscription, accounts: &Accounts) -> Feed {
    let deadline = Instant::now() + CODEX_TIMEOUT;
    let reads = match accounts {
        Accounts::Every => collect_quota(spawn_quota(binary, subscription, None)?, deadline)
            .await?
            .into_iter()
            .map(Ok)
            .collect(),
        Accounts::Named(selectors) => {
            // Every child starts before the first is awaited, so all share one deadline.
            let children = selectors
                .iter()
                .map(|selector| spawn_quota(binary, subscription, Some(selector.as_str())))
                .collect::<Vec<_>>();
            let mut reads = Vec::with_capacity(children.len());
            for (selector, child) in selectors.iter().zip(children) {
                reads.push(
                    read_selector(child, deadline)
                        .await
                        .map_err(|error| (selector.as_str(), error)),
                );
            }
            reads
        }
    };
    subscription.snapshot(reads, Timestamp::now())
}

/// Starts one `codex quota` read; dropping the child kills it.
fn spawn_quota(
    binary: &Path,
    subscription: Subscription,
    selector: Option<&str>,
) -> Result<Child, ProbeError> {
    let mut command = Command::new(binary);
    command.args(["quota", "--provider", subscription.provider().key()]);
    if let Some(selector) = selector {
        // The `=` form keeps a selector that begins with `-` a value.
        command.arg(format!("--account={selector}"));
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| ProbeError::Unit(format!("cannot start Codex quota: {error}")))
}

async fn collect_quota(
    mut child: Child,
    deadline: Instant,
) -> Result<Vec<QuotaAccount>, ProbeError> {
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(ProbeError::Unit(
            "Codex quota pipes are unavailable".to_owned(),
        ));
    };
    sever(deadline, async {
        let (mut output, mut diagnostic) = (Vec::new(), Vec::new());
        let mut stdout = stdout.take(RESPONSE_LIMIT as u64 + 1);
        let mut stderr = stderr.take(DIAGNOSTIC_LIMIT);
        tokio::try_join!(
            stdout.read_to_end(&mut output),
            stderr.read_to_end(&mut diagnostic)
        )
        .map_err(TransportError::from)?;
        if output.len() > RESPONSE_LIMIT {
            return Err(ProbeError::Unit(
                "Codex quota response exceeds size limit".to_owned(),
            ));
        }
        let status = child.wait().await.map_err(TransportError::from)?;
        if !status.success() {
            let diagnostic = String::from_utf8_lossy(&diagnostic);
            let reason = diagnostic
                .lines()
                .map(str::trim)
                .rfind(|line| !line.is_empty())
                .unwrap_or("no diagnostic");
            return Err(ProbeError::Unit(format!(
                "Codex quota failed ({status}): {reason}"
            )));
        }
        serde_json::from_slice::<QuotaEnvelope>(&output)
            .map(|envelope| envelope.accounts)
            .map_err(|error| {
                ProbeError::Unit(format!("invalid subscription quota response: {error}"))
            })
    })
    .await
}

/// The one account Codex resolves a selector to.
async fn read_selector(
    child: Result<Child, ProbeError>,
    deadline: Instant,
) -> Result<QuotaAccount, ProbeError> {
    let [account] = <[QuotaAccount; 1]>::try_from(collect_quota(child?, deadline).await?).map_err(
        |accounts| {
            ProbeError::Unit(format!(
                "Codex quota resolved one selector to {} accounts",
                accounts.len()
            ))
        },
    )?;
    Ok(account)
}

async fn read_openrouter(token_file: &Path, io: &ProbeIo) -> Feed {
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
    envelope.snapshot(Timestamp::now())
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
    fn snapshot(self, captured_at: Timestamp) -> Feed {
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
            refresh: Refresh::Cadence,
            limits: vec![Limit {
                account: None,
                model: None,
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

#[derive(Debug, Deserialize)]
struct QuotaEnvelope {
    accounts: Vec<QuotaAccount>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaAccount {
    id: String,
    email: Option<String>,
    nickname: Option<String>,
    five_hour: Option<QuotaWindow>,
    seven_day: Option<QuotaWindow>,
    /// Absent from Codex builds that predate model-scoped weeks.
    #[serde(default)]
    seven_day_models: Vec<ModelWindow>,
    captured_at: Option<i64>,
    retry_after_sec: u64,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaWindow {
    remaining_percent: f64,
    resets_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ModelWindow {
    model: String,
    #[serde(flatten)]
    window: QuotaWindow,
}

/// A listed account: Codex's row, or the selector Codex could not read.
type Read<'a> = Result<QuotaAccount, (&'a str, ProbeError)>;

impl QuotaAccount {
    /// Codex's name for the account.
    fn label(&self) -> &str {
        self.nickname
            .as_deref()
            .or(self.email.as_deref())
            .unwrap_or(&self.id)
    }

    const fn window(&self, window: Window) -> Option<&QuotaWindow> {
        match window {
            Window::FiveHours => self.five_hour.as_ref(),
            Window::Week => self.seven_day.as_ref(),
        }
    }
}

fn percent(value: f64) -> Option<u8> {
    value
        .is_finite()
        .then(|| value.round().clamp(0.0, 100.0) as u8)
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, future, time::Duration};

    use jiff::{SignedDuration, Timestamp};
    use tokio::time::Instant;

    use super::{
        Config, Facet, Limit, Model, OpenRouterEnvelope, Poll, Provider, Quantity, QuotaEnvelope,
        Read, Refresh, Sample, Snapshot, Subscription, Window, sever,
    };
    use crate::{
        core::{Button, Health},
        probe_io::TransportError,
        units::{Gauge, ProbeError, Reaction},
    };

    const EVERY_PROVIDER: &str = r#"
        stale_after_sec = 60
        error_after_sec = 120
        anthropic = {}
        openai = {}
        openrouter = { token_file = "/run/secrets/openrouter" }
    "#;

    fn model(config: &str) -> anyhow::Result<Model> {
        Model::new(toml::from_str(config)?).map_err(anyhow::Error::msg)
    }

    #[test]
    fn provider_retries_back_off_independently_and_recover() {
        let now = Instant::now();
        let mut failed = Poll::new(now);
        let healthy = Poll::new(now);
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
                captured_at: Timestamp::now(),
                limits: Vec::new(),
                refresh: Refresh::Cadence,
            }),
            now,
        );
        assert_eq!(failed.due(cadence) - now, cadence);
        // A CLI may exit zero yet return unavailable accounts: this is still failure.
        failed.record(
            &Ok(Snapshot {
                captured_at: Timestamp::now(),
                refresh: Refresh::Cadence,
                limits: vec![Limit {
                    account: None,
                    model: None,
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
    fn openrouter_secrets_must_be_absolute() {
        assert!(toml::from_str::<Config>(r#"openrouter = { token_file = "token" }"#).is_err());
    }

    #[test]
    fn parses_openrouter_dollars_without_fabricating_a_window() -> anyhow::Result<()> {
        let snapshot = serde_json::from_str::<OpenRouterEnvelope>(
            r#"{"data":{"total_credits":100.5,"total_usage":25.75}}"#,
        )?
        .snapshot(Timestamp::now())?;
        assert!(snapshot.limits[0].window.is_none());
        assert!(matches!(
            snapshot.limits[0].remaining,
            Quantity::Dollars {
                remaining: 74.75,
                capacity: 100.5,
            }
        ));
        Ok(())
    }

    #[test]
    fn subscription_accounts_preserve_cached_age_and_independent_retries() -> anyhow::Result<()> {
        let now = Timestamp::now();
        let cached_at = now.as_second() - 90;
        let rows = || -> anyhow::Result<Vec<Read<'static>>> {
            let envelope: QuotaEnvelope = serde_json::from_value(serde_json::json!({"accounts": [
                {
                    "id": "a", "email": "a@example.com", "nickname": "main",
                    "fiveHour": {"remainingPercent": 0, "resetsAt": now.as_second() + 60},
                    "sevenDay": {"remainingPercent": 62, "resetsAt": null},
                    "sevenDayModels": [
                        {"model": "Fable", "remainingPercent": 12, "resetsAt": null}
                    ],
                    "capturedAt": cached_at, "retryAfterSec": 900, "error": "HTTP 429"
                },
                {
                    "id": "b", "email": "b@example.com", "nickname": null,
                    "fiveHour": null,
                    "sevenDay": {"remainingPercent": 73, "resetsAt": null},
                    "capturedAt": now.as_second(), "retryAfterSec": 20, "error": null
                }
            ]}))?;
            Ok(envelope.accounts.into_iter().map(Ok).collect())
        };
        let weekly = Subscription::OpenAI
            .snapshot(rows()?, now)
            .map_err(anyhow::Error::msg)?;
        assert!(
            weekly
                .limits
                .iter()
                .all(|limit| matches!(limit.window, Some(Window::Week)))
        );
        assert_eq!(weekly.limits.len(), 3);
        let mut reads = rows()?;
        reads.push(Err((
            "gone",
            ProbeError::Unit("no such account".to_owned()),
        )));
        let snapshot = Subscription::Anthropic
            .snapshot(reads, now)
            .map_err(anyhow::Error::msg)?;
        // A hot cache read must neither re-age failed data nor inherit its longest cooldown.
        assert_eq!(snapshot.captured_at.as_second(), cached_at);
        assert!(snapshot.limits[0].resets_at.is_some());
        // A successful read without a 5-hour window imposes no 5-hour limit; a model-scoped
        // week follows its account's windows. Codex names each account; a selector it cannot
        // resolve names itself and shows only the fixed windows.
        assert_eq!(
            snapshot
                .limits
                .iter()
                .map(|limit| {
                    let percent = match limit.remaining {
                        Quantity::Percent(percent) => Some(percent),
                        _ => None,
                    };
                    (
                        limit.account.as_deref(),
                        limit.model.as_deref(),
                        limit.window.map(Window::label),
                        percent,
                    )
                })
                .collect::<Vec<_>>(),
            [
                (Some("main"), None, Some("5h"), Some(0)),
                (Some("main"), None, Some("1w"), Some(62)),
                (Some("main"), Some("fable"), Some("1w"), Some(12)),
                (Some("b@example.com"), None, Some("1w"), Some(73)),
                (Some("gone"), None, Some("5h"), None),
                (Some("gone"), None, Some("1w"), None),
            ]
        );
        // Every read failing means the shared server is out; the last snapshot must survive.
        assert!(
            Subscription::OpenAI
                .snapshot(vec![Err(("gone", ProbeError::Unit(String::new())))], now)
                .is_err()
        );
        let feed = Ok(snapshot);
        let completed = Instant::now();
        let mut poll = Poll::new(completed);
        for _ in 0..8 {
            poll.record(&feed, completed);
            assert_eq!(
                poll.due(Duration::from_secs(60)) - completed,
                Duration::from_secs(20)
            );
        }
        let mut model = model("anthropic = {}")?;
        let view = model.apply(Ok(Sample {
            feeds: HashMap::from([(Provider::Anthropic, feed)]),
        }));
        assert_eq!(view.health, Health::Degraded);
        let rendered = view.body.to_string();
        assert!(
            rendered.contains("main ")
                && rendered.contains("gone ")
                && rendered.contains("unavailable")
        );
        Ok(())
    }

    #[test]
    fn provider_and_facet_generators_traverse_the_product() -> anyhow::Result<()> {
        let mut model = model(EVERY_PROVIDER)?;
        let now = Timestamp::now();
        let percent_limit = |window| Limit {
            account: None,
            model: None,
            window: Some(window),
            remaining: Quantity::Percent(50),
            resets_at: Some(now.as_second() + 60),
        };
        model.latest = Some(Sample {
            feeds: HashMap::from([
                (
                    Provider::Anthropic,
                    Ok(Snapshot {
                        captured_at: now,
                        refresh: Refresh::Cadence,
                        limits: vec![
                            percent_limit(Window::FiveHours),
                            percent_limit(Window::Week),
                        ],
                    }),
                ),
                (
                    Provider::OpenAI,
                    Ok(Snapshot {
                        captured_at: now,
                        refresh: Refresh::Cadence,
                        limits: vec![percent_limit(Window::Week)],
                    }),
                ),
                (
                    Provider::OpenRouter,
                    Ok(Snapshot {
                        captured_at: now,
                        refresh: Refresh::Cadence,
                        limits: vec![Limit {
                            account: None,
                            model: None,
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
        model.apply(Ok(Sample {
            feeds: HashMap::from([
                (
                    Provider::Anthropic,
                    Err(ProbeError::Transport(TransportError::RateLimited(
                        Duration::from_secs(300),
                    ))),
                ),
                (
                    Provider::OpenAI,
                    Err(ProbeError::Unit("severed".to_owned())),
                ),
                (
                    Provider::OpenRouter,
                    Err(ProbeError::Unit("severed".to_owned())),
                ),
            ]),
        }));
        assert!(model.render().body.to_string().contains("5h"));
        assert!(matches!(model.click(Button::Middle), Reaction::Poll));
        // A repaint or explicit refresh must neither re-age old data nor evade a 429.
        assert_eq!(model.request(Duration::from_secs(60)).due, []);
        assert!(
            model.polls[&Provider::Anthropic]
                .due(Duration::from_secs(60))
                .duration_since(Instant::now())
                > Duration::from_secs(299)
        );
        model.apply(Ok(Sample {
            feeds: HashMap::new(),
        }));
        let Some(Ok(snapshot)) = model
            .latest
            .as_ref()
            .and_then(|sample| sample.feeds.get(&Provider::Anthropic))
        else {
            anyhow::bail!("last successful sample must survive suppression")
        };
        assert_eq!(snapshot.captured_at, now);
        Ok(())
    }

    #[test]
    fn border_health_belongs_only_to_the_selected_provider() -> anyhow::Result<()> {
        let mut model = model(EVERY_PROVIDER)?;
        let now = Timestamp::now();
        model.latest = Some(Sample {
            feeds: HashMap::from([
                (
                    Provider::Anthropic,
                    Ok(Snapshot {
                        captured_at: now - SignedDuration::from_secs(90),
                        refresh: Refresh::Cadence,
                        limits: Vec::new(),
                    }),
                ),
                (
                    Provider::OpenAI,
                    Err(ProbeError::Unit("severed".to_owned())),
                ),
                (
                    Provider::OpenRouter,
                    Ok(Snapshot {
                        captured_at: now,
                        refresh: Refresh::Cadence,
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

        let Some(Ok(anthropic)) = model
            .latest
            .as_mut()
            .and_then(|sample| sample.feeds.get_mut(&Provider::Anthropic))
        else {
            anyhow::bail!("the seeded sample must remain")
        };
        anthropic.captured_at = now - SignedDuration::from_secs(180);
        assert_eq!(model.render().health, Health::Ok);
        assert!(matches!(model.click(Button::Right), Reaction::Publish(_)));
        assert_eq!(model.render().health, Health::Error);
        Ok(())
    }

    #[tokio::test]
    async fn one_stalled_source_cannot_suppress_its_peers() {
        let deadline = Instant::now() + Duration::from_millis(5);
        let fast = sever(deadline, async { Ok::<_, ProbeError>("alive") });
        let stalled = sever(deadline, future::pending::<Result<&str, ProbeError>>());
        let (fast, stalled) = tokio::join!(fast, stalled);
        assert_eq!(fast.ok(), Some("alive"));
        assert!(matches!(
            stalled,
            Err(ProbeError::Transport(TransportError::Timeout))
        ));
    }
}
