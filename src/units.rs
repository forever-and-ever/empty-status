use std::{fmt, future::Future, sync::Arc, time::Duration};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::time::{Instant, timeout_at};

use crate::{
    core::{Button, View},
    probe_io::{ProbeIo, TransportError},
};

macro_rules! cycle {
    ($visibility:vis enum $name:ident { $first:ident, $($rest:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        $visibility enum $name {
            $first,
            $($rest),+
        }

        impl $crate::units::Cycle for $name {
            fn advance(&mut self) {
                *self = cycle!(@match *self; $first; []; $first, $($rest),+);
            }
        }

        impl $crate::units::RestorableCycle for $name {
            fn point(&self) -> &'static str {
                match self {
                    Self::$first => stringify!($first),
                    $(Self::$rest => stringify!($rest)),+
                }
            }

            fn seek(&mut self, point: &str) -> bool {
                match point {
                    stringify!($first) => *self = Self::$first,
                    $(stringify!($rest) => *self = Self::$rest,)+
                    _ => return false,
                }
                true
            }
        }
    };
    (@match $value:expr; $first:ident; [$($arms:tt)*]; $point:ident, $next:ident, $($rest:ident),+) => {
        cycle!(@match $value; $first; [$($arms)* Self::$point => Self::$next,]; $next, $($rest),+)
    };
    (@match $value:expr; $first:ident; [$($arms:tt)*]; $point:ident, $last:ident) => {
        match $value {
            $($arms)*
            Self::$point => Self::$last,
            Self::$last => Self::$first,
        }
    };
}

macro_rules! persist {
    ($model:ident) => {
        impl $crate::units::Persistent for $model {
            fn posture(&self) -> Option<$crate::units::Posture> {
                None
            }

            fn restore(&mut self, _posture: &$crate::units::Posture) -> bool {
                false
            }
        }
    };
    ($model:ident.$field:ident) => {
        impl $crate::units::Persistent for $model {
            fn posture(&self) -> Option<$crate::units::Posture> {
                Some($crate::units::Posture::from_cycle(&self.$field))
            }

            fn restore(&mut self, posture: &$crate::units::Posture) -> bool {
                posture.restore_cycle(&mut self.$field)
            }
        }
    };
    ($model:ident.$field:ident, orbit) => {
        impl $crate::units::Persistent for $model {
            fn posture(&self) -> Option<$crate::units::Posture> {
                Some($crate::units::Posture::from_orbit(&self.$field))
            }

            fn restore(&mut self, posture: &$crate::units::Posture) -> bool {
                posture.restore_orbit(&mut self.$field)
            }
        }
    };
}

/// The unit registry: each variant names its configuration `type` and its module.
macro_rules! units {
    ($($kind:ident($module:ident)),+ $(,)?) => {
        $(pub mod $module;)+

        #[derive(Debug)]
        pub enum Unit {
            $($kind($module::Model)),+
        }

        #[derive(Debug)]
        pub enum Request {
            $($kind(<$module::Model as Gauge>::Request)),+
        }

        #[derive(Debug)]
        pub enum Reply {
            $($kind(Result<<$module::Model as Gauge>::Sample, ProbeError>)),+
        }

        impl Unit {
            /// Builds the unit a configuration `type` names, with its canonical cadence.
            pub fn decode(
                kind: &str,
                config: toml::Value,
                poll_interval: Option<Duration>,
            ) -> Result<(Self, Duration), String> {
                match kind {
                    $(stringify!($kind) => decode::<$module::Model>(config, poll_interval)
                        .map(|(model, cadence)| (Self::$kind(model), cadence))
                        .map_err(|error| format!("{kind}: {error}")),)+
                    _ => Err(format!("unknown unit type `{kind}`")),
                }
            }

            pub const fn name(&self) -> &'static str {
                match self {
                    $(Self::$kind(_) => stringify!($kind)),+
                }
            }

            pub fn request(&self, cadence: Duration) -> Request {
                match self {
                    $(Self::$kind(model) => Request::$kind(model.request(cadence))),+
                }
            }

            pub fn apply(&mut self, reply: Reply) -> View {
                match (self, reply) {
                    $((Self::$kind(model), Reply::$kind(reply)) => model.apply(reply),)+
                    _ => unreachable!("a reply returns to the unit that requested it"),
                }
            }

            pub fn click(&mut self, button: Button) -> Reaction {
                match self {
                    $(Self::$kind(model) => model.click(button)),+
                }
            }

            pub fn poll_at(&self, epoch: Instant, now: Instant, cadence: Duration) -> Instant {
                match self {
                    $(Self::$kind(model) => model.poll_at(epoch, now, cadence)),+
                }
            }

            pub fn expires_at(&self) -> Option<Instant> {
                match self {
                    $(Self::$kind(model) => model.expires_at()),+
                }
            }

            pub fn expire(&mut self, now: Instant) -> Reaction {
                match self {
                    $(Self::$kind(model) => model.expire(now)),+
                }
            }

            pub fn posture(&self) -> Option<Posture> {
                match self {
                    $(Self::$kind(model) => model.posture()),+
                }
            }

            pub fn restore(&mut self, posture: &Posture) -> bool {
                match self {
                    $(Self::$kind(model) => model.restore(posture)),+
                }
            }
        }

        impl Request {
            pub async fn execute(self, io: Arc<ProbeIo>) -> Reply {
                match self {
                    $(Self::$kind(request) => Reply::$kind(
                        sever(
                            Instant::now() + <$module::Model as Gauge>::TIMEOUT,
                            <$module::Model as Gauge>::probe(request, &io),
                        )
                        .await,
                    ),)+
                }
            }
        }
    };
}

