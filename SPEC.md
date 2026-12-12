# empty-status specification

`empty-status` is a closed, deterministic i3bar reactor. The process owns one
state graph, one typed probe algebra, and one serialization boundary. There are
no unit actors, generic effect messages, internal pub/sub channels, or runtime
plugin seams.

## Laws

1. A configured unit is either a valid live slot or an inert red configuration
   slot. One malformed stanza cannot poison its neighbors.
2. A live slot has at most one probe in flight. A click during a probe may mark
   one immediate rerun; repeated clicks cannot create an unbounded queue.
3. Every probe has a unit-specific timeout. Dropping a subprocess probe kills
   its child.
4. After startup restoration, unit state changes only in `Gauge::apply`,
   `Gauge::click`, and `Gauge::expire`.
5. External data crosses the reducer boundary as a unit-specific `Sample`,
   never as an untyped effect payload.
6. Pango escaping occurs exactly once, when flat `Markup` runs are formatted.
7. i3bar JSON is produced only by the reactor and uses protocol-native field
   types.
8. Persisted posture is advisory. Missing, malformed, incompatible, or
   unwritable state always collapses to the configured unit's default posture;
   it cannot reject configuration, create an error slot, or abort the bar.

## Interaction

Memory's worst-process view is a 30-second inspection, returning automatically
to totals. A second click returns early; entering again starts a fresh window.
The deadline is monotonic and process-local. Restoring a saved inspection starts
a new 30-second window, and expiry persists the return to totals.

`MouseOrbit<L, R>` is the generic product of two cyclic mode axes. Left click
advances `L`, right click advances `R`, and every other button acts as the
identity. The axes need not be binary; for two binary axes the action is
`C₂ × C₂`, the Klein four-group. The generators commute and each is its own
inverse. `cycle!` emits the successor law for a statically closed axis;
`FiniteCycle<T>` supplies a structurally nonempty, configuration-driven axis.
A binary axis paired with either form of `n`-cycle acts as `C₂ × Cₙ`.

Weather instantiates `C₂ × C₃` as
`Horizon { Immediate, Forecast } × Metric { Temperature, RelativeHumidity,
AirQuality }`.
Its request acquires every coordinate-independent fact, so mode clicks publish
a new projection of the cached sample without invalidating or repeating an
in-flight probe.

Quota instantiates the same product as
`Facet { Remaining, Resets } × FiniteCycle<Source>`. A source is a declared
provider with what its read requires: Anthropic or OpenAI with an account
roster, or OpenRouter with a token file. Right click traverses sources in the
fixed order anthropic, openai, openrouter; left click changes the projection
without changing source. Every source returns the same canonical list of
limits: an optional account label, an optional model scope, an optional reset
window, a unit-bearing remaining quantity, and an optional reset epoch.
Anthropic supplies 5-hour and 1-week percentages per account, OpenAI a weekly
percentage per account, and OpenRouter an unwindowed U.S.-dollar balance. A
window absent from an account's successful read is a limit the provider does not
impose, as on plans without a 5-hour limit, and has no box. A weekly allowance
confined to one model, such as Anthropic's Fable allowance, follows its account's
windows as a model-scoped 1-week limit; its usage also counts against the
account's week. Account failures remain visible without hiding successful
accounts.
The reset projection renders `no reset` when a provider has no window.
The border reports only the selected provider: fresh is neutral, stale is
yellow, and missing or expired is red. Middle click requests fresh data without
changing either coordinate. If an identical quota probe is already in flight,
it satisfies the refresh; its reply and provider cooldowns are not discarded.

## State

The reactor persists only interaction posture: the selected point of each
unit's static cycle or mouse orbit. Samples, probe history, views, cadence, and
configuration remain outside the state file. Static cycle points are stored by
the names emitted by `cycle!`; quota sources are stored by provider key
(`anthropic`, `openai`, `openrouter`) rather than ordinal.

Posture lives at `$XDG_STATE_HOME/empty-status/posture.json`. The bounded,
versioned JSON ledger is atomically replaced with mode `0600` after every actual
mode change. A slot key is a stable fingerprint of its normalized unit stanza,
excluding `poll_interval`, plus an occurrence number for identical stanzas.
Unchanged units therefore retain posture across reordering and cadence edits.

