//! An X-mount lens on X-Processor Pro serial channel 0, as X-T20 2.11 talks
//! to it.
//!
//! The body moves link bytes with the PL330: one channel stores the
//! transmit bytes into +0x60, another loads the received bytes from +0x64,
//! one byte per peripheral request. +0x4c frames a transfer (3 starts it, 0
//! ends it; section 5 0xc4a908 / 0xc49eec) and +0x08 bit 0 re-enables the
//! port. The link is full duplex: the lens's bytes leave while the body's
//! arrive, so an answer can only depend on earlier transfers. Both
//! directions share the link clock, so the body's frame has left when its
//! received bytes are in; when the body ends a word frame before the
//! transmit channel's store has landed, the frame completes when it lands.
//! Other port registers behave as the [`DiscoveryPort`].
//!
//! Word frames are four bytes, most significant first: bit 0 error, bits
//! 1-5 the 5-bit sum of the fields at bits 7, 12, 17, 22 and 27 plus bit 6,
//! bits 6-14 the command, bit 15 the acknowledge flag, bits 16-31 data. A
//! transaction is a message frame, where the body sends a command and the
//! lens the reply to the body's previous command, then an acknowledge frame,
//! where each side sends `0x08008000 | sequence << 24 | command << 6` of the
//! message it received (the sequence counts the sender's messages). The
//! reply to command 0x14 (read) or 0x15 (write) starts bulk transfers of a
//! page of the size command 0x18 sets (2^n bytes, data bits 11-14) plus
//! three bytes: a read sends a 2-byte header (0 = page follows, 0xffff = no
//! more pages), the page and an 8-bit sum of header and page; a write
//! answers 0xffff ("ready"), then 0xff00 ("received"), each followed by
//! zeros and 'Z'. The read pages are the lens's information page, which the
//! body keeps at 0x11e3958 (names, serial, versions).
//!
//! The ready line: when the body switches its power output high (lswatch,
//! after it checked the contact levels), the lens pulls the ready pin low
//! after its start-up and lets it go high when its initialization is done
//! (lensdc's wait 0xc8a3a0 ends). After the start-up, a focus drive (command
//! 0x56) or command 0x40 holds the pin low while the lens moves. The pin
//! reaches the interrupt controller through an external interrupt line.
//! Commands the profile does not answer are answered with 0 and counted.
//! The lens's delays are declared inputs, not measurements; the lens samples
//! the power output once per declared poll period.
//!
//! The focus packet: a message frame of command 0x56 carries the commanded
//! destination in its 16 data bits (bits 16-31, most significant first); the
//! lens's reply to 0x56 carries its position in the same 16-bit data field,
//! between the command and the acknowledge bit. Command 0x40 is treated the
//! same way as a move, but its data field is not modeled as a destination.
//! The information page and command 0x20/0x26 replies are the profile's
//! declared words.
//!
//! The optical element is modeled only when the coupled AF twin is enabled
//! ([`crate::af_twin::AfTwin::enabled`]): [`FocusActuator`] then owns the
//! position, the lens derives the move's duration from its slew rate and
//! answers 0x56 with the reported position, and the port publishes the
//! optical position to the twin. With the twin disabled, the port behaves
//! exactly as before: a declared drive delay and the profile's static replies.
use crate::af_twin::AfTwin;
use crate::resets::ExternalLines;
use crate::serial::DiscoveryPort;
use fujimod_emulator_devices::{Cx, Device};
use fujimod_emulator_ip::socionext::gpio::SharedPins;
use fujimod_emulator_ip_arm::pl330;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Largest information page.
pub const PAGE_BYTES: usize = 0x80;
const ENABLE: u64 = 0x08;
const TRANSFER: u64 = 0x4c;
const TRANSMIT: u64 = 0x60;
const RECEIVE: u64 = 0x64;
const ACK: u32 = 0x0800_8000;
const READ_SESSION: u32 = 0x14;
const WRITE_SESSION: u32 = 0x15;
const PAGE_SIZE: u32 = 0x18;
/// A read session of 2 KiB pages that X-T2 4.41 starts after the
/// information pages: command 0xc0 with data 6, then 0xc8dd58 reads one
/// 0x800-byte page (0x8000001: page size 0x800, request header 1) through
/// 0xc8e674. What the pages hold is not known; this lens has none, so it
/// answers the first request with the end header 0xffff.
const DATA_SESSION: u32 = 0xc0;
const DATA_PAGE_BYTES: usize = 0x800;
/// Commands after which the lens moves and holds the ready line low.
const MOVES: [u32; 2] = [0x40, 0x56];
/// The focus drive: its data field is the commanded optical position.
const FOCUS_DRIVE: u32 = 0x56;
/// Board ticks in one millisecond at the declared 48 MHz timer rate (the
/// 10 ms system tick reloads 480000 ticks): the timebase the focus model
/// counts by default. A run configuration may declare another rate.
pub const BOARD_TICKS_PER_MS: u64 = 48_000;

fn checksum(word: u32) -> u32 {
    ([7, 12, 17, 22, 27]
        .iter()
        .map(|lo| word >> lo & 0x1f)
        .sum::<u32>()
        + (word >> 6 & 1))
        & 0x1f
}
fn seal(word: u32) -> u32 {
    word & !0x3f | checksum(word) << 1
}
fn command(word: u32) -> u32 {
    (word & 0x7fff) >> 6
}
fn is_message(word: u32) -> bool {
    word != 0 && word & 0x8000 == 0
}

/// What the lens answers: its information page and command replies.
#[derive(Clone, Debug)]
pub struct Profile {
    pub page: Vec<u8>,
    pub replies: BTreeMap<u32, u16>,
}
/// Declared lens delays and the power sampling period, in ticks.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub ready: u64,
    pub release: u64,
    pub drive: u64,
    pub poll: u64,
}
/// Where the lens sits: the serial port, the body's power output (bank,
/// register, bit), the ready pin (bank, pin) and its external interrupt
/// line, and the contact levels the attached lens presents.
#[derive(Clone, Debug)]
pub struct Wiring {
    pub base: u64,
    pub power: (usize, usize, usize),
    pub ready: (usize, usize),
    pub line: usize,
    pub contacts: Vec<(usize, usize, bool)>,
}

