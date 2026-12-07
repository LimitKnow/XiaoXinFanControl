use crate::{
    control::{Controller, Mode, Point, Settings},
    hardware::Reading,
    sensors::Temperatures,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicU8, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const CONTROL_INTERVAL: Duration = Duration::from_secs(1);
const SENSOR_IDLE_GRACE: Duration = Duration::from_secs(10);
const COLD_WAKE_WAIT: Duration = Duration::from_millis(250);
const RESUME_WINDOW: Duration = Duration::from_secs(12);
const SUSPEND_ACK_WAIT: Duration = Duration::from_millis(1200);
const STARTUP_POLL_RETRY: Duration = Duration::from_millis(25);
const POLL_MARGIN: Duration = Duration::from_millis(15);
const MAX_SAMPLE_TIME_HINT: Duration = Duration::from_millis(100);
const HISTORY_SPAN: Duration = Duration::from_secs(60);
const COMMAND_WAIT: Duration = Duration::from_secs(7);
const OFFLINE: &str = "风扇控制后台已停止";

#[derive(Serialize, Deserialize)]
pub struct Sample {
    pub age: f32,
    pub rpm: Option<[u32; 2]>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Telemetry {
    pub(crate) mode: Mode,
    status: String,
    pub(crate) reading: Option<Reading>,
    pub(crate) temps: Temperatures,
    applied: [u32; 2],
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Snapshot {
    #[serde(flatten)]
    pub(crate) telemetry: Telemetry,
    pub(crate) sequence: u64,
    full_history: bool,
    history: Vec<Sample>,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Request {
    Watch(Option<u64>),
    // Unlike Watch, Poll leaves the connection available for the next command.
    Poll(Option<u64>),
    Manual([u32; 2]),
    Curve(Vec<Point>),
    Automatic,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Reply {
    pub(crate) result: Result<(), String>,
    pub(crate) snapshot: Option<Snapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    poll_after_ms: Option<u16>,
}

struct Command {
    request: Request,
    start_by: Instant,
    reply: Sender<Result<(), String>>,
}

enum Message {
    Wake,
    Control(Command),
    Suspend(Sender<()>),
    Resume,
}

fn mode_to_u8(mode: Mode) -> u8 {
    match mode {
        Mode::Automatic => 0,
        Mode::Manual => 1,
        Mode::Curve => 2,
    }
}

fn mode_from_u8(value: u8) -> Mode {
    match value {
        1 => Mode::Manual,
        2 => Mode::Curve,
        _ => Mode::Automatic,
    }
}

struct Published {
    sequence: u64,
    telemetry: Option<Telemetry>,
    history: VecDeque<TimedSample>,
    next_sample_at: Option<Instant>,
}

#[derive(Clone, Copy)]
struct TimedSample {
    at: Instant,
    rpm: Option<[u32; 2]>,
}

impl TimedSample {
    fn at_time(self, now: Instant) -> Option<Sample> {
        let age = now.saturating_duration_since(self.at);
        (age <= HISTORY_SPAN).then_some(Sample {
            age: age.as_secs_f32(),
            rpm: self.rpm,
        })
    }
}

struct Shared {
    observers: AtomicUsize,
    mode: AtomicU8,
    active_profile: AtomicUsize,
    on_mode_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    published: Mutex<Published>,
    changed: Condvar,
}

impl Shared {
    fn notify_mode_change(&self) {
        let callback = self
            .on_mode_change
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        if let Some(callback) = callback {
            callback();
        }
    }
}

pub(crate) struct Subscription<'a>(&'a EngineHandle);

impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        let handle = self.0;
        if handle.shared.observers.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _ = handle.requests.try_send(Message::Wake);
        }
    }
}

#[derive(Clone)]
pub struct EngineHandle {
    requests: SyncSender<Message>,
    shared: Arc<Shared>,
}

impl EngineHandle {
    pub fn current_mode(&self) -> Mode {
        mode_from_u8(self.shared.mode.load(Ordering::Acquire))
    }

    pub fn active_profile(&self) -> usize {
        self.shared.active_profile.load(Ordering::Acquire)
    }

    pub fn set_active_profile(&self, index: usize) {
        let previous = self.shared.active_profile.swap(index, Ordering::AcqRel);
        if previous != index {
            self.shared.notify_mode_change();
        }
    }

    pub(crate) fn set_on_mode_change(&self, callback: Option<Arc<dyn Fn() + Send + Sync>>) {
        if let Ok(mut slot) = self.shared.on_mode_change.lock() {
            *slot = callback;
        }
    }

    pub(crate) fn suspend(&self) {
        let (done, ack) = mpsc::channel();
        if self.requests.try_send(Message::Suspend(done)).is_ok() {
            let _ = ack.recv_timeout(SUSPEND_ACK_WAIT);
        }
    }

    pub(crate) fn resume(&self) {
        let _ = self.requests.try_send(Message::Resume);
    }

    pub(crate) fn observe(&self) -> Subscription<'_> {
        if self.shared.observers.fetch_add(1, Ordering::AcqRel) == 0 {
            let _ = self.requests.try_send(Message::Wake);
        }
        Subscription(self)
    }

    pub(crate) fn respond(&self, request: Request, last: Option<u64>) -> Reply {
        match request {
            Request::Watch(after) => Reply {
                result: Ok(()),
                snapshot: self.snapshot(after, true),
                poll_after_ms: None,
            },
            Request::Poll(after) => {
                let (snapshot, delay) = self.shared.published.lock().ok().map_or(
                    (None, STARTUP_POLL_RETRY),
                    |state| {
                        let now = Instant::now();
                        let delay = state
                            .next_sample_at
                            .filter(|at| *at > now && state.telemetry.is_some())
                            .map_or(STARTUP_POLL_RETRY, |at| at - now + POLL_MARGIN);
                        (state.snapshot(after, now), delay)
                    },
                );
                Reply {
                    result: Ok(()),
                    snapshot,
                    poll_after_ms: Some(delay.as_millis() as u16),
                }
            }
            action => Reply {
                result: self.send(action),
                snapshot: self.snapshot(last, false),
                poll_after_ms: None,
            },
        }
    }

    fn snapshot(&self, after: Option<u64>, wait: bool) -> Option<Snapshot> {
        let state = self.shared.published.lock().ok()?;
        let state = if wait {
            self.shared
                .changed
                .wait_timeout_while(state, Duration::from_millis(1300), |state| {
                    state.telemetry.is_none() || after == Some(state.sequence)
                })
                .ok()?
                .0
        } else {
            state
        };
        state.snapshot(after, Instant::now())
    }

    pub(crate) fn send(&self, request: Request) -> Result<(), String> {
        let (reply, response) = mpsc::channel();
        self.requests
            .try_send(Message::Control(Command {
                request,
                start_by: Instant::now() + COMMAND_WAIT,
                reply,
            }))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => "调速后台正忙".to_owned(),
                mpsc::TrySendError::Disconnected(_) => OFFLINE.to_owned(),
            })?;
        response
            .recv_timeout(COMMAND_WAIT)
            .map_err(|error| match error {
                RecvTimeoutError::Timeout => "未及时收到调速确认，请查看后台状态".to_owned(),
                RecvTimeoutError::Disconnected => OFFLINE.to_owned(),
            })?
    }
}