units! {
    Bat(bat),
    Cpu(cpu),
    Disk(disk),
    Mem(mem),
    Net(net),
    Quota(quota),
    Time(time),
    Weather(weather),
    Wifi(wifi),
}

/// One kind of unit: what it reads, how it renders, and how clicks move it.
pub trait Gauge: Persistent + Sized {
    type Config: DeserializeOwned;
    type Request: fmt::Debug + Send + 'static;
    type Sample: fmt::Debug + Send + 'static;

    /// Bound on one probe, including its blocking I/O.
    const TIMEOUT: Duration;
    /// Cadence when `poll_interval` is absent.
    const CADENCE: Duration = Duration::from_secs(1);
    /// Least cadence the unit accepts.
    const CADENCE_FLOOR: Duration = Duration::ZERO;

    fn new(config: Self::Config) -> Result<Self, String>;

    fn request(&self, cadence: Duration) -> Self::Request;

    fn probe(
        request: Self::Request,
        io: &ProbeIo,
    ) -> impl Future<Output = Result<Self::Sample, ProbeError>> + Send;

    fn apply(&mut self, reply: Result<Self::Sample, ProbeError>) -> View;

    fn click(&mut self, button: Button) -> Reaction;

    /// When the next probe falls due after one completes at `now`.
    fn poll_at(&self, epoch: Instant, now: Instant, cadence: Duration) -> Instant {
        // Local samples share a phase, not a completion-relative delay.
        // Strictly advance past now: late probes skip ticks, never replay them.
        let phase = now.duration_since(epoch).as_nanos() % cadence.as_nanos();
        now + cadence - Duration::from_nanos(phase as u64)
    }

    fn expires_at(&self) -> Option<Instant> {
        None
    }

    fn expire(&mut self, _now: Instant) -> Reaction {
        Reaction::Inert
    }
}

fn decode<G: Gauge>(
    config: toml::Value,
    poll_interval: Option<Duration>,
) -> Result<(G, Duration), String> {
    let gauge = G::new(
        config
            .try_into()
            .map_err(|error: toml::de::Error| error.to_string())?,
    )?;
    Ok((
        gauge,
        poll_interval.unwrap_or(G::CADENCE).max(G::CADENCE_FLOOR),
    ))
}