/// The opt-in focus model a run configuration declares for a lens.
///
/// Absent, the lens keeps its stock behaviour: no optical coordinate and the
/// declared drive delay. Present, the actuator's declared dynamics are
/// installed and the twin (disabled unless `twin.enabled` is set) is shared
/// with the line-group scheduler.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FocusConfig {
    /// The optical element's declared dynamics and starting position.
    pub actuator: FocusActuator,
    /// The coupled phase curves and their coupling to the element.
    pub twin: AfTwin,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    acknowledge: bool,
    word: u32,
    reply: u32,
    sequence: u32,
    sent: u32,
    bulk: Option<u32>,
    page: usize,
    page_size: usize,
    transmitted: Vec<u8>,
    out: Vec<u8>,
    received: usize,
    busy: bool,
    /// A word frame ended before its transmit store landed.
    #[serde(default)]
    closing: bool,
}
impl Link {
    fn reset(&mut self) {
        *self = Self {
            page_size: PAGE_BYTES,
            ..Self::default()
        };
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    powered: bool,
    ready_at: Option<u64>,
    release_at: Option<u64>,
    released: bool,
    drive_until: Option<u64>,
    poll_at: u64,
    drives: u64,
    unknown: BTreeMap<u32, u64>,
    /// The optical element. Inert (nothing moves) until the coupled AF twin
    /// enables the lens; still serialised, so a checkpoint taken mid-move
    /// restores the element where it was. An inert element is left out of the
    /// checkpoint, so stock checkpoints keep their exact bytes.
    #[serde(default, skip_serializing_if = "actuator_is_inert")]
    actuator: FocusActuator,
    /// Snapshot of the shared coupled AF twin, materialised only while
    /// serialising: the port's `Arc` stays authoritative in memory and this
    /// field is stripped again on restore. A twin still at its default is
    /// left out, so stock checkpoints keep their exact bytes and payloads
    /// written before the twin existed still decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    twin: Option<AfTwin>,
}

/// Whether the element was never configured or moved: nothing to serialise.
fn actuator_is_inert(actuator: &FocusActuator) -> bool {
    *actuator == FocusActuator::default()
}

/// The focus group's optical coordinate and its declared dynamics.
///
/// Positions are lens encoder steps, the same unit the focus packet's 16-bit
/// data field carries. The model is declared, not measured:
///
/// - a commanded destination moves the position at `slew_steps_per_ms`
///   encoder steps per millisecond;
/// - `ticks_per_ms` states how many board ticks the model counts as a
///   millisecond: by default the declared 48 MHz board timebase
///   ([`BOARD_TICKS_PER_MS`]), or the rate a run configuration declares;
/// - every direction reversal first spends `backlash_steps` of travel in the
///   gear play, during which the encoder reports motion but the element stays,
///   so the element settles up to `backlash_steps` short of the destination;
/// - the move takes at least `min_move_ticks` and at most `max_move_ticks`.
///
/// Defaults are inert: no move is ever commanded while the twin is disabled.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FocusActuator {
    /// Optical element position, in encoder steps.
    pub actual_pos: i32,
    /// The encoder's position: it moves first through the direction reversal.
    pub reported_pos: i32,
    /// Commanded destination, in encoder steps.
    pub target_pos: i32,
    /// Travel limits of the element, inclusive.
    pub min_pos: i32,
    pub max_pos: i32,
    /// Declared slew rate: encoder steps per millisecond.
    pub slew_steps_per_ms: u32,
    /// Declared gear play: travel spent before the element moves again after
    /// a direction reversal.
    pub backlash_steps: i32,
    /// Direction of the last motion: -1, 0 (never moved) or +1.
    pub last_dir: i8,
    /// Board ticks the model counts as one millisecond.
    pub ticks_per_ms: u64,
    pub min_move_ticks: u64,
    pub max_move_ticks: u64,
    /// Play left in the current direction reversal.
    slack_steps: i32,
    /// Tick of the last command or step, the reference for the slew rate.
    last_tick: u64,
    /// Fractional slew progress carried between [`FocusActuator::advance`]
    /// calls, as a numerator over `ticks_per_ms`: the `slew * ticks` product
    /// not yet worth a whole step. Serialised, so a checkpoint taken
    /// mid-slew resumes with the fraction intact.
    step_remainder: u64,
}
impl Default for FocusActuator {
    fn default() -> Self {
        Self {
            actual_pos: 0,
            reported_pos: 0,
            target_pos: 0,
            min_pos: 0,
            max_pos: 0xffff,
            slew_steps_per_ms: 15,
            backlash_steps: 0,
            last_dir: 0,
            ticks_per_ms: BOARD_TICKS_PER_MS,
            min_move_ticks: 1,
            max_move_ticks: 1_000_000,
            slack_steps: 0,
            last_tick: 0,
            step_remainder: 0,
        }
    }
}
impl FocusActuator {
    /// Command a destination and return the declared duration of the move, in
    /// ticks. A target outside the travel limits is clamped to them.
    pub fn drive(&mut self, target: i32, now: u64) -> u64 {
        self.target_pos = target.clamp(self.min_pos, self.max_pos);
        self.last_tick = now;
        self.step_remainder = 0;
        let delta = u64::from(self.target_pos.abs_diff(self.reported_pos));
        let slew = u64::from(self.slew_steps_per_ms.max(1));
        let ticks = delta
            .saturating_mul(self.ticks_per_ms.max(1))
            .div_ceil(slew);
        let low = self.min_move_ticks.max(1);
        ticks.clamp(low, self.max_move_ticks.max(low))
    }
    /// True while the encoder has not reached the commanded destination.
    pub fn is_moving(&self) -> bool {
        self.reported_pos != self.target_pos
    }
    /// Move the encoder and the element toward the destination for the time
    /// since the last step. The fractional step progress is carried in
    /// `step_remainder`, so the distance moved depends only on the total
    /// elapsed ticks, never on how finely the calls are subdivided.
    pub fn advance(&mut self, now: u64) {
        let elapsed = now.saturating_sub(self.last_tick);
        if elapsed == 0 {
            return;
        }
        self.last_tick = now;
        let remaining = i64::from(self.target_pos) - i64::from(self.reported_pos);
        if remaining == 0 {
            return;
        }
        let ticks_per_ms = u128::from(self.ticks_per_ms.max(1));
        let total = u128::from(self.step_remainder)
            + u128::from(self.slew_steps_per_ms.max(1)) * u128::from(elapsed);
        let steps = total / ticks_per_ms;
        self.step_remainder = (total % ticks_per_ms) as u64;
        if steps == 0 {
            return;
        }
        let dir: i8 = if remaining > 0 { 1 } else { -1 };
        if self.last_dir != 0 && dir != self.last_dir {
            self.slack_steps = self.backlash_steps.max(0);
        }
        self.last_dir = dir;
        let travel = steps.min(u128::from(remaining.unsigned_abs())) as i64;
        let through_play = travel.min(i64::from(self.slack_steps));
        self.slack_steps -= through_play as i32;
        self.reported_pos += (i64::from(dir) * travel) as i32;
        self.actual_pos += (i64::from(dir) * (travel - through_play)) as i32;
        self.reported_pos = self.reported_pos.clamp(self.min_pos, self.max_pos);
        self.actual_pos = self.actual_pos.clamp(self.min_pos, self.max_pos);
        if travel == remaining.abs() {
            // The move is complete; leftover fraction spends on nothing.
            self.step_remainder = 0;
        }
    }
    /// The tick at which the next step is due while the element moves: the
    /// remaining fraction of a step, at the declared slew rate.
    pub fn next_step(&self, now: u64) -> u64 {
        let slew = u64::from(self.slew_steps_per_ms.max(1));
        let missing = self.ticks_per_ms.max(1).saturating_sub(self.step_remainder);
        let ticks = missing.div_ceil(slew).max(1);
        self.last_tick
            .saturating_add(ticks)
            .max(now.saturating_add(1))
    }
    /// Diagnostics of the element: never part of a checkpoint.
    pub fn telemetry(&self) -> Value {
        json!({
            "actual_pos": self.actual_pos,
            "reported_pos": self.reported_pos,
            "target_pos": self.target_pos,
            "min_pos": self.min_pos,
            "max_pos": self.max_pos,
            "slew_steps_per_ms": self.slew_steps_per_ms,
            "backlash_steps": self.backlash_steps,
            "last_dir": self.last_dir,
            "slack_steps": self.slack_steps,
        })
    }
}

