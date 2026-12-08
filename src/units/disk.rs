use std::{
    str,
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_inline_default::serde_inline_default;

use crate::{
    core::{Button, View},
    probe_io::ProbeIo,
    render::{
        color::{BLUE, ORANGE},
        markup::Markup,
    },
    units::{Gauge, ProbeError, Reaction, positive_duration},
    util::{Ema, rate},
};

const BLOCK_ROOT: &str = "/sys/class/block";
const BARS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

#[derive(Debug, Clone)]
enum Selector {
    Name(String),
    PartLabel(String),
    PartUuid(String),
}

#[serde_inline_default]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    disk: Option<String>,
    #[serde(default)]
    partlabel: Option<String>,
    #[serde(default)]
    partuuid: Option<String>,
    #[serde_inline_default(0.5)]
    smoothing_sec: f64,
    #[serde_inline_default(3e8)]
    write_peak_ref: f64,
    #[serde_inline_default(1.5e9)]
    read_peak_ref: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "RawConfig")]
pub struct Config {
    selector: Selector,
    smoothing_sec: f64,
    write_peak_ref: f64,
    read_peak_ref: f64,
}

#[derive(Debug)]
pub struct Model {
    selector: Selector,
    resolved: Option<String>,
    label: String,
    read_peak: f64,
    write_peak: f64,
    previous: Option<Counters>,
    read_rate: Ema,
    write_rate: Ema,
}

persist!(Model);

#[derive(Debug)]
pub struct Request {
    selector: Selector,
    resolved: Option<String>,
}

#[derive(Debug)]
pub struct Sample {
    resolved: String,
    rediscovered: bool,
    captured_at: Instant,
    read_bytes: u64,
    written_bytes: u64,
}

#[derive(Debug, Clone, Copy)]
struct Counters {
    captured_at: Instant,
    read_bytes: u64,
    written_bytes: u64,
}

impl TryFrom<RawConfig> for Config {
    type Error = &'static str;

    fn try_from(raw: RawConfig) -> Result<Self, Self::Error> {
        let selector = match (raw.disk, raw.partlabel, raw.partuuid) {
            (Some(value), None, None) => Selector::Name(value),
            (None, Some(value), None) => Selector::PartLabel(value),
            (None, None, Some(value)) => Selector::PartUuid(value),
            (None, None, None) => return Err("set exactly one of disk, partlabel, or partuuid"),
            _ => return Err("disk selectors are mutually exclusive"),
        };
        Ok(Self {
            selector,
            smoothing_sec: raw.smoothing_sec,
            write_peak_ref: raw.write_peak_ref,
            read_peak_ref: raw.read_peak_ref,
        })
    }
}

impl Gauge for Model {
    type Config = Config;
    type Request = Request;
    type Sample = Sample;

    const TIMEOUT: Duration = Duration::from_secs(3);
    const CADENCE: Duration = Duration::from_millis(333);

    fn new(config: Config) -> Result<Self, String> {
        let label = config.selector.value().to_owned();
        if label.is_empty() || label.contains('/') {
            return Err("disk selector must be one nonempty path component".to_owned());
        }
        let smoothing = positive_duration("smoothing_sec", config.smoothing_sec)?;
        for (name, value) in [
            ("write_peak_ref", config.write_peak_ref),
            ("read_peak_ref", config.read_peak_ref),
        ] {
            if !value.is_finite() || value <= 1.0 {
                return Err(format!("{name} must be finite and greater than one"));
            }
        }
        Ok(Self {
            selector: config.selector,
            resolved: None,
            label,
            read_peak: config.read_peak_ref,
            write_peak: config.write_peak_ref,
            previous: None,
            read_rate: Ema::new(smoothing),
            write_rate: Ema::new(smoothing),
        })
    }

    fn request(&self, _cadence: Duration) -> Request {
        Request {
            selector: self.selector.clone(),
            resolved: self.resolved.clone(),
        }
    }

    async fn probe(request: Request, io: &ProbeIo) -> Result<Sample, ProbeError> {
        if let Some(name) = request.resolved
            && let Ok(sample) = read_stat(name, false, io).await
        {
            return Ok(sample);
        }
        let name = resolve_name(&request.selector, io).await?;
        read_stat(name, true, io).await
    }

