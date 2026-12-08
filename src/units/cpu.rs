use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Deserialize;

use crate::{
    core::{Button, View},
    display::{color_by_percent, color_by_thresholds},
    probe_io::{ProbeIo, TransportError},
    render::{color::VIOLET, markup::Markup},
    units::{Cycle, Gauge, ProbeError, Reaction},
};

const PROC_STAT: &str = "/proc/stat";
const KNOWN_CPU_HWMON_NAMES: &[&str] = &["coretemp", "k10temp"];

cycle!(
    enum Mode {
        Combined,
        Breakdown,
    }
);

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {}

#[derive(Debug)]
pub struct Model {
    mode: Mode,
    previous: Option<CpuTimes>,
    sensors: Sensors,
}

persist!(Model.mode);

#[derive(Debug, Clone)]
pub struct Request {
    sensors: Sensors,
}

#[derive(Debug, Clone, Default)]
struct Sensors {
    inputs: Arc<[PathBuf]>,
    sampled: Option<Instant>,
    temperature: Option<f64>,
}

#[derive(Debug)]
pub struct Sample {
    times: CpuTimes,
    sensors: Sensors,
}

#[derive(Debug, Clone, Copy)]
struct CpuTimes {
    total: u64,
    busy: u64,
    user: u64,
    kernel: u64,
}

impl Gauge for Model {
    type Config = Config;
    type Request = Request;
    type Sample = Sample;

    const TIMEOUT: Duration = Duration::from_secs(3);
    const CADENCE: Duration = Duration::from_millis(333);

    fn new(Config {}: Config) -> Result<Self, String> {
        Ok(Self {
            mode: Mode::Combined,
            previous: None,
            sensors: Sensors::default(),
        })
    }

    fn request(&self, _cadence: Duration) -> Request {
        Request {
            sensors: self.sensors.clone(),
        }
    }

    async fn probe(mut request: Request, io: &ProbeIo) -> Result<Sample, ProbeError> {
        io.blocking(move || {
            let stat = fs::read(PROC_STAT).map_err(TransportError::from)?;
            let times = parse_times(&stat)?;
            request
                .sensors
                .refresh(Path::new("/sys/class/hwmon"), Instant::now());
            Ok(Sample {
                times,
                sensors: request.sensors,
            })
        })
        .await?
    }

    fn apply(&mut self, reply: Result<Sample, ProbeError>) -> View {
        let sample = match reply {
            Ok(sample) => sample,
            Err(error) => return View::error("cpu", error),
        };
        self.sensors = sample.sensors;
        let Some(previous) = self.previous.replace(sample.times) else {
            return View::loading("cpu");
        };

        let elapsed = sample.times.total.saturating_sub(previous.total) as f64;
        let percentage = |current: u64, old: u64| {
            if elapsed == 0.0 {
                0.0
            } else {
                current.saturating_sub(old) as f64 / elapsed * 100.0
            }
        };
        let busy = percentage(sample.times.busy, previous.busy);
        let user = percentage(sample.times.user, previous.user);
        let kernel = percentage(sample.times.kernel, previous.kernel);

        let load = match self.mode {
            Mode::Combined => {
                Markup::text("load ")
                    + Markup::text(format!("{busy:>3.0}%")).fg(color_by_percent(busy))
            }
            Mode::Breakdown => {
                Markup::text("u ")
                    + Markup::text(format!("{user:>3.0}%")).fg(color_by_percent(user))
                    + Markup::text(" k ")
                    + Markup::text(format!("{kernel:>3.0}%")).fg(color_by_percent(kernel))
            }
        };
        let temperature = self.sensors.temperature.map_or_else(
            || Markup::text("unk").fg(VIOLET),
            |value| {
                Markup::text(format!("{value:>3.0}"))
                    .fg(color_by_thresholds(value, [40.0, 50.0, 70.0, 90.0]))
                    + Markup::text(" C")
            },
        );

        View::ok(
            Markup::text("cpu ")
                + Markup::bracketed(load)
                + Markup::text(" ")
                + Markup::bracketed(Markup::text("temp ") + temperature),
        )
    }

    fn click(&mut self, _button: Button) -> Reaction {
        self.mode.advance();
        Reaction::Refresh
    }
}

