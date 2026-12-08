use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;
use tokio::time::Instant;

use crate::{
    core::{Button, View},
    display::{color_by_percent, color_by_thresholds},
    probe_io::{ProbeIo, TransportError},
    render::markup::Markup,
    units::{Gauge, Persistent, Posture, ProbeError, Reaction},
};

const INSPECTION: Duration = Duration::from_secs(30);

cycle!(
    enum Mode {
        Totals,
        WorstProcess,
    }
);

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {}

#[derive(Debug)]
pub struct Model {
    inspection_until: Option<Instant>,
}

impl Persistent for Model {
    fn posture(&self) -> Option<Posture> {
        Some(Posture::from_cycle(&if self.inspection_until.is_some() {
            Mode::WorstProcess
        } else {
            Mode::Totals
        }))
    }

    fn restore(&mut self, posture: &Posture) -> bool {
        let mut mode = Mode::Totals;
        if !posture.restore_cycle(&mut mode) {
            return false;
        }
        self.inspection_until = (mode == Mode::WorstProcess).then(|| Instant::now() + INSPECTION);
        true
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Request {
    Totals,
    WorstProcess,
}

#[derive(Debug)]
pub enum Sample {
    Totals {
        used_bytes: u64,
        total_bytes: u64,
    },
    WorstProcess {
        name: String,
        rss_bytes: u64,
        total_bytes: u64,
    },
}

impl Gauge for Model {
    type Config = Config;
    type Request = Request;
    type Sample = Sample;

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn new(Config {}: Config) -> Result<Self, String> {
        Ok(Self {
            inspection_until: None,
        })
    }

    fn request(&self, _cadence: Duration) -> Request {
        match self.inspection_until {
            None => Request::Totals,
            Some(_) => Request::WorstProcess,
        }
    }

    async fn probe(request: Request, io: &ProbeIo) -> Result<Sample, ProbeError> {
        io.blocking(move || {
            let meminfo = fs::read("/proc/meminfo").map_err(TransportError::from)?;
            let (used_bytes, total_bytes) = memory_totals(&meminfo)?;
            Ok(match request {
                Request::Totals => Sample::Totals {
                    used_bytes,
                    total_bytes,
                },
                Request::WorstProcess => {
                    let (name, rss_bytes) = worst_process(Path::new("/proc"))?;
                    Sample::WorstProcess {
                        name,
                        rss_bytes,
                        total_bytes,
                    }
                }
            })
        })
        .await?
    }

    fn apply(&mut self, reply: Result<Sample, ProbeError>) -> View {
        match reply {
            Ok(Sample::Totals {
                used_bytes,
                total_bytes,
            }) => {
                let used_percent = percent(used_bytes, total_bytes);
                let color = color_by_percent(used_percent);
                let used_gib = used_bytes as f64 / (1_u64 << 30) as f64;
                View::ok(
                    Markup::text("mem ")
                        + Markup::bracketed(
                            Markup::text("used ")
                                + Markup::text(format!("{used_gib:>4.1}")).fg(color)
                                + Markup::text(" GiB (")
                                + Markup::text(format!("{used_percent:>2.0}")).fg(color)
                                + Markup::text("%)"),
                        ),
                )
            }
            Ok(Sample::WorstProcess {
                name,
                rss_bytes,
                total_bytes,
            }) => {
                let rss_gib = rss_bytes as f64 / (1_u64 << 30) as f64;
                let color =
                    color_by_thresholds(percent(rss_bytes, total_bytes), [5.0, 10.0, 20.0, 50.0]);
                View::ok(
                    Markup::text("mem ")
                        + Markup::bracketed(
                            Markup::text("worst ")
                                + Markup::text(name)
                                + Markup::text(": ")
                                + Markup::text(format!("{rss_gib:>2.3}")).fg(color)
                                + Markup::text(" GiB rss"),
                        ),
                )
            }
            Err(error) => View::error("mem", error),
        }
    }

    fn click(&mut self, _button: Button) -> Reaction {
        self.inspection_until = self
            .inspection_until
            .is_none()
            .then(|| Instant::now() + INSPECTION);
        Reaction::Refresh
    }

    fn expires_at(&self) -> Option<Instant> {
        self.inspection_until
    }

    fn expire(&mut self, now: Instant) -> Reaction {
        if self.inspection_until.is_some_and(|until| until <= now) {
            self.inspection_until = None;
            Reaction::Refresh
        } else {
            Reaction::Inert
        }
    }
}

fn memory_totals(meminfo: &[u8]) -> Result<(u64, u64), ProbeError> {
    let invalid = || ProbeError::Unit("invalid /proc/meminfo".to_owned());
    let text = std::str::from_utf8(meminfo).map_err(|_| invalid())?;
    let (mut total, mut available) = (None, None);
    let (mut reclaimable, mut shared) = (0_u64, 0_u64);
    for (key, value) in text.lines().filter_map(|line| line.split_once(':')) {
        if !matches!(
            key,
            "MemTotal"
                | "MemAvailable"
                | "MemFree"
                | "Buffers"
                | "Cached"
                | "SReclaimable"
                | "Shmem"
        ) {
            continue;
        }
        let mut fields = value.split_ascii_whitespace();
        let bytes = fields
            .next()
            .and_then(|value| value.parse::<u64>().ok())
            .and_then(|value| value.checked_mul(1024))
            .filter(|_| fields.next() == Some("kB"))
            .ok_or_else(invalid)?;
        match key {
            "MemTotal" => total = Some(bytes),
            "MemAvailable" => available = Some(bytes),
            "Shmem" => shared = bytes,
            _ => reclaimable = reclaimable.saturating_add(bytes),
        }
        if total.is_some() && available.is_some() {
            break;
        }
    }
    let total = total.filter(|total| *total > 0).ok_or_else(invalid)?;
    // Preserve the old collector's pre-MemAvailable fallback, excluding shared
    // pages from reclaimable caches. A reported zero is not a missing estimate.
    let available = available.unwrap_or_else(|| reclaimable.saturating_sub(shared));
    Ok((total.saturating_sub(available), total))
}

fn worst_process(root: &Path) -> Result<(String, u64), ProbeError> {
    let page_size = rustix::param::page_size() as u64;
    let mut buffer = [0; 256];
    let mut worst: Option<(PathBuf, u64)> = None;
    // Membership is volatile. Stream top-level PIDs, never their threads or a
    // general process inventory. Reuse one buffer; resolve only the winner's name.
    for entry in fs::read_dir(root).map_err(TransportError::from)?.flatten() {
        let name = entry.file_name();
        if !name.as_encoded_bytes().iter().all(u8::is_ascii_digit) {
            continue;
        }
        let path = entry.path();
        let rss = (|| {
            let len = fs::File::open(path.join("statm"))
                .ok()?
                .read(&mut buffer)
                .ok()?;
            rss_pages(&buffer[..len])?.checked_mul(page_size)
        })();
        if let Some(rss) = rss
            && worst.as_ref().is_none_or(|(_, maximum)| rss > *maximum)
        {
            worst = Some((path, rss));
        }
    }
    let Some((path, rss)) = worst else {
        return Ok(("?".to_owned(), 0));
    };
    let name = fs::read_link(path.join("exe"))
        .ok()
        .and_then(|exe| {
            exe.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .or_else(|| {
            fs::read_to_string(path.join("comm"))
                .ok()
                .map(|name| name.trim_end().to_owned())
        })
        .unwrap_or_else(|| "?".to_owned());
    Ok((name, rss))
}

fn rss_pages(statm: &[u8]) -> Option<u64> {
    std::str::from_utf8(statm)
        .ok()?
        .split_ascii_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

fn percent(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64 * 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::{memory_totals, worst_process};
    use std::fs;

    #[test]
    fn totals_use_available_not_free_and_exclude_shared_fallback_pages() -> anyhow::Result<()> {
        let fallback = "MemTotal: 100 kB\nMemFree: 10 kB\nBuffers: 5 kB\nCached: 20 kB\nSReclaimable: 8 kB\nShmem: 3 kB\nSwapFree: 999 kB\n";
        for (suffix, used) in [
            ("", 60),
            ("MemAvailable: 70 kB\n", 30),
            ("MemAvailable: 0 kB\n", 100),
        ] {
            assert_eq!(
                memory_totals(format!("{fallback}{suffix}").as_bytes())?,
                (used * 1024, 100 * 1024)
            );
        }
        assert!(memory_totals(b"MemAvailable: 2 kB\n").is_err());
        assert!(memory_totals(b"MemTotal: garbage kB\n").is_err());
        Ok(())
    }

    #[test]
    fn census_ranks_resident_pages_without_threads_or_stale_membership() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let process = |pid: &str, statm: &str, name: &str| -> std::io::Result<()> {
            let path = root.path().join(pid);
            fs::create_dir_all(&path)?;
            fs::write(path.join("statm"), statm)?;
            fs::write(path.join("comm"), name)
        };
        process("10", "1000000 4 0 0 0 0 0\n", "large-virtual\n")?;
        process("11", "100 8 0 0 0 0 0\n", "large-resident\n")?;
        process("10/task/100", "10000 9000 0 0 0 0 0\n", "thread\n")?;
        process("12", "", "exited\n")?;
        let page = rustix::param::page_size() as u64;
        let result = worst_process(root.path());
        assert!(
            matches!(result, Ok((ref name, rss)) if name == "large-resident" && rss == 8 * page)
        );
        fs::remove_dir_all(root.path().join("11"))?;
        process("13", "200 16 0 0 0 0 0\n", "new-process\n")?;
        let result = worst_process(root.path());
        assert!(matches!(result, Ok((ref name, rss)) if name == "new-process" && rss == 16 * page));
        Ok(())
    }
}