State is restored after configuration refinement and before the first probe.
The file is all-or-default at its serialization boundary; an unknown point is
defaulted per slot. Read, decode, version, restoration, and write failures emit
warnings where logging is available and otherwise have no effect on startup or
interaction.

## Reactor

`src/reactor.rs` owns the ordered `Slot` vector, probe `JoinSet`, task-to-slot
map, stdin click stream, and stdout stream. A live slot alternates between two
phases:

- `Sheathed { due }`: no probe exists; `due` is its next deadline.
- `Cutting`: exactly one probe exists. Each strike carries the slot revision at
  launch; a click that requests fresh data advances the revision.

The reactor scans the small closed slot vector for the earliest probe or view
expiry deadline. Expiry is independent of polling cadence and in-flight probes;
it runs before processing a simultaneous completion or click. Memory inspection
expiry invalidates obsolete replies, requests a fresh sample, and persists
posture. Quota expiry repaints the selected source's border without polling.
The reactor selects among that deadline, one probe completion, and one click line. Probe
tasks may complete concurrently across slots, but reducers run serially inside
the reactor. Replies from an obsolete revision are discarded and immediately
repolled, so a mode-changing click cannot flash a stale view. Task IDs are
retained so a cancelled or panicked probe can be attributed, rendered as an
error, and rescheduled without marooning its slot.

The reactor emits an initial loading snapshot and thereafter emits only when a
view changes. Changes arriving within ten milliseconds share one frame, so a
concurrent polling burst does not serialize the same bar once per unit. Blocks
are reversed at the final boundary, so unit stanzas remain ordered from
rightmost to leftmost as in the config.

Local polls share a monotonic epoch. Equal cadences stay phase-aligned regardless
of probe completion order; slow probes skip missed ticks rather than catching up.
Clicks still request immediate acquisition. Weather remains completion-relative,
and quota retains its provider-specific cooldown deadlines.

## Closed algebra

`src/units.rs` holds the closed registry `units! { Bat(bat), … }`. It generates
the exhaustive `Unit`, `Request`, and `Reply` enums and their dispatch; each
variant name is the configuration `type`. Adding a unit adds one registry entry
and one `Gauge` implementation; there is deliberately no external unit fiction.

Each unit module defines `Config`, its strict TOML schema; `Model`, durable
reducer state; `Request`, owned inputs for one probe; and `Sample`, the typed
fact that probe returns. Its `Gauge` implementation declares the probe timeout,
default cadence, and cadence floor, and supplies `new`, `request`, `probe` (the
impure adapter), `apply`, and `click`; `poll_at`, `expires_at`, and `expire`
override phase-locked polling and timed posture where needed.

`Request::execute` is the sole dispatcher and applies every timeout. Filesystem,
symlink, HTTP, and blocking-thread operations use the narrow `ProbeIo` adapter.
Subprocess protocols remain in the unit that owns their concrete types.

## Resource policy

One current-thread async runtime drives the reactor and concurrent network
requests. A pool of at most four blocking workers includes stdin and filesystem
or netlink probes. Cancelling a probe aborts its queued blocking work; an operation
already running cannot be interrupted, but cannot grow the worker pool.

The reactor itself prevents overlapping polls. Slow or externally expensive
units have canonical cadence floors:

- Weather: 120 seconds.
- Quota: 10 seconds.

Weather concurrently performs one Open-Meteo forecast request for temperature
and 2 m relative humidity and one Open-Meteo air-quality request per probe;
there is no second cache or refresh clock. The feeds fail independently, so an
AQI outage cannot suppress temperature or humidity and a weather-feed outage
cannot suppress AQI. Net ping mode executes one `ping -c 1 -W 1` child per poll
and stores only a bounded ring of results.
Quota probes due sources concurrently. A subscription source invokes
`codex quota --provider anthropic|openai` once for every saved account or, given
a roster, once per listed account with `--account=SELECTOR`. Roster children
share one deadline. Their pipes drain concurrently, and results keep roster
order. Unlisted accounts are never requested. Both forms consume the same
account/window schema without changing account selection. Each subprocess
response and HTTP body is bounded to 1 MiB while reading. Child stderr is
discarded; the log reports the exit status. When every listed read fails, the
source keeps its last snapshot; otherwise an unreadable selector
renders `unavailable` under its own name. OpenRouter calls its authenticated
credits endpoint with a management key read from the configured absolute token
path.
Every source has an independent deadline below the unit deadline, so one
stalled source cannot suppress its peers. Left and right mode clicks never
trigger I/O; middle click requests a refresh without bypassing provider cooldowns.
Each provider has its own completion time and polling deadline. Healthy sources
use the configured cadence (60 seconds by default), never earlier than a shared
cache's next refresh. Subscription account failures use the earliest deadline
returned by the shared server, with a 10-second floor; no local provider-wide
backoff suppresses healthy accounts. CLI and OpenRouter failures retry after
10, 20, 40, 80, 160, 320, then 600 seconds. Success resets the streak. HTTP
Retry-After (seconds or HTTP date) overrides a shorter client delay. The model
supplies the earliest provider deadline to the reactor; retries do not poll
unrelated healthy providers.
Suppressed or failed feeds retain their last successful snapshot and its
original acquisition time. Schedules and samples are process-local.