fn parse_times(stat: &[u8]) -> Result<CpuTimes, ProbeError> {
    let line = std::str::from_utf8(stat)
        .ok()
        .and_then(|text| text.lines().next())
        .ok_or_else(|| ProbeError::Unit("invalid /proc/stat encoding".to_owned()))?;
    let fields = line
        .split_whitespace()
        .skip(1)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| ProbeError::Unit(format!("invalid /proc/stat counter: {error}")))?;
    if fields.len() < 8 {
        return Err(ProbeError::Unit("short /proc/stat cpu row".to_owned()));
    }

    let total = fields[..8].iter().sum();
    let idle = fields[3].saturating_add(fields[4]);
    Ok(CpuTimes {
        total,
        busy: total.saturating_sub(idle),
        user: fields[0].saturating_add(fields[1]),
        kernel: fields[2]
            .saturating_add(fields[5])
            .saturating_add(fields[6]),
    })
}

impl Sensors {
    fn refresh(&mut self, root: &Path, now: Instant) {
        if self
            .sampled
            .is_some_and(|at| now.duration_since(at) < Duration::from_secs(1))
        {
            return;
        }
        self.sampled = Some(now);
        self.temperature = self.read();
        if self.temperature.is_none() {
            self.inputs = fs::read_dir(root)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| entry.path().canonicalize().ok())
                .filter(|path| {
                    fs::read_to_string(path.join("name"))
                        .is_ok_and(|name| KNOWN_CPU_HWMON_NAMES.contains(&name.trim()))
                })
                .flat_map(|path| fs::read_dir(path).into_iter().flatten().flatten())
                .filter(|entry| {
                    entry.file_name().to_str().is_some_and(|name| {
                        name.strip_prefix("temp")
                            .and_then(|name| name.strip_suffix("_input"))
                            .is_some_and(|number| {
                                !number.is_empty()
                                    && number.bytes().all(|byte| byte.is_ascii_digit())
                            })
                    })
                })
                .map(|entry| entry.path())
                .filter(|path| read_temperature(path).is_some())
                .collect();
            self.temperature = self.read();
        }
    }

    fn read(&self) -> Option<f64> {
        let mut maximum: Option<f64> = None;
        for path in self.inputs.iter() {
            let value = read_temperature(path)?;
            maximum = Some(maximum.map_or(value, |old| old.max(value)));
        }
        maximum
    }
}

fn read_temperature(path: &Path) -> Option<f64> {
    let value = fs::read_to_string(path).ok()?.trim().parse::<f64>().ok()? / 1000.0;
    value.is_finite().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::{Sensors, parse_times};
    use std::{
        fs,
        time::{Duration, Instant},
    };

    #[test]
    fn sensors_recover_from_disappearance_without_rediscovering_healthy_paths() -> anyhow::Result<()>
    {
        let root = tempfile::tempdir()?;
        let original = root.path().join("hwmon0");
        fs::create_dir(&original)?;
        fs::write(original.join("name"), "coretemp\n")?;
        fs::write(original.join("temp1_input"), "42000\n")?;
        let now = Instant::now();
        let mut sensors = Sensors::default();
        sensors.refresh(root.path(), now);
        assert_eq!(sensors.temperature, Some(42.0));
        // A healthy cache must not need the discovery metadata again.
        fs::remove_file(original.join("name"))?;
        fs::write(original.join("temp1_input"), "45000\n")?;
        sensors.refresh(root.path(), now + Duration::from_secs(1));
        assert_eq!(sensors.temperature, Some(45.0));
        fs::remove_dir_all(&original)?;
        sensors.refresh(root.path(), now + Duration::from_secs(2));
        assert_eq!(sensors.temperature, None);
        let replacement = root.path().join("hwmon9");
        fs::create_dir(&replacement)?;
        fs::write(replacement.join("name"), "k10temp\n")?;
        fs::write(replacement.join("temp1_input"), "51000\n")?;
        fs::write(replacement.join("temp2_input"), "bad\n")?;
        sensors.refresh(root.path(), now + Duration::from_secs(3));
        assert_eq!(sensors.temperature, Some(51.0));
        Ok(())
    }

    #[test]
    fn excludes_guest_counters_from_total() -> anyhow::Result<()> {
        // Guest time is already counted in user and nice; summing it double-counts.
        let times = parse_times(b"cpu  10 2 3 100 5 7 11 13 1000 1000\n")?;
        assert_eq!(times.total, 151);
        assert_eq!(times.busy, 46);
        assert_eq!(times.user, 12);
        assert_eq!(times.kernel, 21);
        Ok(())
    }
}
