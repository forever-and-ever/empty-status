use std::{
    collections::{BTreeMap, HashMap},
    io::Write,
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    task::{Id, JoinError, JoinSet},
    time::Instant,
};

use crate::{
    core::{I3Block, I3Click, View},
    probe_io::ProbeIo,
    state::Store,
    units::{Reaction, Reply, Unit},
};

const FRAME_COALESCE: Duration = Duration::from_millis(10);

/// One block of the bar: a live unit, or the error a rejected configuration left.
#[derive(Debug)]
pub struct Slot {
    name: String,
    view: View,
    live: Option<Live>,
}

#[derive(Debug)]
struct Live {
    state_key: String,
    unit: Unit,
    cadence: Duration,
    /// Advanced by every input change; replies from older revisions are discarded.
    revision: u64,
    pulse: Pulse,
}

#[derive(Debug, Clone, Copy)]
enum Pulse {
    Sheathed { due: Instant },
    Cutting,
}

#[derive(Debug, Clone, Copy)]
struct Strike {
    slot: usize,
    revision: u64,
}

enum Event {
    Completion(Result<(Id, Reply), JoinError>),
    Click(std::io::Result<Option<String>>),
    Deadline,
}

#[derive(Debug)]
pub struct Reactor {
    slots: Vec<Slot>,
    epoch: Instant,
    padding: u8,
    io: Arc<ProbeIo>,
    strikes: JoinSet<Reply>,
    strike_slots: HashMap<Id, Strike>,
    state: Store,
}

impl Slot {
    pub fn live(index: usize, state_key: String, unit: Unit, cadence: Duration) -> Self {
        Self {
            name: format!("{}::{index}", unit.name()),
            view: View::loading(&unit.name().to_ascii_lowercase()),
            live: Some(Live {
                state_key,
                unit,
                cadence,
                revision: 0,
                pulse: Pulse::Sheathed {
                    due: Instant::now(),
                },
            }),
        }
    }

    pub fn broken(index: usize, message: &str) -> Self {
        Self {
            name: format!("Config::{index}"),
            view: View::error(&format!("unit {index}"), message),
            live: None,
        }
    }

    fn present(&mut self, view: View) -> bool {
        let changed = self.view != view;
        self.view = view;
        changed
    }
}

impl Reactor {
    pub fn new(mut slots: Vec<Slot>, padding: u8, io: Arc<ProbeIo>, mut state: Store) -> Self {
        let mut postures = BTreeMap::new();
        for slot in &mut slots {
            let Some(live) = slot.live.as_mut() else {
                continue;
            };
            if let Some(posture) = state.get(&live.state_key)
                && !live.unit.restore(posture)
            {
                tracing::warn!(slot = %slot.name, "invalid saved posture; using default");
            }
            if let Some(posture) = live.unit.posture() {
                postures.insert(live.state_key.clone(), posture);
            }
        }
        state.reconcile(postures);
        Self {
            slots,
            epoch: Instant::now(),
            padding,
            io,
            strikes: JoinSet::new(),
            strike_slots: HashMap::new(),
            state,
        }
    }

