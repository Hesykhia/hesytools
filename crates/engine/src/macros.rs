//! Macros: the step model, turning recorded input into steps, and playback.
//!
//! The recorder captures raw hook events; [`events_to_steps`] then turns them
//! into something a person can read and edit: a key tapped and released
//! becomes one "Press E" step instead of a down/up pair, mouse movement
//! becomes a single path step, and the gaps between actions become waits.

use crate::capture::Region;
use crate::hooks::{InputEvent, InputKind};
use crate::input;
use crate::keys::{Key, MouseButton};
use crate::timer::Waiter;
use crate::watch::{Condition, Watcher};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PressAction {
    /// Down, hold, up.
    #[default]
    Tap,
    /// Press and keep holding (released by a later `Up` or when playback ends).
    Down,
    Up,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct PathPoint {
    /// Milliseconds since the start of the path.
    pub t: f64,
    pub x: i32,
    pub y: i32,
}

fn default_hold() -> f64 {
    30.0
}

fn default_poll() -> f64 {
    100.0
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum OnTimeout {
    /// Carry on with the next step.
    #[default]
    Continue,
    /// Stop the whole macro.
    Stop,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Step {
    #[serde(rename_all = "camelCase")]
    Key {
        key: Key,
        #[serde(default)]
        action: PressAction,
        #[serde(default = "default_hold")]
        hold_ms: f64,
    },
    #[serde(rename_all = "camelCase")]
    Click {
        button: MouseButton,
        #[serde(default)]
        action: PressAction,
        #[serde(default = "default_hold")]
        hold_ms: f64,
        /// Move here first; `None` clicks wherever the cursor is.
        #[serde(default)]
        at: Option<(i32, i32)>,
        /// Click where the last screen check (wait for / if / repeat until)
        /// found its image or colour, instead of `at`.
        #[serde(default)]
        at_found: bool,
    },
    Move { x: i32, y: i32 },
    /// Recorded mouse movement, replayed with its original timing.
    Path { points: Vec<PathPoint> },
    /// `amount` in wheel units: 120 = one notch, positive = up/right.
    Scroll {
        amount: i32,
        #[serde(default)]
        horizontal: bool,
    },
    Wait { ms: f64 },
    /// Wait a random time between the two, so timing isn't robotic.
    #[serde(rename_all = "camelCase")]
    RandomWait { min_ms: f64, max_ms: f64 },
    /// Types text as Unicode characters (great for chat and forms; some
    /// games only accept real keys, so use Key steps there).
    Text { text: String },
    /// Runs `steps` `times` times; 0 = forever.
    Repeat { times: u32, steps: Vec<Step> },
    /// Pause until something shows up on screen (text, a number, a colour).
    #[serde(rename_all = "camelCase")]
    WaitFor {
        region: Region,
        condition: Condition,
        /// Give up after this long; 0 = wait forever.
        #[serde(default)]
        timeout_ms: f64,
        #[serde(default = "default_poll")]
        poll_ms: f64,
        #[serde(default)]
        on_timeout: OnTimeout,
        /// Only look at this app's window (region is then relative to it).
        #[serde(default)]
        window: Option<crate::window::WindowTarget>,
    },
    /// Check the screen once: run `then` if it matches, else `otherwise`.
    If {
        region: Region,
        #[serde(default)]
        window: Option<crate::window::WindowTarget>,
        condition: Condition,
        #[serde(default)]
        then: Vec<Step>,
        #[serde(default)]
        otherwise: Vec<Step>,
    },
    /// Run `steps` over and over until the screen matches (checked before
    /// each round). `max` rounds at most; 0 = no limit.
    #[serde(rename_all = "camelCase")]
    RepeatUntil {
        region: Region,
        #[serde(default)]
        window: Option<crate::window::WindowTarget>,
        condition: Condition,
        steps: Vec<Step>,
        #[serde(default)]
        max: u32,
    },
    /// Play another saved macro here, then carry on.
    #[serde(rename_all = "camelCase")]
    RunMacro { macro_id: String },
    /// End the macro here (normally inside an If).
    Stop,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Macro {
    pub id: String,
    pub name: String,
    pub steps: Vec<Step>,
    /// Playback speed multiplier (2.0 = twice as fast).
    pub speed: f64,
    /// Times to run the whole macro; 0 = until stopped.
    pub repeat: u32,
    pub hotkey: Option<crate::hotkey::Hotkey>,
    /// Only send input while this app is in front (and, for mouse steps,
    /// under the pointer); otherwise wait for it.
    pub only_in: Option<crate::window::WindowTarget>,
    /// With `only_in`: instead of waiting while that app is behind, bring it
    /// to the front for the steps that need it, then hand focus and the
    /// cursor back.
    pub bring_forward: bool,
    /// Unix millis, for sorting.
    pub updated_at: u64,
}

impl Default for Macro {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: "Untitled macro".into(),
            steps: Vec::new(),
            speed: 1.0,
            repeat: 1,
            hotkey: None,
            only_in: None,
            bring_forward: false,
            updated_at: 0,
        }
    }
}

impl Macro {
    /// Duration of one run at speed 1.0, ignoring infinite repeats.
    pub fn duration_ms(&self) -> f64 {
        fn dur(steps: &[Step]) -> f64 {
            steps
                .iter()
                .map(|s| match s {
                    Step::Wait { ms } => *ms,
                    Step::Key { action: PressAction::Tap, hold_ms, .. } => *hold_ms,
                    Step::Click { action: PressAction::Tap, hold_ms, .. } => *hold_ms,
                    Step::Path { points } => points.last().map_or(0.0, |p| p.t),
                    Step::Repeat { times, steps } => dur(steps) * (*times).max(1) as f64,
                    Step::RandomWait { min_ms, max_ms } => (min_ms + max_ms) / 2.0,
                    Step::If { then, .. } => dur(then),
                    // Screen waits take as long as the screen takes: not counted.
                    _ => 0.0,
                })
                .sum()
        }
        dur(&self.steps)
    }
}

// ── Recording → steps ───────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RecordOptions {
    /// Record mouse movement between clicks as path steps.
    pub record_moves: bool,
    /// Waits shorter than this are dropped (merged into the next action).
    pub min_wait_ms: f64,
}

impl Default for RecordOptions {
    fn default() -> Self {
        Self { record_moves: false, min_wait_ms: 1.0 }
    }
}

/// Points closer together than this in time and space are thinned out.
const PATH_MIN_DT_MS: f64 = 8.0;
const PATH_MIN_DIST: i32 = 2;
/// Wheel events this close together merge into one scroll step.
const SCROLL_MERGE_MS: f64 = 60.0;

pub fn events_to_steps(events: &[InputEvent], opts: &RecordOptions) -> Vec<Step> {
    let mut raw: Vec<(Instant, Step)> = Vec::new();
    let mut keys_down = HashSet::new();
    let mut buttons_down = HashSet::new();
    let mut path: Vec<(Instant, i32, i32)> = Vec::new();

    let flush_path = |path: &mut Vec<(Instant, i32, i32)>, raw: &mut Vec<(Instant, Step)>| {
        if path.is_empty() {
            return;
        }
        let t0 = path[0].0;
        let step = if path.len() == 1 {
            Step::Move { x: path[0].1, y: path[0].2 }
        } else {
            Step::Path {
                points: path
                    .iter()
                    .map(|(t, x, y)| PathPoint { t: ms_between(t0, *t), x: *x, y: *y })
                    .collect(),
            }
        };
        raw.push((t0, step));
        path.clear();
    };

    for ev in events.iter().filter(|e| !e.ours) {
        match ev.kind {
            InputKind::Move => {
                if !opts.record_moves {
                    continue;
                }
                if let Some(&(lt, lx, ly)) = path.last() {
                    let close = (ev.x - lx).abs() < PATH_MIN_DIST && (ev.y - ly).abs() < PATH_MIN_DIST;
                    if close || ms_between(lt, ev.at) < PATH_MIN_DT_MS {
                        continue;
                    }
                }
                path.push((ev.at, ev.x, ev.y));
            }
            InputKind::Key { key, down, .. } => {
                flush_path(&mut path, &mut raw);
                // Windows repeats keydown while a key is held; keep the first.
                if down && !keys_down.insert(key) {
                    continue;
                }
                // A release for a key held before recording started.
                if !down && !keys_down.remove(&key) {
                    continue;
                }
                let action = if down { PressAction::Down } else { PressAction::Up };
                raw.push((ev.at, Step::Key { key, action, hold_ms: 0.0 }));
            }
            InputKind::Button { button, down } => {
                flush_path(&mut path, &mut raw);
                if down {
                    buttons_down.insert(button);
                } else if !buttons_down.remove(&button) {
                    continue;
                }
                let action = if down { PressAction::Down } else { PressAction::Up };
                raw.push((ev.at, Step::Click { button, action, hold_ms: 0.0, at: Some((ev.x, ev.y)), at_found: false }));
            }
            InputKind::Wheel { amount, horizontal } => {
                flush_path(&mut path, &mut raw);
                if let Some((t, Step::Scroll { amount: a, horizontal: h })) = raw.last_mut() {
                    if *h == horizontal && a.signum() == amount.signum() && ms_between(*t, ev.at) < SCROLL_MERGE_MS {
                        *a += amount;
                        *t = ev.at;
                        continue;
                    }
                }
                raw.push((ev.at, Step::Scroll { amount, horizontal }));
            }
        }
    }
    flush_path(&mut path, &mut raw);

    // Insert waits between actions. A path's "time" is its start, so the
    // wait after it must account for how long the path itself lasts.
    let mut steps = Vec::new();
    let mut prev_end: Option<Instant> = None;
    for (t, step) in raw {
        if let Some(p) = prev_end {
            let gap = ms_between(p, t);
            if gap >= opts.min_wait_ms {
                steps.push(Step::Wait { ms: gap.round() });
            }
        }
        prev_end = Some(match &step {
            Step::Path { points } => t + Duration::from_secs_f64(points.last().map_or(0.0, |p| p.t) / 1000.0),
            _ => t,
        });
        steps.push(step);
    }
    let mut steps = merge_taps(steps);
    // The stop hotkey's modifier (Ctrl of Ctrl+F9) lands at the very end.
    let trailing_noise = |s: &Step| match s {
        Step::Wait { .. } => true,
        Step::Key { action: PressAction::Down, key, .. } => key.modifier().is_some(),
        _ => false,
    };
    while steps.last().is_some_and(trailing_noise) {
        steps.pop();
    }
    steps
}

/// `Down X, (Wait), Up X` → `Tap X` holding for the wait. Holds that span
/// other actions (W held while clicking) stay as separate Down/Up steps.
pub(crate) fn merge_taps(steps: Vec<Step>) -> Vec<Step> {
    let mut out: Vec<Step> = Vec::with_capacity(steps.len());
    let mut i = 0;
    while i < steps.len() {
        let (hold, up_at) = match steps.get(i + 1) {
            Some(Step::Wait { ms }) => (*ms, i + 2),
            _ => (0.0, i + 1),
        };
        let merged = match (&steps[i], steps.get(up_at)) {
            (
                Step::Key { key, action: PressAction::Down, .. },
                Some(Step::Key { key: k2, action: PressAction::Up, .. }),
            ) if key == k2 => Some(Step::Key { key: *key, action: PressAction::Tap, hold_ms: hold }),
            (
                Step::Click { button, action: PressAction::Down, at, .. },
                Some(Step::Click { button: b2, action: PressAction::Up, .. }),
            ) if button == b2 => Some(Step::Click { button: *button, action: PressAction::Tap, hold_ms: hold, at: *at, at_found: false }),
            _ => None,
        };
        match merged {
            Some(s) => {
                out.push(s);
                i = up_at + 1;
            }
            None => {
                out.push(steps[i].clone());
                i += 1;
            }
        }
    }
    out
}

fn ms_between(a: Instant, b: Instant) -> f64 {
    b.saturating_duration_since(a).as_secs_f64() * 1000.0
}

// ── Recorder ────────────────────────────────────────────────────────────────

/// Collects global input on a background thread until stopped.
pub struct Recorder {
    stop: crossbeam_channel::Sender<()>,
    thread: std::thread::JoinHandle<Vec<InputEvent>>,
    opts: RecordOptions,
}

/// How often the live view gets the macro-so-far while recording.
const PROGRESS_EVERY: Duration = Duration::from_millis(150);

impl Recorder {
    /// `keep(event)` decides which events are recorded (e.g. drop clicks on
    /// our own window, or the hotkey that stops recording).
    /// `on_progress(steps)` receives the macro-so-far whenever something new
    /// was recorded (at most every 150ms), for the live view.
    pub fn start(
        opts: RecordOptions,
        keep: impl Fn(&InputEvent) -> bool + Send + 'static,
        mut on_progress: impl FnMut(&[Step]) + Send + 'static,
    ) -> Self {
        let rx = crate::hooks::subscribe(opts.record_moves);
        let (stop, stop_rx) = crossbeam_channel::bounded::<()>(1);
        let thread = std::thread::Builder::new()
            .name("recorder".into())
            .spawn(move || {
                let mut events = Vec::new();
                let mut dirty = false;
                let mut last_progress = Instant::now();
                loop {
                    crossbeam_channel::select! {
                        recv(rx) -> ev => match ev {
                            Ok(ev) if !ev.ours && keep(&ev) => {
                                events.push(ev);
                                dirty = true;
                            }
                            Ok(_) => {}
                            Err(_) => break,
                        },
                        recv(stop_rx) -> _ => break,
                        default(PROGRESS_EVERY) => {}
                    }
                    if dirty && last_progress.elapsed() >= PROGRESS_EVERY {
                        on_progress(&events_to_steps(&events, &opts));
                        dirty = false;
                        last_progress = Instant::now();
                    }
                }
                events
            })
            .expect("spawn recorder");
        Self { stop, thread, opts }
    }

    pub fn stop(self) -> Vec<Step> {
        let _ = self.stop.send(());
        let events = self.thread.join().unwrap_or_default();
        events_to_steps(&events, &self.opts)
    }
}

// ── Playback ────────────────────────────────────────────────────────────────

/// While set, every playing macro holds still (a screen watch paused it).
static PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Pause or resume every playing macro. Waits freeze where they are and keys
/// or buttons a macro is holding are let go, then pressed again on resume.
pub fn set_paused(on: bool) {
    PAUSED.store(on, std::sync::atomic::Ordering::SeqCst);
}

pub fn is_paused() -> bool {
    PAUSED.load(std::sync::atomic::Ordering::SeqCst)
}

/// How often a paused macro checks whether it may carry on.
const PAUSE_POLL: Duration = Duration::from_millis(20);
/// After bringing an app forward, before sending it anything.
const FOCUS_SETTLE: Duration = Duration::from_millis(80);
/// Waits at least this long hand focus back first.
const GIVE_BACK_AFTER: Duration = Duration::from_millis(300);
/// Longest stretch an app is kept in front; then the user gets a turn.
const BORROW_MAX: Duration = Duration::from_millis(2500);
const BORROW_BREATHER: Duration = Duration::from_millis(400);
/// How long each step keeps the user's input held back. Renewed every step,
/// so it only runs out if playback stalls or crashes.
const HOLD_LEASE: Duration = Duration::from_millis(3000);
const BORROW_RETRY: Duration = Duration::from_millis(500);
/// Longest wait for the user to let go of the left button or a modifier
/// before an app is brought forward.
const MODS_PATIENCE: Duration = Duration::from_millis(1500);
/// Pause between landing on a click spot and pressing: about two frames at
/// 60 fps, so the game has seen the cursor arrive.
const CLICK_SETTLE: Duration = Duration::from_millis(35);
/// Waits are sliced this fine so a pause lands quickly even mid-wait.
const WAIT_SLICE: Duration = Duration::from_millis(25);

/// Plays a macro on the calling thread until it finishes or `waiter` is
/// cancelled. `on_step(index, iteration)` fires as each top-level step starts.
/// Anything still held down is released at the end, no matter what.
pub fn play(m: &Macro, waiter: &Waiter, on_step: impl FnMut(usize, u32)) -> PlayResult {
    play_with(m, waiter, on_step, |_| {}, &|_| None)
}

/// `play`, plus `on_wait(true/false)` as it starts and stops waiting for the
/// macro's "only in" app, and `resolve` to find macros for Run macro steps.
pub fn play_with(
    m: &Macro,
    waiter: &Waiter,
    mut on_step: impl FnMut(usize, u32),
    mut on_wait: impl FnMut(bool),
    resolve: &dyn Fn(&str) -> Option<Macro>,
) -> PlayResult {
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    let mut p = Player {
        waiter,
        lock: m.only_in.clone().map(crate::applock::AppLock::new),
        bring_forward: m.bring_forward && m.only_in.is_some(),
        borrow: None,
        on_wait: &mut on_wait,
        resolve,
        depth: 0,
        found: None,
        stopped: false,
        rng: seed | 1,
        speed: m.speed.clamp(0.05, 20.0),
        held_keys: HashSet::new(),
        held_buttons: HashSet::new(),
        blocked: 0,
        error: None,
    };
    let mut iteration = 0u32;
    let finished = loop {
        if m.repeat != 0 && iteration >= m.repeat {
            break true;
        }
        let ok = m.steps.iter().enumerate().all(|(i, s)| {
            on_step(i, iteration);
            p.run(s)
        });
        if p.stopped {
            break true;
        }
        if !ok {
            break false;
        }
        iteration += 1;
        // An empty forever-macro would spin; give it a breather.
        if m.steps.is_empty() && !p.wait(Duration::from_millis(50)) {
            break false;
        }
    };
    p.release_all();
    p.give_back();
    PlayResult { finished, iterations: iteration, blocked: p.blocked, error: p.error }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayResult {
    /// False if stopped early.
    pub finished: bool,
    pub iterations: u32,
    pub blocked: u64,
    /// Why playback stopped on its own, if it did (e.g. a screen wait timed out).
    pub error: Option<String>,
}

/// What a step is about to send, for the "only in" check.
#[derive(Clone, Copy)]
enum Sends {
    Nothing,
    Keys,
    /// Mouse input at this point, or at the cursor.
    MouseAt(Option<(i32, i32)>),
}

/// The app was brought forward for some steps; where to hand back to.
struct Borrow {
    prev: isize,
    cursor: (i32, i32),
    since: Instant,
}

struct Player<'a> {
    waiter: &'a Waiter,
    lock: Option<crate::applock::AppLock>,
    bring_forward: bool,
    borrow: Option<Borrow>,
    on_wait: &'a mut dyn FnMut(bool),
    /// Looks up a saved macro for Run macro steps.
    resolve: &'a dyn Fn(&str) -> Option<Macro>,
    /// Run macro nesting, to catch macros that call each other forever.
    depth: u32,
    /// Where the latest screen check found its image/colour.
    found: Option<(i32, i32)>,
    /// A Stop step ran: end quietly, as finished.
    stopped: bool,
    rng: u64,
    speed: f64,
    held_keys: HashSet<Key>,
    held_buttons: HashSet<MouseButton>,
    blocked: u64,
    error: Option<String>,
}

impl Player<'_> {
    fn scaled(&self, ms: f64) -> Duration {
        Duration::from_secs_f64((ms / self.speed).max(0.0) / 1000.0)
    }

    fn wait(&mut self, d: Duration) -> bool {
        if d.is_zero() {
            return !self.waiter.is_cancelled();
        }
        if d >= GIVE_BACK_AFTER && self.nothing_held() {
            self.give_back();
        }
        // Count only time spent unpaused, so a 10 s wait is still 10 s of
        // waiting once it resumes.
        let mut left = d;
        loop {
            // Something held down mustn't stay down in another app.
            let holding = !self.held_keys.is_empty() || !self.held_buttons.is_empty();
            if !self.hold(if holding { Sends::Keys } else { Sends::Nothing }) {
                return false;
            }
            let slice = left.min(WAIT_SLICE);
            if !self.waiter.wait(slice) {
                return false;
            }
            left -= slice;
            if left.is_zero() {
                return true;
            }
        }
    }

    /// 0..1, for random waits.
    fn random(&mut self) -> f64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 11) as f64 / (1u64 << 53) as f64
    }

    /// One screen check for If; remembers where it found its thing.
    fn look(&mut self, region: Region, window: &Option<crate::window::WindowTarget>, condition: &Condition) -> Result<bool, String> {
        let c = Watcher::new(region, condition.clone())?.in_window(window.clone()).check()?;
        if c.matched {
            self.found = Some(crate::watch::found_point(condition, &c, region));
        }
        Ok(c.matched)
    }

    /// Block while macros are paused. Returns false if cancelled meanwhile.
    fn hold_while_paused(&mut self) -> bool {
        self.hold(Sends::Nothing)
    }

    /// Is something stopping this step right now? (paused, or its app isn't
    /// in front / under the pointer)
    fn blocked(&self, sends: Sends) -> (bool, bool) {
        let lock_blocks = match (&self.lock, sends) {
            (Some(l), Sends::Keys) => !l.allows(None),
            (Some(l), Sends::MouseAt(at)) => !l.allows(Some(at.unwrap_or_else(input::cursor_pos))),
            _ => false,
        };
        (is_paused() || lock_blocks, lock_blocks)
    }

    /// Wait until nothing is stopping `sends`, letting go of held keys and
    /// buttons meanwhile. Returns false if cancelled.
    fn hold(&mut self, sends: Sends) -> bool {
        let (mut blocked, mut waiting_app) = self.blocked(sends);
        if !blocked {
            return true;
        }
        if is_paused() {
            self.give_back();
        }
        let mut last_try = Instant::now();
        if waiting_app && self.can_borrow(sends) {
            if !self.borrow_focus() {
                return false;
            }
            (blocked, waiting_app) = self.blocked(sends);
            if !blocked {
                return true;
            }
            last_try = Instant::now();
        }
        if waiting_app {
            (self.on_wait)(true);
        }
        let keys: Vec<_> = self.held_keys.iter().copied().collect();
        let buttons: Vec<_> = self.held_buttons.iter().copied().collect();
        for k in &keys {
            self.send(&[input::key_event(*k, false)]);
        }
        for b in &buttons {
            self.send(&[input::button_event(*b, false)]);
        }
        loop {
            let (blocked, app) = self.blocked(sends);
            if !blocked {
                break;
            }
            if app != waiting_app {
                waiting_app = app;
                (self.on_wait)(app);
            }
            if app && self.can_borrow(sends) && last_try.elapsed() >= BORROW_RETRY {
                last_try = Instant::now();
                if !self.borrow_focus() {
                    (self.on_wait)(false);
                    return false;
                }
                continue;
            }
            if !self.waiter.wait(PAUSE_POLL) {
                if waiting_app {
                    (self.on_wait)(false);
                }
                return false;
            }
        }
        if waiting_app {
            (self.on_wait)(false);
        }
        for k in &keys {
            self.send(&[input::key_event(*k, true)]);
        }
        for b in &buttons {
            self.send(&[input::button_event(*b, true)]);
        }
        true
    }

    fn nothing_held(&self) -> bool {
        self.held_keys.is_empty() && self.held_buttons.is_empty()
    }

    fn can_borrow(&self, sends: Sends) -> bool {
        self.bring_forward && !matches!(sends, Sends::Nothing) && !is_paused()
    }

    /// Bring the macro's app to the front for the coming steps, holding the
    /// user's own input back meanwhile. Waits first (briefly) while they hold
    /// the left button or a modifier, so a drag or shortcut isn't cut in half
    /// and Ctrl+key doesn't reach the game.
    /// Returns false if cancelled.
    fn borrow_focus(&mut self) -> bool {
        let Some(hwnd) = self.lock.as_ref().and_then(|l| crate::window::find(&l.target)) else {
            return true;
        };
        if self.borrow.is_none() {
            let since = Instant::now();
            while input::left_or_mods_down() && since.elapsed() < MODS_PATIENCE {
                if !self.waiter.wait(PAUSE_POLL) {
                    return false;
                }
            }
            let (prev, cursor) = (input::foreground_window(), input::cursor_pos());
            if !crate::window::bring_to_front(hwnd) {
                return true;
            }
            self.borrow = Some(Borrow { prev, cursor, since: Instant::now() });
        } else if !crate::window::bring_to_front(hwnd) {
            return true;
        }
        crate::hooks::hold_physical(Some(HOLD_LEASE));
        self.waiter.wait(FOCUS_SETTLE)
    }

    /// Hand focus and the cursor back to where the user was.
    fn give_back(&mut self) {
        let Some(b) = self.borrow.take() else { return };
        if b.prev != 0 && b.prev != input::foreground_window() {
            crate::window::bring_to_front(b.prev);
        }
        input::set_cursor(b.cursor.0, b.cursor.1);
        crate::hooks::hold_physical(None);
    }

    /// While borrowing: renew the input hold, or give the user a turn if
    /// the app has been in front a while. Returns false if cancelled.
    fn keep_borrow(&mut self) -> bool {
        let Some(b) = &self.borrow else { return true };
        if b.since.elapsed() >= BORROW_MAX && self.nothing_held() {
            self.give_back();
            return self.waiter.wait(BORROW_BREATHER);
        }
        crate::hooks::hold_physical(Some(HOLD_LEASE));
        true
    }

    fn send(&mut self, events: &[windows::Win32::UI::Input::KeyboardAndMouse::INPUT]) {
        if (input::send(events) as usize) < events.len() {
            self.blocked += 1;
        }
    }

    /// Returns false when cancelled.
    fn run(&mut self, step: &Step) -> bool {
        if !self.keep_borrow() {
            return false;
        }
        let sends = match step {
            Step::Key { .. } | Step::Text { .. } => Sends::Keys,
            Step::Click { at, at_found, .. } => Sends::MouseAt(if *at_found { self.found.or(*at) } else { *at }),
            Step::Scroll { .. } => Sends::MouseAt(None),
            Step::Move { x, y } => Sends::MouseAt(Some((*x, *y))),
            Step::Path { points } => Sends::MouseAt(points.first().map(|p| (p.x, p.y))),
            Step::Wait { .. }
            | Step::RandomWait { .. }
            | Step::WaitFor { .. }
            | Step::Repeat { .. }
            | Step::If { .. }
            | Step::RepeatUntil { .. }
            | Step::RunMacro { .. }
            | Step::Stop => Sends::Nothing,
        };
        if self.waiter.is_cancelled() || !self.hold(sends) {
            return false;
        }
        match step {
            Step::Key { key, action, hold_ms } => match action {
                PressAction::Tap => {
                    self.send(&[input::key_event(*key, true)]);
                    // A tap's short hold isn't pausable, so the key can't get
                    // stuck down for the length of a pause.
                    let ok = self.waiter.wait(self.scaled(*hold_ms));
                    self.send(&[input::key_event(*key, false)]);
                    ok
                }
                PressAction::Down => {
                    self.held_keys.insert(*key);
                    self.send(&[input::key_event(*key, true)]);
                    true
                }
                PressAction::Up => {
                    self.held_keys.remove(key);
                    self.send(&[input::key_event(*key, false)]);
                    true
                }
            },
            Step::Click { button, action, hold_ms, at, at_found } => {
                let at = if *at_found { self.found.or(*at) } else { *at };
                if let Some((x, y)) = at {
                    // Games (Roblox especially) only update which button is
                    // under the cursor on a frame where the mouse moved, so a
                    // jump-and-press in the same instant can hit nothing.
                    // Land with a 1px nudge, then give it a couple of frames.
                    self.send(&[input::move_abs_event(x + 1, y), input::move_abs_event(x, y)]);
                    if !self.waiter.wait(CLICK_SETTLE) {
                        return false;
                    }
                }
                match action {
                    PressAction::Tap => {
                        self.send(&[input::button_event(*button, true)]);
                        let ok = self.waiter.wait(self.scaled(*hold_ms));
                        self.send(&[input::button_event(*button, false)]);
                        ok
                    }
                    PressAction::Down => {
                        self.held_buttons.insert(*button);
                        self.send(&[input::button_event(*button, true)]);
                        true
                    }
                    PressAction::Up => {
                        self.held_buttons.remove(button);
                        self.send(&[input::button_event(*button, false)]);
                        true
                    }
                }
            }
            Step::Move { x, y } => {
                self.send(&[input::move_abs_event(*x, *y)]);
                true
            }
            Step::Path { points } => {
                let mut start = Instant::now();
                for pt in points {
                    if is_paused() {
                        let paused_at = Instant::now();
                        if !self.hold_while_paused() {
                            return false;
                        }
                        start += paused_at.elapsed();
                    }
                    if !self.waiter.wait_until(start + self.scaled(pt.t)) {
                        return false;
                    }
                    self.send(&[input::move_abs_event(pt.x, pt.y)]);
                }
                true
            }
            Step::Scroll { amount, horizontal } => {
                self.send(&[input::wheel_event(*amount, *horizontal)]);
                true
            }
            Step::Wait { ms } => self.wait(self.scaled(*ms)),
            Step::RandomWait { min_ms, max_ms } => {
                let (lo, hi) = (min_ms.min(*max_ms), min_ms.max(*max_ms));
                let ms = lo + (hi - lo) * self.random();
                self.wait(self.scaled(ms))
            }
            Step::If { region, window, condition, then, otherwise } => match self.look(*region, window, condition) {
                Ok(matched) => {
                    let branch = if matched { then } else { otherwise };
                    branch.iter().all(|s| self.run(s))
                }
                Err(e) => {
                    self.error = Some(e);
                    false
                }
            },
            Step::RepeatUntil { region, window, condition, steps, max } => {
                let mut w = match Watcher::new(*region, condition.clone()) {
                    Ok(w) => w.in_window(window.clone()),
                    Err(e) => {
                        self.error = Some(e);
                        return false;
                    }
                };
                let mut n = 0u32;
                loop {
                    match w.check() {
                        Ok(c) if c.matched => {
                            self.found = Some(crate::watch::found_point(condition, &c, *region));
                            return true;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            self.error = Some(e);
                            return false;
                        }
                    }
                    if *max > 0 && n >= *max {
                        return true;
                    }
                    if !steps.iter().all(|s| self.run(s)) {
                        return false;
                    }
                    n += 1;
                    if steps.is_empty() && !self.wait(Duration::from_millis(50)) {
                        return false;
                    }
                }
            }
            Step::RunMacro { macro_id } => {
                if self.depth >= 8 {
                    self.error = Some("Macros run each other in a loop".into());
                    return false;
                }
                let Some(inner) = (self.resolve)(macro_id) else {
                    self.error = Some("A Run macro step points at a macro that was deleted".into());
                    return false;
                };
                let speed = std::mem::replace(&mut self.speed, inner.speed.clamp(0.05, 20.0));
                self.depth += 1;
                let mut round = 0u32;
                let ok = loop {
                    if inner.repeat != 0 && round >= inner.repeat {
                        break true;
                    }
                    if !inner.steps.iter().all(|s| self.run(s)) {
                        break false;
                    }
                    round += 1;
                    if inner.steps.is_empty() && !self.wait(Duration::from_millis(50)) {
                        break false;
                    }
                };
                self.depth -= 1;
                self.speed = speed;
                ok
            }
            Step::Stop => {
                self.stopped = true;
                false
            }
            Step::Text { text } => {
                for unit in text.encode_utf16() {
                    self.send(&[input::unicode_event(unit, true), input::unicode_event(unit, false)]);
                    if !self.wait(Duration::from_millis(2)) {
                        return false;
                    }
                }
                true
            }
            Step::WaitFor { region, condition, timeout_ms, poll_ms, on_timeout, window } => {
                let mut w = match Watcher::new(*region, condition.clone()) {
                    Ok(w) => w.in_window(window.clone()),
                    Err(e) => {
                        self.error = Some(e);
                        return false;
                    }
                };
                let start = Instant::now();
                let mut first = true;
                // Polling isn't scaled by playback speed: the screen is the screen.
                let poll = Duration::from_secs_f64(poll_ms.clamp(16.0, 10_000.0) / 1000.0);
                loop {
                    if let Ok(c) = w.check() {
                        if c.matched {
                            self.found = Some(crate::watch::found_point(condition, &c, *region));
                            return true;
                        }
                    }
                    // Not there on the first look: hand focus back while waiting.
                    if std::mem::take(&mut first) && self.nothing_held() {
                        self.give_back();
                    }
                    if *timeout_ms > 0.0 && start.elapsed().as_secs_f64() * 1000.0 >= *timeout_ms {
                        if *on_timeout == OnTimeout::Stop {
                            self.error = Some("A screen wait timed out".into());
                            return false;
                        }
                        return true;
                    }
                    if !self.wait(poll) {
                        return false;
                    }
                }
            }
            Step::Repeat { times, steps } => {
                let mut n = 0;
                while *times == 0 || n < *times {
                    if !steps.iter().all(|s| self.run(s)) {
                        return false;
                    }
                    n += 1;
                    if steps.is_empty() && !self.wait(Duration::from_millis(50)) {
                        return false;
                    }
                }
                true
            }
        }
    }

    fn release_all(&mut self) {
        let keys: Vec<_> = self.held_keys.drain().collect();
        for k in keys {
            self.send(&[input::key_event(k, false)]);
        }
        let buttons: Vec<_> = self.held_buttons.drain().collect();
        for b in buttons {
            self.send(&[input::button_event(b, false)]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(base: Instant, ms: u64, kind: InputKind) -> InputEvent {
        InputEvent { kind, x: 100, y: 200, ours: false, foreign_injected: false, at: base + Duration::from_millis(ms) }
    }
    fn key(name: &str, down: bool) -> InputKind {
        InputKind::Key { key: Key::from_name(name).unwrap(), scan: 0, extended: false, down }
    }

    #[test]
    fn taps_become_single_steps_with_waits_between() {
        let t = Instant::now();
        let events = [
            ev(t, 0, key("E", true)),
            ev(t, 40, key("E", false)),
            ev(t, 540, InputKind::Button { button: MouseButton::Left, down: true }),
            ev(t, 560, InputKind::Button { button: MouseButton::Left, down: false }),
        ];
        let steps = events_to_steps(&events, &RecordOptions::default());
        assert_eq!(
            steps,
            vec![
                Step::Key { key: Key::from_name("E").unwrap(), action: PressAction::Tap, hold_ms: 40.0 },
                Step::Wait { ms: 500.0 },
                Step::Click { button: MouseButton::Left, action: PressAction::Tap, hold_ms: 20.0, at: Some((100, 200)), at_found: false },
            ]
        );
    }

    #[test]
    fn holds_spanning_other_actions_stay_split_and_repeats_are_ignored() {
        let t = Instant::now();
        let events = [
            ev(t, 0, key("W", true)),
            ev(t, 30, key("W", true)), // auto-repeat
            ev(t, 60, key("W", true)), // auto-repeat
            ev(t, 100, key("Space", true)),
            ev(t, 150, key("Space", false)),
            ev(t, 2000, key("W", false)),
        ];
        let steps = events_to_steps(&events, &RecordOptions::default());
        let w = Key::from_name("W").unwrap();
        assert_eq!(steps[0], Step::Key { key: w, action: PressAction::Down, hold_ms: 0.0 });
        assert_eq!(steps[1], Step::Wait { ms: 100.0 });
        assert!(matches!(steps[2], Step::Key { action: PressAction::Tap, hold_ms: 50.0, .. }));
        assert_eq!(steps[3], Step::Wait { ms: 1850.0 });
        assert_eq!(steps[4], Step::Key { key: w, action: PressAction::Up, hold_ms: 0.0 });
        assert_eq!(steps.len(), 5);
    }

    #[test]
    fn moves_collapse_into_one_path_and_our_events_are_skipped() {
        let t = Instant::now();
        let mut events: Vec<InputEvent> = (0..50)
            .map(|i| InputEvent { x: 100 + i * 3, y: 200, ..ev(t, i as u64 * 4, InputKind::Move) })
            .collect();
        events.push(InputEvent { ours: true, ..ev(t, 210, key("F24", true)) });
        events.push(ev(t, 300, key("E", true)));
        events.push(ev(t, 320, key("E", false)));
        let opts = RecordOptions { record_moves: true, ..Default::default() };
        let steps = events_to_steps(&events, &opts);
        let Step::Path { points } = &steps[0] else { panic!("{steps:?}") };
        // 4ms samples thinned to >= 8ms apart.
        assert!(points.len() < 30 && points.len() > 20, "{}", points.len());
        assert_eq!(points[0].t, 0.0);
        // Wait after the path is measured from the path's *end*.
        let Step::Wait { ms } = steps[1] else { panic!() };
        assert!((ms - (300.0 - points.last().unwrap().t)).abs() <= 1.0, "{ms}");
        assert!(matches!(steps[2], Step::Key { action: PressAction::Tap, .. }));
        assert_eq!(steps.len(), 3);
    }

    #[test]
    fn stray_releases_and_trailing_modifiers_are_dropped() {
        let t = Instant::now();
        let steps = events_to_steps(
            &[
                ev(t, 0, key("F9", false)), // the hotkey that started recording
                ev(t, 10, InputKind::Button { button: MouseButton::Left, down: false }),
                ev(t, 100, key("E", true)),
                ev(t, 130, key("E", false)),
                ev(t, 900, key("Ctrl", true)), // Ctrl of the Ctrl+F9 stop combo
            ],
            &RecordOptions::default(),
        );
        assert_eq!(steps, vec![Step::Key { key: Key::from_name("E").unwrap(), action: PressAction::Tap, hold_ms: 30.0 }]);
    }

    #[test]
    fn wheel_notches_merge() {
        let t = Instant::now();
        let w = |ms, a| ev(t, ms, InputKind::Wheel { amount: a, horizontal: false });
        let steps = events_to_steps(&[w(0, 120), w(20, 120), w(40, 120), w(500, -120)], &RecordOptions::default());
        assert_eq!(steps[0], Step::Scroll { amount: 360, horizontal: false });
        assert_eq!(steps[2], Step::Scroll { amount: -120, horizontal: false });
    }

    #[test]
    fn json_shape_is_stable() {
        let m = Macro {
            steps: vec![
                Step::Key { key: Key::from_name("E").unwrap(), action: PressAction::Tap, hold_ms: 30.0 },
                Step::Repeat { times: 3, steps: vec![Step::Wait { ms: 100.0 }] },
            ],
            ..Default::default()
        };
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.contains(r#"{"type":"key","key":"E","action":"tap","holdMs":30.0}"#), "{json}");
        assert_eq!(serde_json::from_str::<Macro>(&json).unwrap(), m);
        assert_eq!(m.duration_ms(), 330.0);
    }

    #[test]
    fn playback_stops_promptly_and_releases_held_keys() {
        // Only F24 (no physical key) so nothing is typed anywhere.
        let f24 = Key::from_name("F24").unwrap();
        let m = Macro {
            steps: vec![Step::Key { key: f24, action: PressAction::Down, hold_ms: 0.0 }, Step::Wait { ms: 10_000.0 }],
            ..Default::default()
        };
        let w = std::sync::Arc::new(Waiter::new().unwrap());
        let w2 = w.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            w2.cancel();
        });
        let t = Instant::now();
        let r = play(&m, &w, |_, _| {});
        assert!(!r.finished);
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    fn run(steps: Vec<Step>, lib: &[Macro]) -> (PlayResult, std::cell::RefCell<Vec<String>>, Duration) {
        let calls = std::cell::RefCell::new(Vec::new());
        let m = Macro { steps, repeat: 1, ..Default::default() };
        let w = Waiter::new().unwrap();
        let t = Instant::now();
        let resolve = |id: &str| {
            calls.borrow_mut().push(id.to_string());
            lib.iter().find(|m| m.id == id).cloned()
        };
        let r = play_with(&m, &w, |_, _| {}, |_| {}, &resolve);
        (r, calls, t.elapsed())
    }
    fn small_area() -> Region {
        Region { x: 0, y: 0, w: 8, h: 8 }
    }
    fn named(id: &str, steps: Vec<Step>) -> Macro {
        Macro { id: id.into(), steps, repeat: 1, ..Default::default() }
    }

    #[test]
    fn stop_step_ends_the_macro_as_finished() {
        let (r, _, took) = run(vec![Step::Stop, Step::Wait { ms: 5000.0 }], &[]);
        assert!(r.finished && r.error.is_none());
        assert!(took < Duration::from_millis(500));
    }

    #[test]
    fn if_takes_the_otherwise_branch_when_the_screen_doesnt_match() {
        // "Anything changes" never matches on its first look.
        let lib = [named("a", vec![]), named("b", vec![])];
        let step = Step::If {
            region: small_area(),
            window: None,
            condition: Condition::Changes,
            then: vec![Step::RunMacro { macro_id: "a".into() }],
            otherwise: vec![Step::RunMacro { macro_id: "b".into() }],
        };
        let (r, calls, _) = run(vec![step], &lib);
        assert!(r.finished);
        assert_eq!(*calls.borrow(), ["b"]);
    }

    #[test]
    fn repeat_until_stops_at_its_limit() {
        let lib = [named("a", vec![])];
        let step = Step::RepeatUntil {
            region: small_area(),
            window: None,
            condition: Condition::TextAppears { text: "never-on-screen-xyz".into(), digits_after: None },
            steps: vec![Step::RunMacro { macro_id: "a".into() }],
            max: 3,
        };
        let (r, calls, _) = run(vec![step], &lib);
        assert!(r.finished, "{:?}", r.error);
        assert_eq!(calls.borrow().len(), 3);
    }

    #[test]
    fn random_wait_lands_in_its_range() {
        let (_, _, took) = run(vec![Step::RandomWait { min_ms: 40.0, max_ms: 80.0 }], &[]);
        assert!(took >= Duration::from_millis(40) && took < Duration::from_millis(600), "{took:?}");
    }

    #[test]
    fn macros_calling_each_other_forever_are_caught() {
        let lib = [named("a", vec![Step::RunMacro { macro_id: "a".into() }])];
        let (r, _, _) = run(vec![Step::RunMacro { macro_id: "a".into() }], &lib);
        assert!(!r.finished);
        assert!(r.error.unwrap().contains("loop"));
    }

    #[test]
    fn pausing_freezes_a_wait_until_resumed() {
        let m = Macro { steps: vec![Step::Wait { ms: 200.0 }], repeat: 1, ..Default::default() };
        let w = Waiter::new().unwrap();
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            set_paused(true);
            std::thread::sleep(Duration::from_millis(300));
            set_paused(false);
        });
        let t = Instant::now();
        let r = play(&m, &w, |_, _| {});
        assert!(r.finished);
        // 200 ms of waiting plus the 300 ms pause.
        let took = t.elapsed();
        assert!(took >= Duration::from_millis(480) && took < Duration::from_millis(650), "took {took:?}");
    }
}