Cache structure, not volatile membership. CPU discovery records canonical
input paths only for recognized CPU hwmon drivers; cached readings have a
one-second minimum age. An unreadable input invalidates discovery. Empty or
missing sensor trees are retried at the temperature cadence, never at load
cadence. Disk selector resolutions survive successful reads and are resolved
again on error; reacquisition resets rate history. Diskstat sectors are fixed
512-byte units. Memory rankings stream top-level `/proc/<pid>/statm` through one
fixed buffer, scaling resident pages by the OS page size. No process inventory,
thread walk, CPU counters, or disk activity are collected. Executable names are
resolved only for the winner, with comm as fallback. Vanished or inaccessible
processes are skipped; membership is enumerated anew on every sample.
Memory totals read only `/proc/meminfo`: used is total minus available, retaining
the old collector's free-plus-reclaimable-minus-shared fallback when the kernel
lacks `MemAvailable`. No general system inventory is constructed. Network
bandwidth reads carrier and both byte counters in one blocking operation, with
cached paths and one stack buffer. Files reopen on each sample so interface
replacement does not strand cached descriptors; a down carrier skips counters.

The process replaces `last.log` with a private file on startup. Posture and log
writes never truncate the target of an existing link.

Codex's shared app-server owns subscription credentials, renewal, account-local
quota caching, cooldowns, and account nicknames. The bar never reads
subscription credential files or makes subscription HTTP requests. Both
adapters preserve each account's `capturedAt`, using the oldest capture for
provider freshness. Cached values survive account refresh failures with
degraded health; windows of an account never read successfully render
unavailable rather than fabricated remaining quota. Labels are Codex's saved
nickname, email, or account ID, in that order; the bar keeps no names of its
own. Session status-line caches are never read.

## Rendering

`Markup` is a flat sequence of text runs with optional typed `Rgb8` foreground
colors. Composition is concatenation; brackets and delimiters are ordinary
unescaped text. Its formatter escapes Pango metacharacters and emits color spans.

A `View` pairs `Markup` with `Health`. Health maps to a typed border color.
`I3Block` is serialize-only and exactly represents the emitted i3 fields,
including a boolean `separator`.

Weather temperature and AQI share one continuous Base16 cold-to-hot gradient.
AQI 0 occupies the same cyan knot as 45°F; AQI 200 reaches terminal violet, and
higher values remain violet. Relative humidity is rounded to an integral
percentage and follows a distinct dry-yellow, comfort-green, swamp-green,
bog-brown, corpse-purple gradient without imposing a health classification.

## Errors

Probe failures are either `TransportError` or a unit-owned message in
`ProbeError::Unit`. Both render as explicit error `View`s, as does a cancelled
or panicked probe task, which is then rescheduled. No probe failure deletes a
slot or terminates the bar. A reply returning to another kind of unit is
unreachable.

## Configuration

The root and every unit payload reject unknown keys. `type` and `poll_interval`
are removed before the remainder is decoded into the selected unit's `Config`,
which makes strict flattened schemas unnecessary. Poll intervals must be finite
and positive. Weather defaults to 300 seconds, Quota to 60 seconds, and Cpu,
Disk, and Net to 0.333 seconds; other units default to one second.
Unit constructors validate semantic constraints before a live
slot can exist.

`config.example.toml` is the complete normative schema. Any schema change must
change it in the same patch.