/// The link state shared by the port and the PL330, which reaches the
/// port's data registers through this window.
#[derive(Clone)]
pub struct LensLink {
    base: u64,
    link: Arc<Mutex<Link>>,
}
impl LensLink {
    pub fn new(base: u64) -> Result<Self, String> {
        if base & 0xfff != 0 {
            return Err("Invalid lens port base".into());
        }
        let mut link = Link::default();
        link.reset();
        Ok(Self {
            base,
            link: Arc::new(Mutex::new(link)),
        })
    }
}
impl pl330::Source for LensLink {
    fn contains(&self, address: u64, _len: usize) -> bool {
        address == self.base + TRANSMIT || address == self.base + RECEIVE
    }
    fn read(&self, address: u64, len: usize) -> Result<Vec<u8>, String> {
        if address != self.base + RECEIVE {
            return Err("Lens port load from the transmit register".into());
        }
        let mut link = self.link.lock().map_err(|_| "Lens link poisoned")?;
        let start = link.received;
        link.received += len;
        Ok((start..start + len)
            .map(|i| link.out.get(i).copied().unwrap_or(0))
            .collect())
    }
    fn writable(&self) -> bool {
        true
    }
    fn write(&self, address: u64, bytes: &[u8]) -> Result<(), String> {
        if address != self.base + TRANSMIT {
            return Err("Lens port store into the receive register".into());
        }
        let mut link = self.link.lock().map_err(|_| "Lens link poisoned")?;
        link.transmitted.extend_from_slice(bytes);
        Ok(())
    }
}