    pub async fn run(mut self) -> Result<()> {
        let mut output = std::io::stdout().lock();
        writeln!(output, r#"{{"version":1,"click_events":true}}"#)?;
        writeln!(output, "[")?;
        write!(output, "[]")?;
        self.publish(&mut output)?;

        let mut clicks = BufReader::new(tokio::io::stdin()).lines();
        let mut clicks_open = true;
        let mut frame_due = None;
        self.unsheathe_due();

        loop {
            let deadline = [self.next_deadline(), frame_due]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or_else(|| Instant::now() + Duration::from_hours(24));
            let event = tokio::select! {
                Some(completion) = self.strikes.join_next_with_id(), if !self.strikes.is_empty() => Event::Completion(completion),
                line = clicks.next_line(), if clicks_open => Event::Click(line),
                () = tokio::time::sleep_until(deadline) => Event::Deadline,
            };
            // Expiry wins ties with clicks and completions: old-mode replies must
            // not survive the transition, even when their probe was already due.
            let mut changed = self.expire_due(Instant::now());
            changed |= match event {
                Event::Completion(completion) => {
                    let id = completion
                        .as_ref()
                        .map_or_else(JoinError::id, |(id, _)| *id);
                    let strike = self
                        .strike_slots
                        .remove(&id)
                        .unwrap_or_else(|| unreachable!("every strike is registered at spawn"));
                    self.settle(strike, completion.map(|(_, reply)| reply))
                }
                Event::Click(line) => {
                    if let Some(line) = line? {
                        decode_click(&line).is_some_and(|click| self.click(&click))
                    } else {
                        clicks_open = false;
                        false
                    }
                }
                Event::Deadline => false,
            };
            self.unsheathe_due();
            if changed && frame_due.is_none() {
                frame_due = Some(Instant::now() + FRAME_COALESCE);
            }
            if frame_due.is_some_and(|due| due <= Instant::now()) {
                self.publish(&mut output)?;
                frame_due = None;
            }
        }
    }

    fn unsheathe_due(&mut self) {
        let now = Instant::now();
        for (slot, live) in self
            .slots
            .iter_mut()
            .enumerate()
            .filter_map(|(index, slot)| slot.live.as_mut().map(|live| (index, live)))
        {
            if !matches!(live.pulse, Pulse::Sheathed { due } if due <= now) {
                continue;
            }
            live.pulse = Pulse::Cutting;
            let request = live.unit.request(live.cadence);
            let strike = self.strikes.spawn(request.execute(Arc::clone(&self.io)));
            self.strike_slots.insert(
                strike.id(),
                Strike {
                    slot,
                    revision: live.revision,
                },
            );
        }
    }

    fn settle(&mut self, strike: Strike, outcome: Result<Reply, JoinError>) -> bool {
        let slot = &mut self.slots[strike.slot];
        let Some(live) = slot.live.as_mut() else {
            unreachable!("only live slots strike");
        };
        let now = Instant::now();
        if strike.revision != live.revision {
            live.pulse = Pulse::Sheathed { due: now };
            return false;
        }
        let (view, due) = match outcome {
            Ok(reply) => (
                live.unit.apply(reply),
                live.unit.poll_at(self.epoch, now, live.cadence),
            ),
            Err(error) => (
                View::error(&slot.name, format_args!("probe task failed: {error}")),
                now + live.cadence,
            ),
        };
        live.pulse = Pulse::Sheathed { due };
        slot.present(view)
    }

    fn click(&mut self, click: &I3Click) -> bool {
        let Some(index) = self.slots.iter().position(|slot| slot.name == click.name) else {
            return false;
        };
        self.react(index, |unit| unit.click(click.button))
    }

    fn expire_due(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for index in 0..self.slots.len() {
            if self.slots[index]
                .live
                .as_ref()
                .and_then(|live| live.unit.expires_at())
                .is_some_and(|due| due <= now)
            {
                changed |= self.react(index, |unit| unit.expire(now));
            }
        }
        changed
    }

    fn react(&mut self, index: usize, transition: impl FnOnce(&mut Unit) -> Reaction) -> bool {
        let slot = &mut self.slots[index];
        let Some(live) = slot.live.as_mut() else {
            return false;
        };
        let before = live.unit.posture();
        let reaction = transition(&mut live.unit);
        let after = live.unit.posture();
        if before != after
            && let Some(posture) = after
        {
            self.state.record(live.state_key.clone(), posture);
        }
        match reaction {
            Reaction::Inert => false,
            Reaction::Publish(view) => slot.present(view),
            Reaction::Refresh | Reaction::Poll => {
                if matches!(reaction, Reaction::Refresh) {
                    live.revision = live.revision.wrapping_add(1);
                }
                if let Pulse::Sheathed { due } = &mut live.pulse {
                    *due = Instant::now();
                }
                false
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.slots
            .iter()
            .filter_map(|slot| slot.live.as_ref())
            .flat_map(|live| {
                [
                    match live.pulse {
                        Pulse::Sheathed { due } => Some(due),
                        Pulse::Cutting => None,
                    },
                    live.unit.expires_at(),
                ]
            })
            .flatten()
            .min()
    }

    fn publish(&self, output: &mut impl Write) -> Result<()> {
        let blocks = self
            .slots
            .iter()
            .rev()
            .map(|slot| I3Block::new(&slot.name, self.padding, &slot.view))
            .collect::<Vec<_>>();
        writeln!(output, ",")?;
        serde_json::to_writer(&mut *output, &blocks)?;
        output.flush()?;
        Ok(())
    }
}

fn decode_click(line: &str) -> Option<I3Click> {
    let line = line.trim();
    let candidate = line.strip_prefix(',').unwrap_or(line);
    let candidate = candidate.strip_suffix(',').unwrap_or(candidate).trim();
    if candidate.is_empty() || candidate == "[" {
        return None;
    }
    match serde_json::from_str(candidate) {
        Ok(click) => Some(click),
        Err(error) => {
            tracing::warn!(%error, "discarding malformed i3 click");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Duration};

    use super::{Live, Pulse, Reactor, Slot, Strike, decode_click};
    use crate::{
        core::{Button, I3Click},
        probe_io::{ProbeIo, TransportError},
        state::Store,
        units::{Gauge, ProbeError, Reply, Request, Unit, mem, quota, time},
    };

    fn click(name: &str, button: Button) -> I3Click {
        I3Click {
            name: name.to_owned(),
            button,
        }
    }

    fn reactor(unit: Unit, cadence: Duration, state: Store) -> Reactor {
        let io = ProbeIo::new().expect("HTTP client builds");
        Reactor::new(
            vec![Slot::live(0, "slot".to_owned(), unit, cadence)],
            0,
            io,
            state,
        )
    }

    fn time_unit() -> Unit {
        Unit::Time(
            time::Model::new(toml::from_str(r#"format = "%H:%M""#).expect("valid config"))
                .expect("valid format"),
        )
    }

    fn mem_unit() -> Unit {
        Unit::Mem(mem::Model::new(mem::Config {}).expect("mem has no invalid config"))
    }

    fn live(reactor: &mut Reactor) -> &mut Live {
        reactor.slots[0].live.as_mut().expect("live slot")
    }

    fn request(reactor: &Reactor) -> Request {
        let live = reactor.slots[0].live.as_ref().expect("live slot");
        live.unit.request(live.cadence)
    }

    #[test]
    fn accepts_i3_comma_prefix() {
        let click = decode_click(r#",{"name":"Time::0","button":1}"#);
        assert_eq!(click.map(|click| click.name), Some("Time::0".to_owned()));
    }

    #[test]
    fn clicks_invalidate_old_modes_but_coalesce_identical_probes() {
        let mut reactor = reactor(time_unit(), Duration::from_secs(1), Store::empty());
        live(&mut reactor).pulse = Pulse::Cutting;
        assert!(!reactor.click(&click("Time::0", Button::Left)));
        assert!(!reactor.settle(
            Strike {
                slot: 0,
                revision: 0,
            },
            Ok(Reply::Time(Ok(time::Sample::DateTime("stale".to_owned())))),
        ));
        assert_eq!(live(&mut reactor).revision, 1);
        assert!(matches!(live(&mut reactor).pulse, Pulse::Sheathed { .. }));
        assert!(!reactor.slots[0].view.body.to_string().contains("stale"));

        // Refreshing an identical in-flight quota probe must keep its provider cooldown.
        let config = toml::from_str("anthropic = {}").expect("valid config");
        live(&mut reactor).unit = Unit::Quota(quota::Model::new(config).expect("valid quota"));
        live(&mut reactor).pulse = Pulse::Cutting;
        assert!(!reactor.click(&click("Time::0", Button::Middle)));
        let cooldown = Duration::from_mins(15);
        let earliest = tokio::time::Instant::now() + cooldown;
        assert!(reactor.settle(
            Strike {
                slot: 0,
                revision: 1
            },
            Ok(Reply::Quota(Err(ProbeError::Transport(
                TransportError::RateLimited(cooldown)
            )))),
        ));
        assert!(reactor.next_deadline().is_some_and(|due| due >= earliest));
    }

    #[test]
    fn expiry_preempts_slow_polling_and_persists_despite_a_late_reply() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("posture.json");
        let hour = Duration::from_hours(1);
        let mut reactor = reactor(mem_unit(), hour, Store::at(path.clone()));
        assert!(!reactor.click(&click("Mem::0", Button::Left)));
        // Restoring an inspection must rearm its bound, not create a permanent
        // expensive mode. No wall-clock deadline belongs in advisory state.
        reactor = self::reactor(mem_unit(), hour, Store::at(path.clone()));
        let expiry = live(&mut reactor)
            .unit
            .expires_at()
            .ok_or_else(|| anyhow::anyhow!("restored inspection has no deadline"))?;
        live(&mut reactor).pulse = Pulse::Sheathed { due: expiry + hour };
        assert_eq!(reactor.next_deadline(), Some(expiry));
        live(&mut reactor).pulse = Pulse::Cutting;
        assert_eq!(reactor.next_deadline(), Some(expiry));
        assert!(!reactor.expire_due(expiry));
        assert!(!reactor.settle(
            Strike {
                slot: 0,
                revision: 0,
            },
            Ok(Reply::Mem(Ok(mem::Sample::WorstProcess {
                name: "obsolete".to_owned(),
                rss_bytes: 1,
                total_bytes: 2,
            }))),
        ));
        assert!(!reactor.slots[0].view.body.to_string().contains("obsolete"));
        let restarted = self::reactor(mem_unit(), hour, Store::at(path));
        assert!(matches!(
            request(&restarted),
            Request::Mem(mem::Request::Totals)
        ));
        assert!(
            restarted.slots[0]
                .live
                .as_ref()
                .and_then(|live| live.unit.expires_at())
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn restart_restores_posture_before_the_first_probe() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("posture.json");
        let open = |path: &Path| {
            reactor(
                time_unit(),
                Duration::from_secs(1),
                Store::at(path.to_owned()),
            )
        };
        let mut first = open(&path);
        assert!(!first.click(&click("Time::0", Button::Left)));
        assert!(matches!(
            request(&first),
            Request::Time(time::Request::Uptime)
        ));
        drop(first);
        assert!(matches!(
            request(&open(&path)),
            Request::Time(time::Request::Uptime)
        ));
        Ok(())
    }
}