    fn apply(&mut self, reply: Result<Sample, ProbeError>) -> View {
        let sample = match reply {
            Ok(sample) => sample,
            Err(error) => {
                self.resolved = None;
                self.previous = None;
                self.read_rate.reset();
                self.write_rate.reset();
                return View::error(&format!("disk {}", self.label), error);
            }
        };
        if sample.rediscovered || self.resolved.as_ref() != Some(&sample.resolved) {
            self.previous = None;
            self.read_rate.reset();
            self.write_rate.reset();
        }
        self.resolved = Some(sample.resolved);
        let current = Counters {
            captured_at: sample.captured_at,
            read_bytes: sample.read_bytes,
            written_bytes: sample.written_bytes,
        };
        let Some(previous) = self.previous.replace(current) else {
            return View::loading(&format!("disk {}", self.label));
        };
        let elapsed = current
            .captured_at
            .saturating_duration_since(previous.captured_at)
            .as_secs_f64();
        let read = rate(current.read_bytes, previous.read_bytes, elapsed);
        let written = rate(current.written_bytes, previous.written_bytes, elapsed);
        let read = self.read_rate.push(read, current.captured_at);
        let written = self.write_rate.push(written, current.captured_at);

        View::ok(
            Markup::text(format!("disk {} ", self.label))
                + Markup::bracketed(
                    Markup::text(bar(read, self.read_peak)).fg(BLUE)
                        + Markup::text(bar(written, self.write_peak)).fg(ORANGE),
                ),
        )
    }

    fn click(&mut self, _button: Button) -> Reaction {
        Reaction::Inert
    }
}

impl Selector {
    fn value(&self) -> &str {
        match self {
            Self::Name(value) | Self::PartLabel(value) | Self::PartUuid(value) => value,
        }
    }
}

async fn read_stat(
    resolved: String,
    rediscovered: bool,
    io: &ProbeIo,
) -> Result<Sample, ProbeError> {
    let stat = io.read(format!("{BLOCK_ROOT}/{resolved}/stat")).await?;
    let (read_sectors, written_sectors) = parse_stat(&stat)?;
    // Linux diskstats counts fixed 512-byte sectors, including on 4Kn devices.
    Ok(Sample {
        resolved,
        rediscovered,
        captured_at: Instant::now(),
        read_bytes: read_sectors
            .checked_mul(512)
            .ok_or_else(|| ProbeError::Unit("disk read counter overflow".to_owned()))?,
        written_bytes: written_sectors
            .checked_mul(512)
            .ok_or_else(|| ProbeError::Unit("disk write counter overflow".to_owned()))?,
    })
}

async fn resolve_name(selector: &Selector, io: &ProbeIo) -> Result<String, ProbeError> {
    match selector {
        Selector::Name(name) => Ok(name.clone()),
        Selector::PartLabel(label) => resolve_link("by-partlabel", label, io).await,
        Selector::PartUuid(uuid) => resolve_link("by-partuuid", uuid, io).await,
    }
}

async fn resolve_link(kind: &str, value: &str, io: &ProbeIo) -> Result<String, ProbeError> {
    let target = io.read_link(format!("/dev/disk/{kind}/{value}")).await?;
    target
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .ok_or_else(|| ProbeError::Unit("disk selector resolved to an invalid name".to_owned()))
}

fn parse_stat(bytes: &[u8]) -> Result<(u64, u64), ProbeError> {
    let mut fields = str::from_utf8(bytes)
        .map_err(|error| ProbeError::Unit(format!("invalid disk stat encoding: {error}")))?
        .split_whitespace();
    let read = fields
        .nth(2)
        .ok_or_else(|| ProbeError::Unit("short disk stat row".to_owned()))?
        .parse()
        .map_err(|error| ProbeError::Unit(format!("invalid disk read counter: {error}")))?;
    let written = fields
        .nth(3)
        .ok_or_else(|| ProbeError::Unit("short disk stat row".to_owned()))?
        .parse()
        .map_err(|error| ProbeError::Unit(format!("invalid disk write counter: {error}")))?;
    Ok((read, written))
}

fn bar(value: f64, peak: f64) -> &'static str {
    if value <= 1.0 {
        return BARS[0];
    }
    let level = (value.ln() / peak.ln() * 8.0).clamp(1.0, 8.0) as usize;
    BARS[level]
}
