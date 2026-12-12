use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use futures_util::future::join_all;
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
    units::{Cycle, FiniteCycle, Gauge, MouseOrbit, ProbeError, Reaction, RestorableCycle, sever},
};

const SOURCE_TIMEOUT: Duration = Duration::from_secs(8);
const CODEX_TIMEOUT: Duration = Duration::from_secs(6);
const OPENROUTER_CREDITS_ENDPOINT: &str = "https://openrouter.ai/api/v1/credits";
const RESPONSE_LIMIT: usize = 1 << 20;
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
    cadence: Duration,
    readings: Vec<(Provider, Instant, Feed)>,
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
    fades_at: Option<Instant>,
    polls: HashMap<Provider, Poll>,
}

persist!(Model.modes, orbit);

#[derive(Debug, Clone)]
pub struct Request {
    codex_binary: PathBuf,
    cadence: Duration,
    /// Declared sources whose cooldowns have elapsed.
    due: Vec<Source>,
}

#[derive(Debug)]
struct Poll {
    next: Instant,
    failures: u8,
    snapshot: Option<Snapshot>,
}

impl Poll {
    fn new(now: Instant) -> Self {
        Self {
            next: now,
            failures: 0,
            snapshot: None,
        }
    }

    fn record(&mut self, feed: Feed, completed: Instant, cadence: Duration) {
        match feed {
            Ok(snapshot) => {
                let delay = match snapshot.refresh {
                    Refresh::Cadence => cadence,
                    Refresh::Deferred(delay) => cadence.max(delay),
                    Refresh::Retry(delay) => RETRY_FIRST.max(delay),
                };
                self.failures = 0;
                self.snapshot = Some(snapshot);
                self.defer(completed, delay);
            }
            Err(error) => self.fail(&error, completed),
        }
    }

    fn fail(&mut self, error: &ProbeError, completed: Instant) {
        self.failures = self.failures.saturating_add(1).min(7);
        let mut retry = (RETRY_FIRST * (1 << (self.failures - 1))).min(RETRY_MAX);
        if let ProbeError::Transport(TransportError::RateLimited(delay)) = error {
            // Server-directed cooldowns outrank the client's exponential cap.
            retry = retry.max(*delay);
        }
        self.defer(completed, retry);
    }

    fn defer(&mut self, completed: Instant, delay: Duration) {
        self.next = completed
            .checked_add(delay)
            .unwrap_or_else(|| completed + RETRY_MAX);
    }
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