pub trait Cycle {
    fn advance(&mut self);
}

pub trait RestorableCycle: Cycle + Clone {
    fn point(&self) -> &'static str;
    fn seek(&mut self, point: &str) -> bool;
}

/// Mouse state a unit keeps across restarts; units without any persist nothing.
pub trait Persistent {
    fn posture(&self) -> Option<Posture>;
    fn restore(&mut self, posture: &Posture) -> bool;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Posture(Box<[String]>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiniteCycle<T> {
    points: Box<[T]>,
    focus: usize,
}

impl<T> FiniteCycle<T> {
    pub fn new(first: T, rest: impl IntoIterator<Item = T>) -> Self {
        Self {
            points: std::iter::once(first).chain(rest).collect(),
            focus: 0,
        }
    }

    pub fn focus(&self) -> &T {
        &self.points[self.focus]
    }

    pub fn points(&self) -> &[T] {
        &self.points
    }

    pub fn seek(&mut self, predicate: impl Fn(&T) -> bool) -> bool {
        let Some(focus) = self.points.iter().position(predicate) else {
            return false;
        };
        self.focus = focus;
        true
    }
}

impl<T> Cycle for FiniteCycle<T> {
    fn advance(&mut self) {
        self.focus = (self.focus + 1) % self.points.len();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseOrbit<L, R> {
    left: L,
    right: R,
}

impl<L, R> MouseOrbit<L, R> {
    pub const fn new(left: L, right: R) -> Self {
        Self { left, right }
    }

    pub const fn left(&self) -> &L {
        &self.left
    }

    pub const fn right(&self) -> &R {
        &self.right
    }
}

impl<L: Cycle, R: Cycle> MouseOrbit<L, R> {
    pub fn act(&mut self, button: Button) -> bool {
        match button {
            Button::Left => self.left.advance(),
            Button::Right => self.right.advance(),
            Button::Middle | Button::Other(_) => return false,
        }
        true
    }
}

impl Posture {
    fn from_cycle<C: RestorableCycle>(cycle: &C) -> Self {
        Self(Box::new([cycle.point().to_owned()]))
    }

    fn from_orbit<L: RestorableCycle, R: RestorableCycle>(orbit: &MouseOrbit<L, R>) -> Self {
        Self(Box::new([
            orbit.left.point().to_owned(),
            orbit.right.point().to_owned(),
        ]))
    }

    fn restore_cycle<C: RestorableCycle>(&self, cycle: &mut C) -> bool {
        let [point] = self.0.as_ref() else {
            return false;
        };
        cycle.seek(point)
    }

    fn restore_orbit<L: RestorableCycle, R: RestorableCycle>(
        &self,
        orbit: &mut MouseOrbit<L, R>,
    ) -> bool {
        let [left, right] = self.0.as_ref() else {
            return false;
        };
        let original = orbit.clone();
        if orbit.left.seek(left) && orbit.right.seek(right) {
            true
        } else {
            *orbit = original;
            false
        }
    }
}

#[derive(Debug)]
pub enum ProbeError {
    Transport(TransportError),
    Unit(String),
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => error.fmt(f),
            Self::Unit(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ProbeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            Self::Unit(_) => None,
        }
    }
}

impl From<TransportError> for ProbeError {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}

#[derive(Debug)]
pub enum Reaction {
    Inert,
    /// Request a sample without invalidating an identical probe already in flight.
    Poll,
    /// Changed probe inputs invalidate any reply already in flight.
    Refresh,
    Publish(View),
}

/// Bounds `future` by `deadline`; dropping it on expiry cancels its work.
pub async fn sever<T, E: From<TransportError>>(
    deadline: Instant,
    future: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    timeout_at(deadline, future)
        .await
        .unwrap_or_else(|_| Err(TransportError::Timeout.into()))
}

pub fn positive_duration(name: &str, seconds: f64) -> Result<Duration, String> {
    let duration = Duration::try_from_secs_f64(seconds)
        .map_err(|error| format!("{name} is not a valid duration: {error}"))?;
    if duration.is_zero() {
        Err(format!("{name} must be positive"))
    } else if duration > Duration::from_hours(8_766) {
        Err(format!("{name} cannot exceed one year"))
    } else {
        Ok(duration)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::Instant;

    use super::{Button, Cycle, FiniteCycle, Gauge, MouseOrbit, Posture, mem};

    #[test]
    fn local_poll_phase_survives_delays_and_skips_missed_ticks() {
        let unit = mem::Model::new(mem::Config {}).expect("mem has no invalid config");
        let epoch = Instant::now();
        for cadence in [
            Duration::from_nanos(1),
            Duration::from_millis(333),
            Duration::from_secs(1),
            Duration::from_hours(8766),
        ] {
            for multiple in [0, 1, 2, 100] {
                for offset in [
                    Duration::ZERO,
                    cadence / 2,
                    cadence.saturating_sub(Duration::from_nanos(1)),
                ] {
                    let now = epoch + cadence * multiple + offset;
                    let next = unit.poll_at(epoch, now, cadence);
                    assert!(next > now && next <= now + cadence);
                    assert_eq!((next - epoch).as_nanos() % cadence.as_nanos(), 0);
                }
            }
        }
    }

    cycle!(
        enum Bit {
            Zero,
            One,
        }
    );

    cycle!(
        enum Trit {
            Zero,
            One,
            Two,
        }
    );

    #[test]
    fn mouse_orbit_obeys_klein_group_laws_for_binary_axes() {
        let identity = MouseOrbit::new(Bit::Zero, Bit::Zero);

        let mut left_squared = identity;
        assert!(left_squared.act(Button::Left));
        assert!(left_squared.act(Button::Left));
        assert_eq!(left_squared, identity);

        let mut right_squared = identity;
        assert!(right_squared.act(Button::Right));
        assert!(right_squared.act(Button::Right));
        assert_eq!(right_squared, identity);

        let mut left_right = identity;
        assert!(left_right.act(Button::Left));
        assert!(left_right.act(Button::Right));
        let mut right_left = identity;
        assert!(right_left.act(Button::Right));
        assert!(right_left.act(Button::Left));
        assert_eq!(left_right, right_left);
        assert_ne!(left_right, identity);

        assert!(!left_right.act(Button::Middle));
        assert!(!left_right.act(Button::Other(8)));

        let mut nonbinary = MouseOrbit::new(Trit::Zero, Bit::Zero);
        assert!(nonbinary.act(Button::Left));
        assert!(nonbinary.act(Button::Left));
        assert!(nonbinary.act(Button::Left));
        assert_eq!(nonbinary, MouseOrbit::new(Trit::Zero, Bit::Zero));
    }

    #[test]
    fn finite_cycle_is_nonempty_and_wraps() {
        let mut cycle = FiniteCycle::new("a", ["b", "c"]);
        assert_eq!(cycle.points(), ["a", "b", "c"]);
        for expected in ["a", "b", "c", "a"] {
            assert_eq!(*cycle.focus(), expected);
            cycle.advance();
        }
    }

    #[test]
    fn named_posture_restores_an_orbit_atomically() -> anyhow::Result<()> {
        let mut source = MouseOrbit::new(Bit::Zero, Trit::Zero);
        assert!(source.act(Button::Left));
        assert!(source.act(Button::Right));
        assert!(source.act(Button::Right));
        let encoded = serde_json::to_string(&Posture::from_orbit(&source))?;
        let posture = serde_json::from_str::<Posture>(&encoded)?;
        let mut restored = MouseOrbit::new(Bit::Zero, Trit::Zero);
        assert!(posture.restore_orbit(&mut restored));
        assert_eq!(restored, source);

        let invalid = serde_json::from_str::<Posture>(r#"["One","Vanished"]"#)?;
        let original = restored;
        assert!(!invalid.restore_orbit(&mut restored));
        assert_eq!(restored, original);
        Ok(())
    }
}
