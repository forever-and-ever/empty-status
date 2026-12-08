use std::{
    future::{Future, ready},
    time::Duration,
};

use jiff::{ZonedDateTime, fmt::strtime};
use serde::Deserialize;
use serde_inline_default::serde_inline_default;
use sysinfo::System;

use crate::{
    core::{Button, View},
    display::{color_by_thresholds, format_duration},
    probe_io::ProbeIo,
    render::markup::Markup,
    units::{Cycle, Gauge, ProbeError, Reaction},
};

cycle!(
    enum Mode {
        DateTime,
        Uptime,
    }
);

#[serde_inline_default]
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde_inline_default("%a %b %d %Y - %H:%M".to_owned())]
    format: String,
}

#[derive(Debug)]
pub struct Model {
    format: String,
    mode: Mode,
    load_breakpoints: [f64; 4],
}

persist!(Model.mode);

#[derive(Debug)]
pub enum Request {
    DateTime(String),
    Uptime,
}

#[derive(Debug)]
pub enum Sample {
    DateTime(String),
    Uptime { seconds: u64, loads: [f64; 3] },
}

impl Gauge for Model {
    type Config = Config;
    type Request = Request;
    type Sample = Sample;

    const TIMEOUT: Duration = Duration::from_secs(2);

    fn new(config: Config) -> Result<Self, String> {
        strtime::format(&config.format, &ZonedDateTime::now())
            .map_err(|error| format!("invalid strftime format: {error}"))?;

        let cpus =
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get) as f64;
        Ok(Self {
            format: config.format,
            mode: Mode::DateTime,
            load_breakpoints: [cpus * 0.1, cpus * 0.25, cpus * 0.5, cpus * 0.75],
        })
    }

    fn request(&self, _cadence: Duration) -> Request {
        match self.mode {
            Mode::DateTime => Request::DateTime(self.format.clone()),
            Mode::Uptime => Request::Uptime,
        }
    }

    fn probe(
        request: Request,
        _io: &ProbeIo,
    ) -> impl Future<Output = Result<Sample, ProbeError>> + Send {
        ready(sample(request))
    }

    fn apply(&mut self, reply: Result<Sample, ProbeError>) -> View {
        match reply {
            Ok(Sample::DateTime(datetime)) => View::ok(Markup::text(datetime)),
            Ok(Sample::Uptime { seconds, loads }) => {
                let loads = loads.map(|load| {
                    Markup::text(format!("{load:>3.2}"))
                        .fg(color_by_thresholds(load, self.load_breakpoints))
                });
                View::ok(
                    Markup::text("uptime ")
                        + Markup::bracketed(Markup::text(format_duration(seconds)))
                        + Markup::text(" load ")
                        + Markup::bracketed(Markup::join("/", loads)),
                )
            }
            Err(error) => View::error("time", error),
        }
    }

    fn click(&mut self, _button: Button) -> Reaction {
        self.mode.advance();
        Reaction::Refresh
    }
}

fn sample(request: Request) -> Result<Sample, ProbeError> {
    Ok(match request {
        Request::DateTime(format) => Sample::DateTime(
            strtime::format(&format, &ZonedDateTime::now())
                .map_err(|error| ProbeError::Unit(error.to_string()))?,
        ),
        Request::Uptime => {
            let load = System::load_average();
            Sample::Uptime {
                seconds: System::uptime(),
                loads: [load.one, load.five, load.fifteen],
            }
        }
    })
}