    fn snapshot(self, reads: Vec<Read>, now: Timestamp) -> Feed {
        let windows = self.windows();
        let mut limits = Vec::with_capacity(reads.len() * windows.len());
        let (mut captured_at, mut refresh_after, mut outage) = (None, None, None);
        let mut failed = false;
        for read in reads {
            let (account, captured) = match read.and_then(QuotaAccount::with_capture) {
                Ok(pair) => pair,
                Err((selector, error)) => {
                    tracing::warn!(provider = %self.provider(), %error, "quota account unreadable");
                    failed = true;
                    outage = outage.or(Some(error));
                    limits.extend(windows.iter().map(|&window| Limit {
                        account: Some(selector.clone()),
                        model: None,
                        window: Some(window),
                        remaining: Quantity::Unavailable,
                        resets_at: None,
                    }));
                    continue;
                }
            };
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
            let scoped = account.seven_day_models.iter().map(|scoped| {
                (
                    Some(scoped.model.to_lowercase()),
                    Window::Week,
                    Some(&scoped.window),
                )
            });
            for (model, window, usage) in fixed.chain(scoped) {
                // A known account without this window has no such limit.
                if captured.is_some() && usage.is_none() {
                    continue;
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
            fades_at: None,
            polls: HashMap::new(),
        })
    }

    fn request(&self, cadence: Duration) -> Request {
        let now = Instant::now();
        Request {
            codex_binary: self.codex_binary.clone(),
            cadence,
            due: self
                .modes
                .right()
                .0
                .points()
                .iter()
                .filter(|source| {
                    self.polls
                        .get(&source.provider())
                        .is_none_or(|poll| poll.next <= now)
                })
                .cloned()
                .collect(),
        }
    }

    async fn probe(request: Request, io: &ProbeIo) -> Result<Sample, ProbeError> {
        let deadline = Instant::now() + SOURCE_TIMEOUT;
        let binary = &request.codex_binary;
        let readings = join_all(request.due.iter().map(|source| async move {
            let provider = source.provider();
            let feed = sever(deadline, source.read(binary, io)).await;
            if let Err(error) = &feed {
                tracing::warn!(%provider, %error, "quota source failed");
            }
            // Slow peers must not postpone a fast source's next eligible poll.
            (provider, Instant::now(), feed)
        }))
        .await;
        Ok(Sample {
            cadence: request.cadence,
            readings,
        })
    }

    fn apply(&mut self, reply: Result<Sample, ProbeError>) -> View {
        match reply {
            Ok(sample) => {
                for (provider, completed, feed) in sample.readings {
                    self.polls
                        .entry(provider)
                        .or_insert_with(|| Poll::new(completed))
                        .record(feed, completed, sample.cadence);
                }
            }
            Err(error) => {
                // A unit timeout must neither spin nor shorten a suppressed source's cooldown.
                let now = Instant::now();
                for source in self.modes.right().0.points() {
                    let poll = self
                        .polls
                        .entry(source.provider())
                        .or_insert_with(|| Poll::new(now));
                    if poll.next <= now {
                        poll.fail(&error, now);
                    }
                }
            }
        }
        self.render()
    }

    fn click(&mut self, button: Button) -> Reaction {
        match button {
            Button::Middle => Reaction::Poll,
            _ if self.modes.act(button) => Reaction::Publish(self.render()),
            _ => Reaction::Inert,
        }
    }

    fn poll_at(&self, _epoch: Instant, now: Instant, _cadence: Duration) -> Instant {
        self.polls
            .values()
            .map(|poll| poll.next)
            .min()
            .unwrap_or(now)
    }

    fn expires_at(&self) -> Option<Instant> {
        self.fades_at
    }

    fn expire(&mut self, _now: Instant) -> Reaction {
        Reaction::Publish(self.render())
    }
}

impl Model {
    fn render(&mut self) -> View {
        self.fades_at = None;
        if self.polls.is_empty() {
            return View::loading(&self.label);
        }
        let provider = self.modes.right().selected();
        let prefix = Markup::text(format!("{} ", self.label))
            + Markup::text(provider.sigil()).fg(GREY)
            + Markup::text(" ");
        let Some(snapshot) = self
            .polls
            .get(&provider)
            .and_then(|poll| poll.snapshot.as_ref())
        else {
            return View::new(
                prefix + Markup::bracketed(Markup::text("unavailable").fg(VIOLET)),
                Health::Error,
            );
        };
        // A server cooldown may outlast both freshness thresholds. Only the border
        // changes at these deadlines; no new probe is due.
        let age = Duration::try_from(Timestamp::now().duration_since(snapshot.captured_at))
            .unwrap_or(Duration::ZERO);
        let health = snapshot.health();
        let health = if age >= self.error_after || health == Health::Error {
            Health::Error
        } else if age >= self.stale_after || health == Health::Degraded {
            self.fades_at = Instant::now().checked_add(self.error_after.saturating_sub(age));
            Health::Degraded
        } else {
            self.fades_at = Instant::now().checked_add(self.stale_after.saturating_sub(age));
            Health::Ok
        };
        View::new(
            prefix + render_snapshot(snapshot, *self.modes.left()),
            health,
        )
    }
}

impl Snapshot {
    fn health(&self) -> Health {
        let failed = self
            .limits
            .iter()
            .filter(|limit| matches!(limit.remaining, Quantity::Unavailable))
            .count();
        if failed > 0 && failed == self.limits.len() {
            Health::Error
        } else if failed > 0 || matches!(self.refresh, Refresh::Retry(_)) {
            Health::Degraded
        } else {
            Health::Ok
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
            // Drain every pipe concurrently. Waiting for a slow first selector can
            // otherwise fill a later child's pipe until the shared deadline.
            join_all(selectors.iter().map(|selector| {
                let name = selector.as_str();
                let child = spawn_quota(binary, subscription, Some(name));
                async move {
                    read_selector(child, deadline)
                        .await
                        .map_err(|error| (name.to_owned(), error))
                }
            }))
            .await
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
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| ProbeError::Unit(format!("cannot start Codex quota: {error}")))
}

async fn collect_quota(
    mut child: Child,
    deadline: Instant,
) -> Result<Vec<QuotaAccount>, ProbeError> {
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ProbeError::Unit("Codex quota output is unavailable".to_owned()))?;
    sever(deadline, async {
        let mut output = Vec::new();
        stdout
            .take(RESPONSE_LIMIT as u64 + 1)
            .read_to_end(&mut output)
            .await
            .map_err(TransportError::from)?;
        if output.len() > RESPONSE_LIMIT {
            return Err(ProbeError::Unit(
                "Codex quota response exceeds size limit".to_owned(),
            ));
        }
        let status = child.wait().await.map_err(TransportError::from)?;
        if !status.success() {
            return Err(ProbeError::Unit(format!("Codex quota failed ({status})")));
        }
        serde_json::from_slice::<QuotaEnvelope>(&output)
            .map(|envelope| envelope.accounts)
            .map_err(|error| {
                ProbeError::Unit(format!(
                    "invalid subscription quota response at {}:{}",
                    error.line(),
                    error.column()
                ))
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
    let token = std::str::from_utf8(&raw)
        .map_err(|_| ProbeError::Unit("OpenRouter token is not UTF-8".to_owned()))?
        .trim();
    if token.is_empty() {
        return Err(ProbeError::Unit("OpenRouter token is empty".to_owned()));
    }
    let url = Url::parse(OPENROUTER_CREDITS_ENDPOINT)
        .map_err(|error| ProbeError::Unit(format!("invalid OpenRouter endpoint: {error}")))?;
    let body = io.get_bearer(url, token).await?;
    let envelope = serde_json::from_slice::<OpenRouterEnvelope>(&body).map_err(|error| {
        ProbeError::Unit(format!(
            "invalid OpenRouter response at {}:{}",
            error.line(),
            error.column()
        ))
    })?;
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
type Read<T = QuotaAccount> = Result<T, (String, ProbeError)>;

impl QuotaAccount {
    /// Reject a malformed capture with its account, not with the whole subscription.
    fn with_capture(self) -> Read<(Self, Option<Timestamp>)> {
        let captured = self
            .captured_at
            .and_then(|epoch| Timestamp::from_second(epoch).ok());
        if captured.is_none()
            && (self.captured_at.is_some()
                || self.five_hour.is_some()
                || self.seven_day.is_some()
                || !self.seven_day_models.is_empty())
        {
            return Err((
                self.label().to_owned(),
                ProbeError::Unit("invalid quota capture timestamp".to_owned()),
            ));
        }
        Ok((self, captured))
    }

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
    use std::time::Duration;

    use jiff::{SignedDuration, Timestamp};
    use tokio::time::Instant;

    use super::{
        Config, Facet, Feed, Limit, Model, OpenRouterEnvelope, Provider, Quantity, QuotaEnvelope,
        Read, Refresh, Sample, Snapshot, Subscription, Window,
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

    fn sample(feeds: impl IntoIterator<Item = (Provider, Feed)>) -> Sample {
        Sample {
            cadence: Model::CADENCE,
            readings: feeds
                .into_iter()
                .map(|(provider, feed)| (provider, Instant::now(), feed))
                .collect(),
        }
    }

    #[test]
    fn server_cooldowns_survive_unit_failure_and_success_resets_backoff() -> anyhow::Result<()> {
        let mut model = model(EVERY_PROVIDER)?;
        let start = Instant::now();
        let cooldown = Duration::from_mins(15);
        // Distinct completion instants matter: a slow peer cannot push out a retry.
        let delayed = start + Duration::from_secs(5);
        model.apply(Ok(Sample {
            cadence: Model::CADENCE,
            readings: vec![
                (
                    Provider::OpenAI,
                    start,
                    Err(ProbeError::Transport(TransportError::Timeout)),
                ),
                (
                    Provider::OpenRouter,
                    delayed,
                    Err(ProbeError::Transport(TransportError::RateLimited(cooldown))),
                ),
            ],
        }));
        model.apply(Err(ProbeError::Transport(TransportError::Timeout)));
        assert_eq!(model.polls[&Provider::OpenRouter].next, delayed + cooldown);
        let mut poll = model
            .polls
            .remove(&Provider::OpenAI)
            .ok_or_else(|| anyhow::anyhow!("missing OpenAI poll"))?;
        let timeout = ProbeError::Transport(TransportError::Timeout);
        let mut now = start;
        for seconds in [10, 20, 40, 80, 160, 320, 600, 600] {
            assert_eq!(poll.next - now, Duration::from_secs(seconds));
            now = poll.next;
            poll.fail(&timeout, now);
        }
        poll.record(
            Ok(Snapshot {
                captured_at: Timestamp::now(),
                limits: Vec::new(),
                refresh: Refresh::Cadence,
            }),
            now,
            Model::CADENCE,
        );
        assert_eq!(poll.next - now, Model::CADENCE);
        now = poll.next;
        poll.fail(&timeout, now);
        assert_eq!(poll.next - now, Duration::from_secs(10));
        Ok(())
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
        let rows = || -> anyhow::Result<Vec<Read>> {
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
            "gone".to_owned(),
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
                .snapshot(
                    vec![Err(("gone".to_owned(), ProbeError::Unit(String::new())))],
                    now
                )
                .is_err()
        );
        let mut model = model("anthropic = {}")?;
        let completed = Instant::now();
        let view = model.apply(Ok(Sample {
            cadence: Model::CADENCE,
            readings: vec![(Provider::Anthropic, completed, Ok(snapshot))],
        }));
        assert_eq!(
            model.poll_at(completed, completed, Model::CADENCE) - completed,
            Duration::from_secs(20)
        );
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
        model.apply(Ok(sample([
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
        ])));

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
        model.apply(Ok(sample([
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
        ])));
        assert!(model.render().body.to_string().contains("5h"));
        assert!(matches!(model.click(Button::Middle), Reaction::Poll));
        // A repaint or explicit refresh must neither re-age old data nor evade a 429.
        assert_eq!(model.request(Duration::from_secs(60)).due, []);
        let cooldown = model.polls[&Provider::Anthropic].next;
        model.apply(Ok(sample([])));
        let retained = &model.polls[&Provider::Anthropic];
        assert_eq!(retained.next, cooldown);
        assert_eq!(
            retained
                .snapshot
                .as_ref()
                .map(|snapshot| snapshot.captured_at),
            Some(now)
        );
        Ok(())
    }

    #[test]
    fn border_and_expiry_belong_only_to_the_selected_provider() -> anyhow::Result<()> {
        let mut model = model(EVERY_PROVIDER)?;
        let now = Timestamp::now();
        let captured = |seconds| {
            Ok(Snapshot {
                captured_at: now - SignedDuration::from_secs(seconds),
                refresh: Refresh::Deferred(Duration::from_mins(15)),
                limits: Vec::new(),
            })
        };
        let view = model.apply(Ok(sample([
            (Provider::Anthropic, captured(90)),
            (
                Provider::OpenAI,
                Err(ProbeError::Unit("severed".to_owned())),
            ),
            (Provider::OpenRouter, captured(0)),
        ])));
        assert_eq!(view.health, Health::Degraded);
        assert!(model.expires_at().is_some());
        assert!(matches!(model.click(Button::Right), Reaction::Publish(_)));
        assert_eq!(model.render().health, Health::Error);
        assert!(model.expires_at().is_none());
        assert!(matches!(model.click(Button::Right), Reaction::Publish(_)));
        let view = model.apply(Ok(sample([(Provider::Anthropic, captured(180))])));
        assert_eq!(view.health, Health::Ok);
        assert!(model.expires_at().is_some());
        assert!(matches!(model.click(Button::Right), Reaction::Publish(_)));
        assert_eq!(model.render().health, Health::Error);
        assert!(model.expires_at().is_none());
        Ok(())
    }
}