pub struct LensPort {
    port: DiscoveryPort,
    link: Arc<Mutex<Link>>,
    line: Line,
    profile: Profile,
    timing: Timing,
    wiring: Wiring,
    pins: SharedPins,
    lines: ExternalLines,
    /// The coupled AF twin shared with the line-group scheduler. The port owns
    /// it for serialisation and publishes its own optical position to it.
    twin: Arc<Mutex<AfTwin>>,
}
impl LensPort {
    pub fn new(
        link: &LensLink,
        profile: Profile,
        timing: Timing,
        wiring: Wiring,
        pins: SharedPins,
        lines: ExternalLines,
    ) -> Result<Self, String> {
        let pin = |(port, pin): (usize, usize)| port < 16 && pin < 16;
        if link.base != wiring.base
            || profile.page.is_empty()
            || profile.page.len() > PAGE_BYTES
            || profile.replies.keys().any(|id| *id >= 0x200)
            || [timing.ready, timing.release, timing.drive, timing.poll].contains(&0)
            || !pin((wiring.power.0, wiring.power.2))
            || wiring.power.1 >= 5
            || !pin(wiring.ready)
            || wiring.contacts.iter().any(|&(port, p, _)| !pin((port, p)))
        {
            return Err("Invalid lens profile, timing or wiring".into());
        }
        lines.connect(pins.clone(), wiring.line, wiring.ready.0, wiring.ready.1)?;
        {
            let mut pins = pins.lock().map_err(|_| "GPIO pins poisoned")?;
            for &(port, pin, high) in &wiring.contacts {
                pins.set_input(port, pin, high);
            }
            pins.set_input(wiring.ready.0, wiring.ready.1, true);
        }
        Ok(Self {
            port: DiscoveryPort::new(wiring.base)?,
            link: link.link.clone(),
            line: Line {
                poll_at: timing.poll,
                ..Line::default()
            },
            profile,
            timing,
            wiring,
            pins,
            lines,
            twin: Arc::new(Mutex::new(AfTwin::default())),
        })
    }
    /// Share the coupled AF twin with the line-group scheduler and publish
    /// this port's current optical position to it.
    pub fn with_af_twin(mut self, twin: Arc<Mutex<AfTwin>>) -> Self {
        self.twin = twin;
        self.publish_position();
        self
    }
    /// Start the optical element at a declared position and with declared
    /// dynamics. Inert until the twin is enabled.
    pub fn with_actuator(mut self, actuator: FocusActuator) -> Self {
        self.line.actuator = actuator;
        self.publish_position();
        self
    }
    /// The twin's optical position follows the element; the scheduler reads it
    /// from the shared state.
    fn publish_position(&self) {
        if let Ok(mut twin) = self.twin.lock() {
            twin.lens_pos = self.line.actuator.actual_pos;
        }
    }
    fn twin_enabled(&self) -> bool {
        self.twin.lock().is_ok_and(|twin| twin.enabled)
    }
    /// The twin state a checkpoint carries: the full shared state, or
    /// nothing while it is still at its default.
    fn twin_snapshot(&self) -> Result<Option<AfTwin>, String> {
        let twin = self.twin.lock().map_err(|_| "AF twin state poisoned")?;
        Ok(if twin.is_default() {
            None
        } else {
            Some(twin.clone())
        })
    }
    /// The line as serialised, with the twin snapshot materialised in it.
    fn line_with_twin(&self) -> Result<Line, String> {
        let mut line = self.line.clone();
        line.twin = self.twin_snapshot()?;
        Ok(line)
    }
    /// Write a restored snapshot back inside the shared twin, so handles
    /// other devices hold keep sharing the same instance. A payload without
    /// a snapshot restores the default twin.
    fn install_twin_snapshot(&self, snapshot: &Option<AfTwin>) -> Result<(), String> {
        let mut twin = self.twin.lock().map_err(|_| "AF twin state poisoned")?;
        *twin = snapshot.clone().unwrap_or_default();
        Ok(())
    }
    /// Advance the optical element by the elapsed ticks while it moves.
    fn advance_actuator(&mut self, now: u64) {
        if self.line.actuator.is_moving() && self.twin_enabled() {
            self.line.actuator.advance(now);
            self.publish_position();
        }
    }
    /// Host control of the coupling while the board is stopped.
    pub fn configure_af_twin(
        &mut self,
        enabled: bool,
        subject_pos: i32,
        steps_per_bin: f32,
        slew_steps_per_ms: u32,
        backlash_steps: i32,
    ) {
        if let Ok(mut twin) = self.twin.lock() {
            twin.enabled = enabled;
            twin.subject_pos = subject_pos;
            twin.steps_per_bin = steps_per_bin;
            twin.lens_pos = self.line.actuator.actual_pos;
        }
        self.line.actuator.slew_steps_per_ms = slew_steps_per_ms.max(1);
        self.line.actuator.backlash_steps = backlash_steps.max(0);
        self.line.actuator.slack_steps = self
            .line
            .actuator
            .slack_steps
            .min(self.line.actuator.backlash_steps);
    }
    /// Diagnostics of the coupling and the optical element as JSON.
    pub fn af_twin_json(&self) -> Value {
        let mut value = self
            .twin
            .lock()
            .map(|twin| twin.telemetry())
            .unwrap_or(Value::Null);
        if let Value::Object(map) = &mut value {
            map.insert("actuator".into(), self.line.actuator.telemetry());
        }
        value
    }
    fn set_ready(&mut self, cx: &mut Cx<'_>, high: bool) {
        let (port, pin) = self.wiring.ready;
        self.pins.lock().unwrap().set_input(port, pin, high);
        self.lines.update(cx);
    }
    fn begin(&self, link: &mut Link) {
        link.transmitted.clear();
        link.received = 0;
        link.busy = true;
        link.out = match link.bulk {
            None => link.word.to_be_bytes().to_vec(),
            Some(DATA_SESSION) => {
                let mut out = vec![0xff, 0xff];
                out.resize(2 + DATA_PAGE_BYTES, 0);
                out.push(0xfe);
                out
            }
            Some(WRITE_SESSION) => {
                let mut out = if link.page == 0 {
                    vec![0xff, 0xff]
                } else {
                    vec![0xff, 0]
                };
                out.resize(2 + link.page_size, 0);
                out.push(b'Z');
                out
            }
            Some(_) => {
                let mut head = match link.page {
                    0 => vec![0, 0],
                    _ => vec![0xff, 0xff],
                };
                if link.page == 0 {
                    head.extend(self.profile.page.iter().take(link.page_size));
                }
                head.resize(2 + link.page_size, 0);
                let sum = head.iter().fold(0u8, |s, b| s.wrapping_add(*b));
                head.push(sum);
                head
            }
        };
    }
    fn end(&mut self, cx: &mut Cx<'_>, link: &mut Link) {
        link.busy = false;
        let head = link
            .transmitted
            .iter()
            .take(4)
            .fold(0u128, |w, b| w << 8 | u128::from(*b));
        cx.record(fujimod_emulator_devices::Record::new(
            "X-Processor Pro lens frame end",
            [
                (
                    "transmitted",
                    fujimod_emulator_devices::Value::int(link.transmitted.len() as i128),
                ),
                ("head", fujimod_emulator_devices::Value::hex(head)),
                (
                    "received",
                    fujimod_emulator_devices::Value::int(link.received as i128),
                ),
                (
                    "bulk",
                    fujimod_emulator_devices::Value::int(link.bulk.map_or(-1, i128::from)),
                ),
                (
                    "page",
                    fujimod_emulator_devices::Value::int(link.page as i128),
                ),
                (
                    "page_size",
                    fujimod_emulator_devices::Value::int(link.page_size as i128),
                ),
                ("tick", fujimod_emulator_devices::Value::int(cx.now())),
            ],
        ));
        if let Some(session) = link.bulk {
            let last: &[u8] = if session == WRITE_SESSION {
                &[0xff, 0]
            } else {
                &[0xff, 0xff]
            };
            link.page += 1;
            if link.out.starts_with(last) {
                link.bulk = None;
                link.acknowledge = false;
                link.word = 0;
            }
            return;
        }
        if link.transmitted.len() < 4 && link.received == 4 {
            link.closing = true;
            return;
        }
        self.close(cx, link);
    }
    fn close(&mut self, cx: &mut Cx<'_>, link: &mut Link) {
        link.closing = false;
        let Ok(bytes) = <[u8; 4]>::try_from(link.transmitted.as_slice()) else {
            cx.unmodeled();
            return;
        };
        let word = u32::from_be_bytes(bytes);
        if !link.acknowledge {
            link.sent = link.word;
            let received = if is_message(word) { word } else { 0 };
            let mut ack = ACK | command(received) << 6;
            if link.sent != 0 {
                ack |= link.sequence << 24;
                link.sequence = (link.sequence + 1) & 7;
            }
            link.reply = 0;
            if received != 0 {
                let id = command(received);
                let mut position_reply = None;
                if id == PAGE_SIZE {
                    link.page_size = 1 << (received >> 27 & 0xf);
                } else if MOVES.contains(&id) && self.line.released {
                    self.line.drives += 1;
                    let mut duration = self.timing.drive;
                    if id == FOCUS_DRIVE
                        && let Ok(mut twin) = self.twin.lock()
                        && twin.enabled
                    {
                        twin.lens_moves = twin.lens_moves.wrapping_add(1);
                        let target = i32::from((received >> 16) as u16);
                        duration = self.line.actuator.drive(target, cx.now());
                        twin.lens_pos = self.line.actuator.actual_pos;
                        position_reply = Some(self.line.actuator.reported_pos as u16);
                    }
                    if self.line.drive_until.is_none() {
                        self.set_ready(cx, false);
                    }
                    self.line.drive_until = cx.now().checked_add(duration);
                }
                let data = match position_reply {
                    Some(data) => u32::from(data),
                    None => match self.profile.replies.get(&id) {
                        Some(&data) => u32::from(data),
                        None => {
                            *self.line.unknown.entry(id).or_default() += 1;
                            0
                        }
                    },
                };
                link.reply = seal(data << 16 | id << 6);
            }
            link.word = seal(ack);
            link.acknowledge = true;
        } else {
            link.word = link.reply;
            link.acknowledge = false;
            if is_message(link.sent)
                && [READ_SESSION, WRITE_SESSION, DATA_SESSION].contains(&command(link.sent))
            {
                link.bulk = Some(command(link.sent));
                link.page = 0;
            }
            link.sent = 0;
        }
    }
    fn power(&self) -> bool {
        let (port, register, bit) = self.wiring.power;
        self.pins.lock().unwrap().register(port, register) >> bit & 1 != 0
    }
}
impl Device for LensPort {
    fn name(&self) -> &'static str {
        "xpp-lens-port"
    }
    fn read(&mut self, cx: &mut Cx<'_>, address: u64, size: u8) -> u64 {
        match address.wrapping_sub(self.wiring.base) {
            TRANSMIT | RECEIVE => {
                cx.unmodeled();
                0
            }
            _ => self.port.read(cx, address, size),
        }
    }
    fn write(&mut self, cx: &mut Cx<'_>, address: u64, size: u8, value: u64) {
        let offset = address.wrapping_sub(self.wiring.base);
        if matches!(offset, TRANSMIT | RECEIVE) {
            return cx.unmodeled();
        }
        self.port.write(cx, address, size, value);
        if size != 4 {
            return;
        }
        let link = self.link.clone();
        let mut link = link.lock().unwrap();
        match offset {
            ENABLE if value & 1 != 0 => link.reset(),
            TRANSFER if value & 3 == 3 && link.closing => {
                cx.fail("Lens transfer started before the previous frame's transmit store landed")
            }
            TRANSFER if value & 3 == 3 && !link.busy => self.begin(&mut link),
            TRANSFER if value & 3 == 0 && link.busy => self.end(cx, &mut link),
            _ => {}
        }
    }
    fn advance(&mut self, cx: &mut Cx<'_>) {
        let link = self.link.clone();
        let mut link = link.lock().unwrap();
        if link.closing && link.transmitted.len() >= 4 {
            self.close(cx, &mut link);
        }
        drop(link);
        let now = cx.now();
        if now >= self.line.poll_at {
            self.line.poll_at = (now / self.timing.poll + 1) * self.timing.poll;
            match (self.power(), self.line.powered) {
                (true, false) => {
                    self.line.powered = true;
                    self.line.ready_at = now.checked_add(self.timing.ready);
                }
                (false, true) => {
                    // A lens that loses its power drops back to its inert
                    // defaults: the element position included.
                    self.line = Line {
                        poll_at: self.line.poll_at,
                        drives: self.line.drives,
                        unknown: std::mem::take(&mut self.line.unknown),
                        ..Line::default()
                    };
                    self.publish_position();
                    self.set_ready(cx, true);
                }
                _ => {}
            }
        }
        if self.line.ready_at.is_some_and(|at| now >= at) {
            self.line.ready_at = None;
            self.set_ready(cx, false);
            self.line.release_at = now.checked_add(self.timing.release);
        }
        if self.line.release_at.is_some_and(|at| now >= at) {
            self.line.release_at = None;
            self.line.released = true;
            self.set_ready(cx, true);
        }
        if self.line.drive_until.is_some_and(|at| now >= at) {
            self.line.drive_until = None;
            self.set_ready(cx, true);
        }
        self.advance_actuator(now);
    }
    fn next_deadline(&self, now: u64) -> Option<u64> {
        let closing = self.link.lock().unwrap().closing;
        let moving = self.line.actuator.is_moving() && self.twin_enabled();
        [
            closing.then(|| now + 1),
            Some(self.line.poll_at),
            self.line.ready_at,
            self.line.release_at,
            self.line.drive_until,
            moving.then(|| self.line.actuator.next_step(now)),
        ]
        .into_iter()
        .flatten()
        .min()
    }
    fn pollable(&self, address: u64, size: u8) -> bool {
        self.port.pollable(address, size)
    }
    fn save(&self) -> Value {
        json!({
            "port": self.port.save(),
            "link": &*self.link.lock().unwrap(),
            "line": self.line_with_twin().expect("AF twin state poisoned"),
        })
    }
    fn diagnostic_state(&self) -> Value {
        let mut state = self.save();
        // Read the flag first: af_twin_json takes the same lock again.
        if self.twin_enabled()
            && let Value::Object(map) = &mut state
        {
            map.insert("twin".into(), self.af_twin_json());
        }
        state
    }
    fn restore(&mut self, value: &Value) -> Result<(), String> {
        let link: Link =
            serde_json::from_value(value["link"].clone()).map_err(|e| e.to_string())?;
        let mut line: Line =
            serde_json::from_value(value["line"].clone()).map_err(|e| e.to_string())?;
        self.check(&link, &line)?;
        self.port.restore(&value["port"])?;
        *self.link.lock().map_err(|_| "Lens link poisoned")? = link;
        let snapshot = line.twin.take();
        self.line = line;
        self.install_twin_snapshot(&snapshot)?;
        Ok(())
    }
    /// The port is a child; the link shared with the PL330 source is restored
    /// in place.
    fn checkpoint(&self) -> Result<fujimod_emulator_devices::checkpoint::Checkpoint, String> {
        let link = self.link.lock().map_err(|_| "Lens link poisoned")?;
        let line = self.line_with_twin()?;
        Ok(fujimod_emulator_devices::checkpoint::Checkpoint::encode(
            self.name(),
            &(&*link, &line),
        )?
        .with_children(vec![self.port.checkpoint()?]))
    }
    fn validate_checkpoint(
        &self,
        saved: &fujimod_emulator_devices::checkpoint::Checkpoint,
    ) -> Result<(), String> {
        if saved.children().len() != 1 || !saved.blobs().is_empty() {
            return Err("Lens checkpoint parts differ".into());
        }
        let (link, line): (Link, Line) = saved.decode(self.name())?;
        self.check(&link, &line)?;
        self.port.validate_checkpoint(&saved.children()[0])
    }
    fn restore_checkpoint(
        &mut self,
        saved: &fujimod_emulator_devices::checkpoint::Checkpoint,
    ) -> Result<(), String> {
        self.validate_checkpoint(saved)?;
        let (link, mut line): (Link, Line) = saved.decode(self.name())?;
        self.port.restore_checkpoint(&saved.children()[0])?;
        *self.link.lock().map_err(|_| "Lens link poisoned")? = link;
        let snapshot = line.twin.take();
        self.line = line;
        self.install_twin_snapshot(&snapshot)?;
        Ok(())
    }
    fn fingerprint(&self) -> Result<Value, String> {
        Ok(self.checkpoint()?.state())
    }
}
impl LensPort {
    fn check(&self, link: &Link, line: &Line) -> Result<(), String> {
        let actuator = &line.actuator;
        if !line.poll_at.is_multiple_of(self.timing.poll)
            || link.page_size > 1 << 15
            || actuator.min_pos > actuator.max_pos
            || actuator.slew_steps_per_ms == 0
            || actuator.ticks_per_ms == 0
            || actuator.backlash_steps < 0
            || actuator.slack_steps < 0
            || actuator.slack_steps > actuator.backlash_steps
            || ![-1, 0, 1].contains(&actuator.last_dir)
            || actuator.max_move_ticks < actuator.min_move_ticks.max(1)
        {
            return Err("Invalid lens checkpoint".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fujimod_emulator_devices::test_host::{TestHost, advance, write};
    use fujimod_emulator_ip::socionext::gpio::Pins;
    use fujimod_emulator_ip_arm::pl330::Source;

    const BASE: u64 = 0xfff2_8000;

    fn lens() -> (LensPort, SharedPins) {
        let pins = Pins::new([0; 16]);
        let profile = Profile {
            page: b"LY043A\0\0FLSNW039AF 25/1.7 XF".to_vec(),
            replies: BTreeMap::from([(0x20, 0x300), (0x26, 0x1c)]),
        };
        let timing = Timing {
            ready: 100,
            release: 1000,
            drive: 50,
            poll: 10,
        };
        let wiring = Wiring {
            base: BASE,
            power: (14, 1, 0),
            ready: (14, 1),
            line: 15,
            contacts: vec![(14, 0, true), (11, 0, true), (11, 1, false), (11, 2, true)],
        };
        let link = LensLink::new(BASE).unwrap();
        let port = LensPort::new(
            &link,
            profile,
            timing,
            wiring,
            pins.clone(),
            ExternalLines::default(),
        );
        (port.unwrap(), pins)
    }
    fn data(lens: &LensPort) -> LensLink {
        LensLink {
            base: lens.wiring.base,
            link: lens.link.clone(),
        }
    }
    /// Bring the lens through the power-on handshake to its released state.
    fn power_on(lens: &mut LensPort, h: &mut TestHost, pins: &SharedPins) {
        let gpio = &mut fujimod_emulator_ip::socionext::gpio::Gpio::new(0xfff0_c000, pins.clone())
            .unwrap();
        write(gpio, h, 0xfff0_c000 + 14 * 0x40 + 4, 0x0001_0001);
        advance(lens, h, 10);
        advance(lens, h, 110);
        advance(lens, h, 1110);
        assert!(lens.line.released && pins.lock().unwrap().input(14, 1));
    }
    /// One transfer: the body's word out, the lens's word back.
    fn transfer(lens: &mut LensPort, h: &mut TestHost, body: u32) -> u32 {
        let data = data(lens);
        write(lens, h, BASE + TRANSFER, 3);
        data.write(BASE + TRANSMIT, &body.to_be_bytes()).unwrap();
        let back = data.read(BASE + RECEIVE, 4).unwrap();
        write(lens, h, BASE + TRANSFER, 0);
        u32::from_be_bytes(back.try_into().unwrap())
    }

    #[test]
    fn a_frame_ended_before_its_transmit_store_completes_when_it_lands() {
        let (mut lens, _) = lens();
        let mut h = TestHost::new();
        let data = data(&lens);
        let query = seal(0x20 << 6);
        write(&mut lens, &mut h, BASE + TRANSFER, 3);
        data.read(BASE + RECEIVE, 4).unwrap();
        write(&mut lens, &mut h, BASE + TRANSFER, 0);
        assert!(lens.link.lock().unwrap().closing);
        data.write(BASE + TRANSMIT, &query.to_be_bytes()).unwrap();
        advance(&mut lens, &mut h, 1);
        assert!(!lens.link.lock().unwrap().closing);
        assert_eq!(transfer(&mut lens, &mut h, 0x0800_8832), 0x0800_8832);
        assert_eq!(
            transfer(&mut lens, &mut h, 0),
            seal(0x300 << 16 | 0x20 << 6)
        );
    }

    #[test]
    fn frames_carry_checksums_and_replies_follow_one_transaction_later() {
        assert_eq!(seal(0x0800_8000 | 0x20 << 6), 0x0800_8832);
        let (mut lens, _) = lens();
        let mut h = TestHost::new();
        let query = seal(0x20 << 6);
        assert_eq!(transfer(&mut lens, &mut h, query), 0);
        // The ack frame: the lens acknowledges command 0x20, sequence 0.
        assert_eq!(transfer(&mut lens, &mut h, 0x0800_8832), 0x0800_8832);
        // Next message frame: the reply to 0x20.
        assert_eq!(
            transfer(&mut lens, &mut h, 0),
            seal(0x300 << 16 | 0x20 << 6)
        );
        // The lens sent a message, so its acknowledge carries sequence 0.
        assert_eq!(transfer(&mut lens, &mut h, seal(ACK)), seal(ACK));
        let saved = lens.save();
        lens.restore(&saved).unwrap();
        // An unanswered command is answered with 0 and counted.
        transfer(&mut lens, &mut h, seal(0xa0 << 6));
        assert_eq!(lens.line.unknown.get(&0xa0), Some(&1));
    }

    #[test]
    fn a_read_session_sends_the_information_page() {
        let (mut lens, _) = lens();
        let mut h = TestHost::new();
        transfer(&mut lens, &mut h, seal(0x18 << 6 | 3 << 27));
        transfer(&mut lens, &mut h, 0);
        transfer(&mut lens, &mut h, seal(0x14 << 6));
        transfer(&mut lens, &mut h, 0);
        assert_eq!(lens.link.lock().unwrap().page_size, 8);
        // The reply to 0x14 goes out, then bulk mode starts after its ack.
        transfer(&mut lens, &mut h, 0);
        transfer(&mut lens, &mut h, 0);
        let data = data(&lens);
        write(&mut lens, &mut h, BASE + TRANSFER, 3);
        let page = data.read(BASE + RECEIVE, 11).unwrap();
        write(&mut lens, &mut h, BASE + TRANSFER, 0);
        assert_eq!(&page[..10], b"\0\0LY043A\0\0");
        assert_eq!(
            page[10],
            b"LY043A".iter().fold(0u8, |s, b| s.wrapping_add(*b))
        );
        write(&mut lens, &mut h, BASE + TRANSFER, 3);
        assert_eq!(data.read(BASE + RECEIVE, 2).unwrap(), [0xff, 0xff]);
        write(&mut lens, &mut h, BASE + TRANSFER, 0);
        assert_eq!(lens.link.lock().unwrap().bulk, None);
    }

    #[test]
    fn a_data_session_answers_one_empty_two_kib_page() {
        let (mut lens, _) = lens();
        let mut h = TestHost::new();
        // X-T2 4.41: command 0xc0 with data 6, then one 0x803-byte read.
        transfer(&mut lens, &mut h, seal(6 << 16 | DATA_SESSION << 6));
        transfer(&mut lens, &mut h, 0);
        transfer(&mut lens, &mut h, 0);
        transfer(&mut lens, &mut h, 0);
        assert_eq!(lens.link.lock().unwrap().bulk, Some(DATA_SESSION));
        let data = data(&lens);
        write(&mut lens, &mut h, BASE + TRANSFER, 3);
        let page = data.read(BASE + RECEIVE, 2 + DATA_PAGE_BYTES + 1).unwrap();
        write(&mut lens, &mut h, BASE + TRANSFER, 0);
        assert_eq!(page[..2], [0xff, 0xff]);
        assert!(page[2..2 + DATA_PAGE_BYTES].iter().all(|b| *b == 0));
        assert_eq!(page[2 + DATA_PAGE_BYTES], 0xfe);
        assert_eq!(lens.link.lock().unwrap().bulk, None);
    }

    #[test]
    fn power_starts_the_ready_handshake_and_moves_hold_the_line() {
        let (mut lens, pins) = lens();
        let mut h = TestHost::new();
        assert!(pins.lock().unwrap().input(14, 1));
        assert!(pins.lock().unwrap().input(11, 2) && !pins.lock().unwrap().input(11, 1));
        // lswatch drives bank 14 bit 0 high through masked register 1.
        let gpio = &mut fujimod_emulator_ip::socionext::gpio::Gpio::new(0xfff0_c000, pins.clone())
            .unwrap();
        write(gpio, &mut h, 0xfff0_c000 + 14 * 0x40 + 4, 0x0001_0001);
        advance(&mut lens, &mut h, 10);
        assert_eq!(lens.next_deadline(10), Some(20));
        advance(&mut lens, &mut h, 110);
        assert!(!pins.lock().unwrap().input(14, 1));
        advance(&mut lens, &mut h, 1110);
        assert!(pins.lock().unwrap().input(14, 1));
        transfer(&mut lens, &mut h, seal(0x56 << 6));
        assert!(!pins.lock().unwrap().input(14, 1));
        advance(&mut lens, &mut h, 1160);
        assert!(pins.lock().unwrap().input(14, 1));
        assert_eq!(lens.line.drives, 1);
    }

    /// Send focus destination `position` and read the position the reply
    /// carries. The reply to a message frame leaves two frames later.
    fn focus(lens: &mut LensPort, h: &mut TestHost, position: u16) -> u16 {
        let packet = seal(u32::from(position) << 16 | FOCUS_DRIVE << 6);
        // A message frame, the acknowledge frame the body sends back, the next
        // message frame that returns the reply, then the frame that acknowledges
        // the lens's answer so the next command starts clean.
        transfer(lens, h, packet);
        transfer(lens, h, seal(ACK));
        let reply = transfer(lens, h, 0);
        transfer(lens, h, seal(ACK));
        assert_eq!(command(reply), FOCUS_DRIVE);
        (reply >> 16) as u16
    }

    #[test]
    fn a_disabled_twin_keeps_the_declared_drive_delay_and_the_element_still() {
        let (mut lens, pins) = lens();
        let mut h = TestHost::new();
        power_on(&mut lens, &mut h, &pins);
        // The profile answers 0x56 with 0; the reply is unchanged.
        assert_eq!(focus(&mut lens, &mut h, 400), 0);
        let drive = lens.timing.drive;
        assert_eq!(lens.line.drive_until, Some(1110 + drive));
        assert_eq!(lens.line.actuator, FocusActuator::default());
        advance(&mut lens, &mut h, 1110 + drive);
        assert_eq!(lens.line.actuator.actual_pos, 0);
        assert_eq!(lens.twin.lock().unwrap().lens_moves, 0);
    }

    #[test]
    fn an_enabled_focus_drive_moves_at_its_slew_rate_and_bridges_backlash() {
        let (mut lens, pins) = lens();
        let mut h = TestHost::new();
        lens.configure_af_twin(true, 300, 100.0, 15, 12);
        // This timeline counts one tick per millisecond, not the board rate.
        lens.line.actuator.ticks_per_ms = 1;
        power_on(&mut lens, &mut h, &pins);
        // 300 steps at 15 steps per tick: twenty ticks. The element starts at
        // rest, so the first move spends no direction-reversal play.
        assert_eq!(focus(&mut lens, &mut h, 300), 0);
        assert_eq!(lens.line.actuator.target_pos, 300);
        assert_eq!(lens.line.drive_until, Some(1110 + 20));
        assert_eq!(lens.twin.lock().unwrap().lens_moves, 1);
        // Halfway the encoder has moved 150 steps and the element with it.
        advance(&mut lens, &mut h, 1120);
        assert_eq!(lens.line.actuator.reported_pos, 150);
        assert_eq!(lens.line.actuator.actual_pos, 150);
        assert_eq!(lens.twin.lock().unwrap().lens_pos, 150);
        advance(&mut lens, &mut h, 1130);
        assert_eq!(lens.line.actuator.actual_pos, 300);
        assert!(pins.lock().unwrap().input(14, 1));
        // The reply now carries the reported position.
        assert_eq!(focus(&mut lens, &mut h, 100), 300);
        // Reversing spends twelve steps of play: the encoder reaches 100 while
        // the element settles at 112.
        advance(&mut lens, &mut h, 1130 + 14);
        assert_eq!(lens.line.actuator.reported_pos, 100);
        assert_eq!(lens.line.actuator.actual_pos, 112);
        assert_eq!(lens.line.actuator.last_dir, -1);
        assert_eq!(lens.twin.lock().unwrap().lens_pos, 112);
        // A further move the same way carries the element on at once.
        assert_eq!(focus(&mut lens, &mut h, 40), 100);
        advance(&mut lens, &mut h, 1130 + 14 + 4);
        assert_eq!(lens.line.actuator.reported_pos, 40);
        assert_eq!(lens.line.actuator.actual_pos, 52);
    }

    #[test]
    fn a_checkpoint_mid_move_restores_the_element_and_its_play() {
        let (mut lens, pins) = lens();
        let mut h = TestHost::new();
        lens.configure_af_twin(true, 300, 100.0, 15, 12);
        // This timeline counts one tick per millisecond, not the board rate.
        lens.line.actuator.ticks_per_ms = 1;
        power_on(&mut lens, &mut h, &pins);
        focus(&mut lens, &mut h, 300);
        advance(&mut lens, &mut h, 1120);
        let middle = lens.line.actuator.clone();
        assert!(middle.actual_pos > 0 && middle.actual_pos < 300);
        let saved = lens.checkpoint().unwrap();
        advance(&mut lens, &mut h, 1130);
        assert_eq!(lens.line.actuator.actual_pos, 300);
        lens.restore_checkpoint(&saved).unwrap();
        assert_eq!(lens.line.actuator, middle);
        // The published optical position follows the restored element.
        assert_eq!(lens.twin.lock().unwrap().lens_pos, middle.actual_pos);
        // Replaying the rest of the move reaches the same end.
        advance(&mut lens, &mut h, 1130);
        assert_eq!(lens.line.actuator.actual_pos, 300);
        assert_eq!(lens.line.actuator.reported_pos, 300);
        // An inert element is left out of the checkpoint, so a stock lens keeps
        // the stock checkpoint bytes; a moving one is carried.
        let (stock, _) = self::lens();
        let plain = serde_json::to_value(&stock.line).unwrap();
        assert!(plain.get("actuator").is_none());
        // A payload written before the element existed still decodes.
        let older: Line = serde_json::from_value(plain).unwrap();
        assert_eq!(older.actuator, FocusActuator::default());
        assert!(serde_json::to_value(&lens.line).unwrap().get("actuator").is_some());
    }

    #[test]
    fn the_coupled_twin_moves_the_phase_curve_and_closes_the_focus_error() {
        use crate::blocks::{Block, Job, LINE_GROUP_BASE, Work};
        const OUTPUT: usize = 0x1000;
        const SAMPLES: usize = 0x5c;
        let (mut lens, pins) = lens();
        let mut h = TestHost::new();
        // 640 steps of focus error at 64 steps per phase bin: ten bins.
        lens.configure_af_twin(true, 640, 64.0, 15, 0);
        // This timeline counts one tick per millisecond, not the board rate.
        lens.line.actuator.ticks_per_ms = 1;
        let twin = lens.twin.clone();
        power_on(&mut lens, &mut h, &pins);
        let mut unit = Block::new(LINE_GROUP_BASE, 0x1000, vec![(0, 1)], None)
            .unwrap()
            .with_job(Job {
                start: (4, 1),
                status: Some((0x108, 1)),
                stop: None,
                irq: 123,
                ticks: 10,
            })
            .unwrap()
            .with_strobe_start()
            .unwrap()
            .with_work(Work::LineGroupCurves)
            .unwrap()
            .with_af_twin(twin.clone())
            .unwrap();
        let mut host = TestHost::new();
        let run = |unit: &mut Block, host: &mut TestHost| {
            write(unit, host, LINE_GROUP_BASE + 0x18, OUTPUT as u32);
            write(unit, host, LINE_GROUP_BASE + 4, 1 << 16);
            write(unit, host, LINE_GROUP_BASE + 4, 1 << 16 | 1);
            advance(unit, host, host.now + 10);
            write(unit, host, LINE_GROUP_BASE + 0x108, 1);
            let block = OUTPUT..OUTPUT + 0x200;
            let word = |sample: usize| {
                u32::from_le_bytes(
                    host.ram[block.start + SAMPLES + sample * 4..][..4]
                        .try_into()
                        .unwrap(),
                )
            };
            (0..50).min_by_key(|&sample| word(sample)).unwrap()
        };
        // The minimum sits ten bins right of the zero-shift centre.
        assert_eq!(run(&mut unit, &mut host), 35);
        let telemetry = lens.af_twin_json();
        assert_eq!(telemetry["pdaf_jobs"].as_u64(), Some(1));
        assert_eq!(telemetry["last_k_star"].as_f64(), Some(35.0));
        assert_eq!(telemetry["last_focus_err"].as_i64(), Some(640));
        // Driving the element onto the subject closes the error: the minimum
        // returns to the centre and the telemetry follows.
        assert_eq!(focus(&mut lens, &mut h, 640), 0);
        advance(&mut lens, &mut h, 1110 + 43);
        assert_eq!(twin.lock().unwrap().lens_pos, 640);
        assert_eq!(run(&mut unit, &mut host), 25);
        let telemetry = lens.af_twin_json();
        assert_eq!(telemetry["pdaf_jobs"].as_u64(), Some(2));
        assert_eq!(telemetry["last_k_star"].as_f64(), Some(25.0));
        assert_eq!(telemetry["last_focus_err"].as_i64(), Some(0));
        assert_eq!(telemetry["lens_moves"].as_u64(), Some(1));
        // The stopped-board diagnostics carry the same telemetry.
        let state = lens.diagnostic_state();
        assert_eq!(state["twin"]["enabled"].as_bool(), Some(true));
        assert_eq!(state["twin"]["pdaf_jobs"].as_u64(), Some(2));
    }

    #[test]
    fn a_checkpoint_restores_the_shared_twin_state() {
        use crate::af_twin::{BIN_Q8, PdafCurveConfig, SecondaryMinimum};
        let (mut lens, _) = lens();
        lens.configure_af_twin(true, 640, 64.0, 15, 0);
        {
            let mut twin = lens.twin.lock().unwrap();
            twin.curve.noise_amp = 7;
            twin.curve.noise_seed = 42;
            twin.curve.secondary = Some(SecondaryMinimum {
                shift_q8: 10 * BIN_Q8,
                depth: 500,
                width_bins: 2,
            });
            twin.pdaf_jobs = 3;
        }
        let shared = lens.twin.clone();
        let saved = lens.checkpoint().unwrap();
        let saved_json = lens.save();
        lens.configure_af_twin(true, 1280, 32.0, 15, 0);
        lens.twin.lock().unwrap().curve = PdafCurveConfig::default();
        assert_eq!(lens.twin.lock().unwrap().subject_pos, 1280);
        lens.restore_checkpoint(&saved).unwrap();
        // The contents move; the shared handle the scheduler holds does not.
        assert!(Arc::ptr_eq(&shared, &lens.twin));
        {
            let twin = lens.twin.lock().unwrap();
            assert_eq!(twin.subject_pos, 640);
            assert_eq!(twin.steps_per_bin, 64.0);
            assert!(twin.enabled);
            assert_eq!(twin.curve.noise_amp, 7);
            assert_eq!(twin.curve.noise_seed, 42);
            assert_eq!(
                twin.curve.secondary.as_ref().map(|s| s.depth),
                Some(500)
            );
            assert_eq!(twin.pdaf_jobs, 3);
        }
        // A fresh port restores the same twin state.
        let (mut fresh, _) = self::lens();
        fresh.restore_checkpoint(&saved).unwrap();
        assert_eq!(fresh.twin.lock().unwrap().subject_pos, 640);
        assert_eq!(fresh.twin.lock().unwrap().curve.noise_seed, 42);
        // The JSON save/restore path carries the twin the same way.
        lens.twin.lock().unwrap().subject_pos = 999;
        lens.restore(&saved_json).unwrap();
        assert_eq!(lens.twin.lock().unwrap().subject_pos, 640);
        assert_eq!(lens.twin.lock().unwrap().curve.noise_seed, 42);
    }

    #[test]
    fn the_default_actuator_uses_the_48_megahertz_board_timebase() {
        assert_eq!(FocusActuator::default().ticks_per_ms, 48_000);
    }

    #[test]
    fn advancing_in_fine_steps_moves_the_same_distance_as_one_advance() {
        fn actuator() -> FocusActuator {
            FocusActuator {
                ticks_per_ms: 48_000,
                slew_steps_per_ms: 15,
                ..FocusActuator::default()
            }
        }
        let mut coarse = actuator();
        coarse.drive(15, 0);
        coarse.advance(48_000);
        assert_eq!(coarse.reported_pos, 15);
        assert_eq!(coarse.actual_pos, 15);
        let mut fine = actuator();
        fine.drive(15, 0);
        for step in 1..=48 {
            fine.advance(step * 1_000);
        }
        assert_eq!(fine.reported_pos, 15);
        assert_eq!(fine.actual_pos, 15);
        let mut finest = actuator();
        finest.drive(15, 0);
        for tick in 1..=48_000 {
            finest.advance(tick);
        }
        assert_eq!(finest.reported_pos, 15);
        assert_eq!(finest.actual_pos, 15);
        assert_eq!(finest, coarse);
    }

    #[test]
    fn a_checkpoint_mid_slew_keeps_the_fractional_step_progress() {
        let mut actuator = FocusActuator {
            ticks_per_ms: 48_000,
            slew_steps_per_ms: 15,
            ..FocusActuator::default()
        };
        actuator.drive(1_000, 0);
        for step in 1..=24 {
            actuator.advance(step * 1_000);
        }
        // 24,000 ticks at 15 steps per millisecond is seven and a half steps.
        assert_eq!(actuator.reported_pos, 7);
        let mut restored: FocusActuator =
            serde_json::from_value(serde_json::to_value(&actuator).unwrap()).unwrap();
        for step in 25..=48 {
            actuator.advance(step * 1_000);
            restored.advance(step * 1_000);
        }
        assert_eq!(actuator.reported_pos, 15);
        assert_eq!(restored, actuator);
    }

    #[test]
    fn checkpoint_restores_the_link_shared_with_the_dma_source_in_place() {
        use fujimod_emulator_devices::test_host::assert_exact_restore;
        let (mut lens, _) = lens();
        let mut h = TestHost::new();
        write(&mut lens, &mut h, BASE + ENABLE, 1);
        assert_eq!(transfer(&mut lens, &mut h, seal(0x20 << 6)), 0);
        assert_eq!(transfer(&mut lens, &mut h, 0x0800_8832), 0x0800_8832);
        let link = data(&lens);
        let saved = assert_exact_restore(&mut lens, |d| {
            let mut h = TestHost::new();
            write(d, &mut h, BASE + ENABLE, 1);
            advance(d, &mut h, 5000);
        });
        // The source handle still reaches the restored link.
        assert!(Arc::ptr_eq(&link.link, &lens.link));
        let (other, _) = self::lens();
        other.validate_checkpoint(&saved).unwrap();
        let mut slower = self::lens().0;
        slower.timing.poll = 7;
        assert!(slower.validate_checkpoint(&saved).is_err());
    }
}