pub struct Engine {
    handle: Option<EngineHandle>,
    worker: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn new() -> Result<Self, String> {
        let (requests, receiver) = mpsc::sync_channel(8);
        let initial_profile = Controller::load()
            .map_or_else(|_| Settings::default().active_profile, |s| s.active_profile);
        let shared = Arc::new(Shared {
            observers: AtomicUsize::new(0),
            mode: AtomicU8::new(mode_to_u8(Mode::Automatic)),
            active_profile: AtomicUsize::new(initial_profile),
            on_mode_change: Mutex::new(None),
            published: Mutex::new(Published {
                sequence: 0,
                telemetry: None,
                history: VecDeque::with_capacity(61),
                next_sample_at: None,
            }),
            changed: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("fan-control".into())
            .spawn(move || run(receiver, &worker_shared))
            .map_err(|err| format!("无法启动风扇控制后台：{err}"))?;
        Ok(Self {
            handle: Some(EngineHandle { requests, shared }),
            worker: Some(worker),
        })
    }

    pub fn handle(&self) -> EngineHandle {
        self.handle.as_ref().expect("engine handle").clone()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // All external handles have been dropped before shutdown, so the
        // worker drops the controller and closes the independent watchdog.
        drop(self.handle.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Published {
    fn snapshot(&self, after: Option<u64>, now: Instant) -> Option<Snapshot> {
        let telemetry = self.telemetry.clone()?;
        let oldest = self.sequence - self.history.len() as u64;
        let after = after.filter(|after| (oldest..=self.sequence).contains(after));
        let skip = after.map_or(0, |after| (after - oldest) as usize);
        Some(Snapshot {
            telemetry,
            sequence: self.sequence,
            full_history: after.is_none(),
            history: self
                .history
                .iter()
                .skip(skip)
                .filter_map(|sample| sample.at_time(now))
                .collect(),
        })
    }
}

fn publish(
    shared: &Shared,
    controller: &Controller,
    detailed: bool,
    sample: Option<TimedSample>,
    next_tick: Instant,
) -> bool {
    let Ok(mut state) = shared.published.lock() else {
        return false;
    };
    if let Some(sample) = sample {
        while state
            .history
            .front()
            .is_some_and(|first| sample.at.duration_since(first.at) > HISTORY_SPAN)
        {
            state.history.pop_front();
        }
        if state.history.len() == 61 {
            state.history.pop_front();
        }
        state.history.push_back(sample);
        state.sequence += 1;
        // The next tick starts after the interval. Its snapshot becomes usable
        // after the read finishes, so include the measured read time as a hint.
        let sample_duration = Instant::now().saturating_duration_since(sample.at);
        state.next_sample_at = Some(next_tick + sample_duration.min(MAX_SAMPLE_TIME_HINT));
    }
    if detailed {
        let telemetry = state.telemetry.get_or_insert_with(|| Telemetry {
            mode: controller.mode,
            status: String::new(),
            reading: None,
            temps: Temperatures::default(),
            applied: [0; 2],
        });
        telemetry.mode = controller.mode;
        telemetry.status.clone_from(&controller.status);
        telemetry.reading = controller.reading;
        telemetry.temps = controller.temps;
        telemetry.applied = controller.applied;
    } else {
        state.telemetry = None;
    }
    drop(state);
    let encoded_mode = mode_to_u8(controller.mode);
    let previous_mode = shared.mode.swap(encoded_mode, Ordering::AcqRel);
    shared.changed.notify_all();
    let mode_changed = previous_mode != encoded_mode;
    if mode_changed {
        shared.notify_mode_change();
    }
    mode_changed
}

fn apply(controller: &mut Controller, request: Request, remember: bool) -> Result<(), String> {
    let mode = match request {
        Request::Manual(rpm) => {
            controller.apply_manual(rpm)?;
            Mode::Manual
        }
        Request::Curve(points) => {
            controller.apply_curve(&points)?;
            Mode::Curve
        }
        Request::Automatic => {
            controller.automatic()?;
            Mode::Automatic
        }
        Request::Watch(_) | Request::Poll(_) => return Ok(()),
    };
    if remember {
        if let Err(error) = Controller::record_last_mode(mode) {
            controller.status = format!("调速已应用，无法记住此模式：{error}");
        }
    }
    Ok(())
}

pub(crate) fn saved_request(mode: Mode, settings: Settings) -> Request {
    match mode {
        Mode::Automatic => Request::Automatic,
        Mode::Manual => Request::Manual(settings.manual),
        Mode::Curve => Request::Curve(settings.curve),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResumeReason {
    Startup,
    Wake,
}

struct ResumeState {
    suspended: bool,
    suspended_control: Option<Request>,
    pending: Option<Request>,
    until: Instant,
    reason: ResumeReason,
}

impl ResumeState {
    fn new(startup: Option<Request>, now: Instant) -> Self {
        Self {
            suspended: false,
            suspended_control: None,
            pending: startup,
            until: now + RESUME_WINDOW,
            reason: ResumeReason::Startup,
        }
    }

    fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    fn on_suspend(&mut self, active: Option<Request>) {
        self.suspended = true;
        if let Some(request) = self.pending.take().or(active) {
            self.suspended_control = Some(request);
        }
    }

    fn on_resume(&mut self, now: Instant) -> bool {
        self.suspended = false;
        if let Some(request) = self.suspended_control.take() {
            self.pending = Some(request);
            self.until = now + RESUME_WINDOW;
            self.reason = ResumeReason::Wake;
            true
        } else {
            false
        }
    }

    fn on_user_control(&mut self) {
        self.suspended = false;
        self.suspended_control = None;
        self.pending = None;
    }

    fn timeout_message(&self) -> &'static str {
        match self.reason {
            ResumeReason::Startup => "启动时未获得可用于接管的风扇与温度读数",
            ResumeReason::Wake => "唤醒后未获得可用于接管的风扇与温度读数",
        }
    }

    fn error_prefix(&self) -> &'static str {
        match self.reason {
            ResumeReason::Startup => "启动时未恢复调速",
            ResumeReason::Wake => "唤醒后未恢复调速",
        }
    }
}

struct SensorGrace {
    idle_since: Option<Instant>,
    was_detailed: bool,
}

impl SensorGrace {
    fn new(initial_monitoring: bool) -> Self {
        Self {
            idle_since: None,
            was_detailed: initial_monitoring,
        }
    }

    fn monitoring_wanted(&mut self, now: Instant, detailed: bool, suspended: bool) -> bool {
        if suspended {
            self.idle_since = None;
            return false;
        }
        if detailed {
            self.idle_since = None;
            return true;
        }
        let since = *self.idle_since.get_or_insert(now);
        now.duration_since(since) < SENSOR_IDLE_GRACE
    }

    fn idle_deadline(&self) -> Option<Instant> {
        self.idle_since.map(|since| since + SENSOR_IDLE_GRACE)
    }

    fn became_detailed(&mut self, detailed: bool) -> bool {
        let transition = detailed && !self.was_detailed;
        self.was_detailed = detailed;
        transition
    }
}

fn run(receiver: Receiver<Message>, shared: &Shared) {
    let startup_resume = Controller::load()
        .ok()
        .filter(|settings| settings.resume_on_launch && settings.last_mode != Mode::Automatic)
        .map(|settings| saved_request(settings.last_mode, settings));
    let mut controller = Controller::new(startup_resume.is_some());
    let mut resume = ResumeState::new(startup_resume, Instant::now());
    let mut grace = SensorGrace::new(resume.is_pending());
    let mut next_tick = Instant::now();
    loop {
        let now = Instant::now();
        let detailed = !resume.suspended
            && (shared.observers.load(Ordering::Acquire) != 0
                || controller.mode != Mode::Automatic
                || resume.is_pending());
        let monitoring_wanted = grace.monitoring_wanted(now, detailed, resume.suspended);
        let monitoring_changed = controller.set_monitoring(monitoring_wanted);
        let became_detailed = grace.became_detailed(detailed);
        let due = now >= next_tick;
        if monitoring_changed && detailed {
            controller.wait_for_temperatures_bounded(COLD_WAKE_WAIT);
        }
        if !resume.suspended && (due || became_detailed || (monitoring_changed && detailed)) {
            let rpm = if detailed {
                controller.tick();
                controller.reading.map(|reading| reading.rpm)
            } else {
                controller.sample_tachometers()
            };
            if resume.is_pending() {
                if controller.reading.is_some_and(|reading| reading.read_only) {
                    resume.pending = None;
                    controller.status = "只读监控（当前 BIOS 未验证）".into();
                } else if now >= resume.until {
                    resume.pending = None;
                    controller.status = resume.timeout_message().into();
                } else if controller.reading.is_some_and(|reading| !reading.manual)
                    && controller.temps.control_c().is_some()
                {
                    if let Some(request) = resume.pending.take() {
                        if let Err(error) = apply(&mut controller, request, false) {
                            controller.status = format!("{}：{error}", resume.error_prefix());
                        }
                    }
                }
            }
            if due {
                next_tick = Instant::now() + CONTROL_INTERVAL;
            }
            publish(
                shared,
                &controller,
                detailed,
                due.then_some(TimedSample { at: now, rpm }),
                next_tick,
            );
        }
        let wait_until = if resume.suspended {
            Instant::now() + CONTROL_INTERVAL
        } else if let Some(idle_deadline) = grace.idle_deadline().filter(|_| monitoring_wanted) {
            next_tick.min(idle_deadline)
        } else {
            next_tick
        };
        match receiver.recv_timeout(wait_until.saturating_duration_since(Instant::now())) {
            Ok(Message::Wake) => {}
            Ok(Message::Suspend(done)) => {
                let active = controller.suspend();
                resume.on_suspend(active);
                controller.set_monitoring(false);
                grace.idle_since = None;
                grace.was_detailed = false;
                let has_observers = shared.observers.load(Ordering::Acquire) != 0;
                publish(shared, &controller, has_observers, None, next_tick);
                let _ = done.send(());
            }
            Ok(Message::Resume) => {
                if resume.on_resume(Instant::now()) {
                    controller.status = "系统已唤醒，正在恢复调速".into();
                }
                next_tick = Instant::now();
            }
            Ok(Message::Control(command)) => {
                if Instant::now() > command.start_by {
                    let _ = command.reply.send(Err("调速请求已过期".into()));
                    continue;
                }
                resume.on_user_control();
                grace.idle_since = None;
                if matches!(command.request, Request::Manual(_) | Request::Curve(_))
                    && controller.mode == Mode::Automatic
                {
                    controller.set_monitoring(true);
                    controller.wait_for_temperatures();
                }
                let result = if Instant::now() > command.start_by {
                    Err("调速请求已过期".into())
                } else {
                    apply(&mut controller, command.request, true)
                };
                if !publish(shared, &controller, true, None, next_tick) {
                    // Refresh tray tooltip even when applying a different preset in the same mode.
                    shared.notify_mode_change();
                }
                let _ = command.reply.send(result);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_reconnects_with_a_full_window_and_streams_only_new_samples() {
        let now = Instant::now();
        let state = Published {
            sequence: 80,
            next_sample_at: None,
            telemetry: Some(Telemetry {
                mode: Mode::Automatic,
                status: String::new(),
                reading: None,
                temps: Temperatures::default(),
                applied: [0; 2],
            }),
            history: VecDeque::from([
                TimedSample {
                    at: now - Duration::from_secs(61),
                    rpm: Some([100, 200]),
                },
                TimedSample {
                    at: now - Duration::from_secs(3),
                    rpm: None,
                },
                TimedSample {
                    at: now,
                    rpm: Some([300, 400]),
                },
            ]),
        };
        for after in [None, Some(76), Some(81)] {
            let reply = state.snapshot(after, now).unwrap();
            assert!(reply.full_history);
            assert_eq!(reply.sequence, 80);
            assert_eq!(reply.history.len(), 2);
            assert_eq!(reply.history[0].rpm, None);
        }
        let reply = state.snapshot(Some(79), now).unwrap();
        assert!(!reply.full_history);
        assert_eq!(reply.history.len(), 1);
        assert_eq!(reply.history[0].rpm, Some([300, 400]));
        assert!(state.snapshot(Some(80), now).unwrap().history.is_empty());
    }

    #[cfg(feature = "gui")]
    static PIPE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[cfg(feature = "gui")]
    #[test]
    fn persistent_windows_pipe_tracks_subscription_and_resends_history_on_reconnect() {
        use crate::ipc::{Client, Server};

        let _guard = PIPE_TEST_LOCK.lock().unwrap();
        let (requests, wake) = mpsc::sync_channel(8);
        let shared = Arc::new(Shared {
            observers: AtomicUsize::new(0),
            mode: AtomicU8::new(mode_to_u8(Mode::Automatic)),
            active_profile: AtomicUsize::new(0),
            on_mode_change: Mutex::new(None),
            changed: Condvar::new(),
            published: Mutex::new(Published {
                sequence: 1,
                next_sample_at: Some(Instant::now() + CONTROL_INTERVAL),
                history: VecDeque::from([TimedSample {
                    at: Instant::now(),
                    rpm: Some([100, 200]),
                }]),
                telemetry: Some(Telemetry {
                    mode: Mode::Automatic,
                    status: String::new(),
                    reading: None,
                    temps: Temperatures::default(),
                    applied: [0; 2],
                }),
            }),
        });
        let _server = Server::start_test(EngineHandle {
            requests,
            shared: Arc::clone(&shared),
        })
        .unwrap();
        let pid = std::process::id();
        let client = Client::open(pid, false).unwrap();
        let first = client
            .call(&Request::Watch(None))
            .unwrap()
            .snapshot
            .unwrap();
        assert!(first.full_history);
        assert_eq!(first.history.len(), 1);
        assert!(matches!(
            wake.recv_timeout(Duration::from_secs(2)),
            Ok(Message::Wake)
        ));
        assert_eq!(shared.observers.load(Ordering::Acquire), 1);

        let idle = client.call(&Request::Poll(Some(first.sequence))).unwrap();
        assert!(idle.poll_after_ms.is_some_and(|delay| delay > 0));
        let idle = idle.snapshot.unwrap();
        assert_eq!(idle.sequence, first.sequence);
        assert!(idle.history.is_empty());

        {
            let mut published = shared.published.lock().unwrap();
            published.sequence += 1;
            published.history.push_back(TimedSample {
                at: Instant::now(),
                rpm: Some([300, 400]),
            });
        }
        let next = client
            .call(&Request::Poll(Some(first.sequence)))
            .unwrap()
            .snapshot
            .unwrap();
        assert!(!next.full_history);
        assert_eq!(next.history.len(), 1);
        assert_eq!(next.history[0].rpm, Some([300, 400]));

        drop(client);
        assert!(matches!(
            wake.recv_timeout(Duration::from_secs(2)),
            Ok(Message::Wake)
        ));
        assert_eq!(shared.observers.load(Ordering::Acquire), 0);
        let mut panel = Panel::connect(pid, eframe::egui::Context::default()).unwrap();
        panel.observe(true);
        assert!(matches!(
            wake.recv_timeout(Duration::from_secs(2)),
            Ok(Message::Wake)
        ));
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            panel.tick();
            if panel.history.len() == 2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "reopened panel did not receive its full history"
            );
            thread::sleep(Duration::from_millis(2));
        }

        // No sample is published while the command crosses the pipe. A Watch
        // here would wait up to 1.3 seconds with the unchanged sequence.
        panel.apply_manual([3900, 4300]).unwrap();
        let Message::Control(command) = wake.recv_timeout(Duration::from_millis(500)).unwrap()
        else {
            panic!("expected a command during the telemetry pause");
        };
        assert!(matches!(command.request, Request::Manual([3900, 4300])));
        command.reply.send(Ok(())).unwrap();
        panel.observe(false);
        assert!(matches!(
            wake.recv_timeout(Duration::from_secs(2)),
            Ok(Message::Wake)
        ));
        assert_eq!(shared.observers.load(Ordering::Acquire), 0);
    }

    #[test]
    fn sensor_idle_grace_waits_ten_seconds_and_immediate_publish_preserves_history_slots() {
        let start = Instant::now();
        let mut grace = SensorGrace::new(true);
        // Switching to Settings (detailed=false) keeps sensors active for 10s.
        assert!(grace.monitoring_wanted(start, false, false));
        assert!(grace.monitoring_wanted(start + Duration::from_secs(9), false, false));
        assert!(!grace.monitoring_wanted(start + SENSOR_IDLE_GRACE, false, false));

        // Returning to Control resets idle timer and marks became_detailed.
        assert!(!grace.became_detailed(false));
        assert!(grace.became_detailed(true));
        assert!(grace.monitoring_wanted(start + Duration::from_secs(11), true, false));
        assert!(grace.idle_deadline().is_none());

        // Publish without TimedSample (sample=None) refreshes telemetry without crowding history.
        let shared = Shared {
            observers: AtomicUsize::new(1),
            mode: AtomicU8::new(mode_to_u8(Mode::Automatic)),
            active_profile: AtomicUsize::new(0),
            on_mode_change: Mutex::new(None),
            changed: Condvar::new(),
            published: Mutex::new(Published {
                sequence: 61,
                telemetry: None,
                history: (0..61)
                    .map(|i| TimedSample {
                        at: start + Duration::from_secs(i),
                        rpm: Some([2500 + i as u32 * 10, 2600 + i as u32 * 10]),
                    })
                    .collect(),
                next_sample_at: Some(start + Duration::from_secs(62)),
            }),
        };
        let controller = Controller::new(false);
        publish(&shared, &controller, true, None, start + Duration::from_secs(62));
        let published = shared.published.lock().unwrap();
        assert_eq!(published.sequence, 61);
        assert_eq!(published.history.len(), 61);
        assert_eq!(published.history.front().unwrap().rpm, Some([2500, 2600]));
        assert!(published.telemetry.is_some());
    }

    #[test]
    fn suspend_and_resume_state_machine_restores_active_control_within_window() {
        let t0 = Instant::now();
        let mut state = ResumeState::new(None, t0);
        assert!(!state.is_pending());

        // Suspending while running Curve saves the exact active curve.
        let curve = Settings::default().curve;
        state.on_suspend(Some(Request::Curve(curve.clone())));
        assert!(state.suspended);
        assert!(!state.is_pending());

        // Resuming opens a 12-second recovery window.
        let t1 = t0 + Duration::from_secs(60);
        assert!(state.on_resume(t1));
        assert!(!state.suspended);
        assert!(state.is_pending());
        assert_eq!(state.until, t1 + RESUME_WINDOW);
        assert!(matches!(state.pending, Some(Request::Curve(_))));

        // Another suspend before wake completes must retain the pending control.
        state.on_suspend(None);
        assert!(state.suspended);
        assert!(!state.is_pending());
        let t2 = t1 + Duration::from_secs(5);
        assert!(state.on_resume(t2));
        assert!(matches!(state.pending, Some(Request::Curve(_))));

        // Explicit user command clears pending recovery.
        state.on_user_control();
        assert!(!state.is_pending());
        assert!(!state.suspended);
        assert!(!state.on_resume(t2 + Duration::from_secs(1)));
    }

    #[cfg(feature = "gui")]
    #[test]
    fn panel_transparently_reconnects_after_server_idle_disconnect_without_clearing_history() {
        use crate::ipc::Server;

        let _guard = PIPE_TEST_LOCK.lock().unwrap();
        let (requests, _wake) = mpsc::sync_channel(8);
        let shared = Arc::new(Shared {
            observers: AtomicUsize::new(0),
            mode: AtomicU8::new(mode_to_u8(Mode::Automatic)),
            active_profile: AtomicUsize::new(0),
            on_mode_change: Mutex::new(None),
            changed: Condvar::new(),
            published: Mutex::new(Published {
                sequence: 1,
                next_sample_at: Some(Instant::now() + Duration::from_millis(280)),
                history: VecDeque::from([TimedSample {
                    at: Instant::now(),
                    rpm: Some([2600, 2700]),
                }]),
                telemetry: Some(Telemetry {
                    mode: Mode::Automatic,
                    status: "固件自动调速".into(),
                    reading: None,
                    temps: Temperatures::default(),
                    applied: [0; 2],
                }),
            }),
        });
        // Short server idle timeout forces disconnect between consecutive panel polls.
        let _server = Server::start_test_with_idle(
            EngineHandle {
                requests,
                shared: Arc::clone(&shared),
            },
            Duration::from_millis(120),
        )
        .unwrap();
        let pid = std::process::id();
        let mut panel = Panel::connect(pid, eframe::egui::Context::default()).unwrap();
        panel.observe(true);

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            panel.tick();
            if panel.history.len() == 1 {
                break;
            }
            assert!(Instant::now() < deadline, "initial poll did not populate history");
            thread::sleep(Duration::from_millis(5));
        }

        // Wait past the 120ms server idle timeout so the cached pipe disconnects,
        // then push a new sample and verify transparent reconnect keeps history intact.
        thread::sleep(Duration::from_millis(200));
        {
            let mut published = shared.published.lock().unwrap();
            published.sequence += 1;
            published.next_sample_at = Some(Instant::now() + CONTROL_INTERVAL);
            published.history.push_back(TimedSample {
                at: Instant::now(),
                rpm: Some([3100, 3200]),
            });
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            panel.tick();
            assert!(
                !panel.status.starts_with("无法连接风扇后台"),
                "unexpected disconnect flash: {}",
                panel.status
            );
            if panel.history.len() == 2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "panel did not recover history after server idle disconnect"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(panel.history[0].rpm, Some([2600, 2700]));
        assert_eq!(panel.history[1].rpm, Some([3100, 3200]));
        panel.observe(false);
    }
}

#[cfg(feature = "gui")]
pub use panel::Panel;

#[cfg(feature = "gui")]
mod panel {
    use super::*;
    use crate::ipc;
    use eframe::egui::Context;

    enum PanelCommand {
        Observe(bool),
        Control(Request),
    }

    #[derive(Default)]
    struct Updates {
        telemetry: Option<Result<Telemetry, String>>,
        history: VecDeque<TimedSample>,
        result: Option<Result<(), String>>,
    }

    pub struct Panel {
        requests: Option<Sender<PanelCommand>>,
        updates: Arc<Mutex<Updates>>,
        pending: bool,
        observing: bool,
        pub mode: Mode,
        pub status: String,
        pub reading: Option<Reading>,
        pub temps: Temperatures,
        pub applied: [u32; 2],
        pub history: Vec<Sample>,
    }

    impl Panel {
        pub fn connect(daemon_pid: u32, repaint: Context) -> Result<Self, String> {
            let (sender, receiver) = mpsc::channel();
            let panel = Self::new(Some(sender));
            let updates = Arc::clone(&panel.updates);
            thread::Builder::new()
                .name("panel-ipc".into())
                .spawn(move || poll(daemon_pid, receiver, &updates, &repaint))
                .map_err(|err| format!("无法连接风扇后台：{err}"))?;
            Ok(panel)
        }

        fn new(requests: Option<Sender<PanelCommand>>) -> Self {
            Self {
                requests,
                updates: Arc::new(Mutex::new(Updates::default())),
                pending: false,
                observing: false,
                mode: Mode::Automatic,
                status: "正在连接风扇后台".into(),
                reading: None,
                temps: Temperatures::default(),
                applied: [0; 2],
                history: Vec::new(),
            }
        }

        #[cfg(feature = "live-verification")]
        pub fn preview() -> Self {
            Self::new(None)
        }

        pub fn observe(&mut self, observing: bool) {
            if self.observing != observing {
                self.observing = observing;
                if let Some(requests) = &self.requests {
                    let _ = requests.send(PanelCommand::Observe(observing));
                }
            }
        }

        pub fn tick(&mut self) {
            let Ok(mut updates) = self.updates.lock() else {
                return;
            };
            match updates.telemetry.take() {
                Some(Ok(telemetry)) => {
                    self.mode = telemetry.mode;
                    self.status = telemetry.status;
                    self.reading = telemetry.reading;
                    self.temps = telemetry.temps;
                    self.applied = telemetry.applied;
                    let now = Instant::now();
                    self.history.clear();
                    self.history.extend(
                        updates
                            .history
                            .iter()
                            .filter_map(|sample| sample.at_time(now)),
                    );
                }
                Some(Err(error)) => {
                    self.status = error;
                    self.reading = None;
                    self.temps = Temperatures::default();
                    self.applied = [0; 2];
                    self.history.clear();
                }
                None => {}
            }
        }

        pub fn take_result(&mut self) -> Option<Result<(), String>> {
            let result = self.updates.lock().ok()?.result.take();
            if result.is_some() {
                self.pending = false;
            }
            result
        }

        pub fn pending(&self) -> bool {
            self.pending
        }

        fn queue(&mut self, request: Request) -> Result<(), String> {
            if self.pending {
                return Err("正在等待后台确认".into());
            }
            self.requests
                .as_ref()
                .ok_or(OFFLINE)?
                .send(PanelCommand::Control(request))
                .map_err(|_| OFFLINE.to_owned())?;
            self.pending = true;
            Ok(())
        }

        pub fn apply_manual(&mut self, rpm: [u32; 2]) -> Result<(), String> {
            self.queue(Request::Manual(rpm))
        }

        pub fn apply_curve(&mut self, points: &[Point]) -> Result<(), String> {
            self.queue(Request::Curve(points.to_vec()))
        }

        pub fn automatic(&mut self) -> Result<(), String> {
            self.queue(Request::Automatic)
        }

        pub fn save(&mut self, settings: &Settings) -> Result<(), String> {
            Controller::save_user_settings(settings)
        }

        pub fn load(&self) -> Result<Settings, String> {
            Controller::load()
        }
    }

    fn poll(
        daemon_pid: u32,
        requests: Receiver<PanelCommand>,
        updates: &Mutex<Updates>,
        repaint: &Context,
    ) {
        let mut observing = false;
        let mut cursor = None;
        let mut client = None;
        let mut retry_at = Instant::now();
        let mut offline = false;
        let mut poll_retry = STARTUP_POLL_RETRY;
        loop {
            let command = if observing {
                requests.recv_timeout(retry_at.saturating_duration_since(Instant::now()))
            } else {
                requests.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            let request = match command {
                Ok(PanelCommand::Observe(value)) => {
                    observing = value;
                    retry_at = Instant::now();
                    poll_retry = STARTUP_POLL_RETRY;
                    if !value {
                        drop(client.take());
                        cursor = None;
                    }
                    continue;
                }
                Ok(PanelCommand::Control(request)) => request,
                Err(RecvTimeoutError::Timeout) => Request::Poll(cursor),
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let action = !matches!(request, Request::Poll(_));
            let response = (|| {
                let reused = client.is_some();
                if client.is_none() {
                    client = Some(ipc::Client::open(daemon_pid, false)?);
                }
                match client.as_ref().expect("open panel pipe").call(&request) {
                    Ok(reply) => Ok(reply),
                    Err(_) if reused => {
                        client = None;
                        let fresh = ipc::Client::open(daemon_pid, false)?;
                        let retry_request = match &request {
                            Request::Poll(_) => Request::Poll(None),
                            Request::Watch(_) => Request::Watch(None),
                            _ => {
                                let res = fresh.call(&request);
                                if res.is_ok() {
                                    client = Some(fresh);
                                }
                                return res;
                            }
                        };
                        let res = fresh.call(&retry_request);
                        if res.is_ok() {
                            client = Some(fresh);
                        }
                        res
                    }
                    Err(err) => Err(err),
                }
            })();
            let Ok(mut updates) = updates.lock() else {
                break;
            };
            let changed = match response {
                Ok(reply) => {
                    let mut changed = action || offline;
                    offline = false;
                    if !action {
                        if reply
                            .snapshot
                            .as_ref()
                            .is_some_and(|snapshot| cursor != Some(snapshot.sequence))
                        {
                            poll_retry = STARTUP_POLL_RETRY;
                        }
                        let hint = reply.poll_after_ms.map_or(CONTROL_INTERVAL, |ms| {
                            Duration::from_millis(u64::from(ms))
                        });
                        retry_at = Instant::now() + hint.max(poll_retry);
                        poll_retry = (poll_retry * 2).min(CONTROL_INTERVAL);
                    }
                    if let Some(snapshot) = reply.snapshot {
                        changed |= cursor != Some(snapshot.sequence) || snapshot.full_history;
                        cursor = Some(snapshot.sequence);
                        if snapshot.full_history {
                            updates.history.clear();
                        }
                        let now = Instant::now();
                        updates
                            .history
                            .extend(snapshot.history.into_iter().filter_map(|sample| {
                                let age = Duration::try_from_secs_f32(sample.age)
                                    .ok()?
                                    .min(HISTORY_SPAN);
                                Some(TimedSample {
                                    at: now - age,
                                    rpm: sample.rpm,
                                })
                            }));
                        let expired = updates
                            .history
                            .iter()
                            .take_while(|sample| {
                                now.saturating_duration_since(sample.at) > HISTORY_SPAN
                            })
                            .count();
                        let discard = expired.max(updates.history.len().saturating_sub(61));
                        updates.history.drain(..discard);
                        if changed {
                            updates.telemetry = Some(Ok(snapshot.telemetry));
                        }
                    }
                    if action {
                        updates.result = Some(reply.result);
                    }
                    changed
                }
                Err(error) => {
                    drop(client.take());
                    cursor = None;
                    retry_at = Instant::now() + CONTROL_INTERVAL;
                    poll_retry = STARTUP_POLL_RETRY;
                    let changed = action || !offline;
                    if changed {
                        let message = format!("无法连接风扇后台：{error}");
                        updates.telemetry = Some(Err(message.clone()));
                        updates.history.clear();
                        if action {
                            updates.result = Some(Err(message));
                        }
                    }
                    offline = true;
                    changed
                }
            };
            drop(updates);
            if !observing {
                drop(client.take());
                cursor = None;
            }
            if changed {
                repaint.request_repaint();
            }
        }
    }
}
