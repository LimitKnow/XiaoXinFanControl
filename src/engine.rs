use crate::{
    control::{Controller, Mode, Point, Settings},
    hardware::Reading,
    sensors::Temperatures,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const CONTROL_INTERVAL: Duration = Duration::from_secs(1);
const HISTORY_SPAN: Duration = Duration::from_secs(60);
const COMMAND_WAIT: Duration = Duration::from_secs(7);
const OFFLINE: &str = "风扇控制后台已停止";

#[derive(Clone, Serialize, Deserialize)]
pub struct Sample {
    pub age: f32,
    pub rpm: Option<[u32; 2]>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub(crate) mode: Mode,
    status: String,
    pub(crate) reading: Option<Reading>,
    pub(crate) temps: Temperatures,
    applied: [u32; 2],
    history: Vec<Sample>,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Request {
    Snapshot,
    Manual([u32; 2]),
    Curve(Vec<Point>),
    Automatic,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Reply {
    pub(crate) result: Result<(), String>,
    pub(crate) snapshot: Option<Snapshot>,
}

struct Command {
    request: Request,
    start_by: Instant,
    reply: Sender<Result<(), String>>,
}

#[derive(Clone)]
pub struct EngineHandle {
    requests: SyncSender<Command>,
    latest: Arc<Mutex<Option<Snapshot>>>,
}

impl EngineHandle {
    pub(crate) fn respond(&self, request: Request) -> Reply {
        let result = if matches!(request, Request::Snapshot) {
            Ok(())
        } else {
            self.send(request)
        };
        let snapshot = self.latest.lock().ok().and_then(|value| value.clone());
        Reply { result, snapshot }
    }

    pub(crate) fn send(&self, request: Request) -> Result<(), String> {
        let (reply, response) = mpsc::channel();
        self.requests
            .try_send(Command {
                request,
                start_by: Instant::now() + COMMAND_WAIT,
                reply,
            })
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
        let (requests, receiver) = mpsc::sync_channel(4);
        let latest = Arc::new(Mutex::new(None));
        let worker_latest = Arc::clone(&latest);
        let worker = thread::Builder::new()
            .name("fan-control".into())
            .spawn(move || run(receiver, &worker_latest))
            .map_err(|err| format!("无法启动风扇控制后台：{err}"))?;
        Ok(Self {
            handle: Some(EngineHandle { requests, latest }),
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

type History = VecDeque<(Instant, Option<[u32; 2]>)>;

fn publish(latest: &Mutex<Option<Snapshot>>, controller: &Controller, history: &History) {
    let now = Instant::now();
    let snapshot = Snapshot {
        mode: controller.mode,
        status: controller.status.clone(),
        reading: controller.reading,
        temps: controller.temps,
        applied: controller.applied,
        history: history
            .iter()
            .filter_map(|&(timestamp, rpm)| {
                let age = now.duration_since(timestamp);
                (age <= HISTORY_SPAN).then_some(Sample {
                    age: age.as_secs_f32(),
                    rpm,
                })
            })
            .collect(),
    };
    if let Ok(mut value) = latest.lock() {
        *value = Some(snapshot);
    }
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
        Request::Snapshot => return Ok(()),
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

fn run(receiver: Receiver<Command>, latest: &Mutex<Option<Snapshot>>) {
    let mut controller = Controller::new();
    let mut history = History::with_capacity(61);
    let mut resume = Controller::load()
        .ok()
        .filter(|settings| settings.resume_on_launch && settings.last_mode != Mode::Automatic)
        .map(|settings| saved_request(settings.last_mode, settings));
    let resume_until = Instant::now() + Duration::from_secs(12);
    let mut next_tick = Instant::now();
    loop {
        let now = Instant::now();
        if now >= next_tick {
            controller.tick();
            if now >= resume_until {
                if resume.take().is_some() {
                    controller.status = "启动时未获得可用于接管的风扇与温度读数".into();
                }
            } else if controller.reading.is_some_and(|reading| !reading.manual)
                && controller.temps.control_c().is_some()
            {
                if let Some(request) = resume.take() {
                    if let Err(error) = apply(&mut controller, request, false) {
                        controller.status = format!("启动时未恢复调速：{error}");
                    }
                }
            }
            history.push_back((now, controller.reading.map(|reading| reading.rpm)));
            history.retain(|(timestamp, _)| now.duration_since(*timestamp) <= HISTORY_SPAN);
            publish(latest, &controller, &history);
            next_tick = Instant::now() + CONTROL_INTERVAL;
        }
        match receiver.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
            Ok(command) => {
                if Instant::now() > command.start_by {
                    let _ = command.reply.send(Err("调速请求已过期".into()));
                    continue;
                }
                resume = None;
                let result = apply(&mut controller, command.request, true);
                publish(latest, &controller, &history);
                let _ = command.reply.send(result);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(feature = "gui")]
pub use panel::Panel;

#[cfg(feature = "gui")]
mod panel {
    use super::*;
    use crate::ipc;

    #[derive(Default)]
    struct Updates {
        snapshot: Option<Result<Snapshot, String>>,
        result: Option<Result<(), String>>,
    }

    pub struct Panel {
        requests: Option<SyncSender<Request>>,
        updates: Arc<Mutex<Updates>>,
        pending: bool,
        pub mode: Mode,
        pub status: String,
        pub reading: Option<Reading>,
        pub temps: Temperatures,
        pub applied: [u32; 2],
        pub history: Vec<Sample>,
    }

    impl Panel {
        pub fn connect(daemon_pid: u32) -> Result<Self, String> {
            let (sender, receiver) = mpsc::sync_channel(1);
            let panel = Self::new(Some(sender));
            let updates = Arc::clone(&panel.updates);
            thread::Builder::new()
                .name("panel-ipc".into())
                .spawn(move || poll(daemon_pid, receiver, &updates))
                .map_err(|err| format!("无法连接风扇后台：{err}"))?;
            Ok(panel)
        }

        fn new(requests: Option<SyncSender<Request>>) -> Self {
            Self {
                requests,
                updates: Arc::new(Mutex::new(Updates::default())),
                pending: false,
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

        pub fn tick(&mut self) {
            let snapshot = self
                .updates
                .lock()
                .ok()
                .and_then(|mut updates| updates.snapshot.take());
            match snapshot {
                Some(Ok(snapshot)) => {
                    self.mode = snapshot.mode;
                    self.status = snapshot.status;
                    self.reading = snapshot.reading;
                    self.temps = snapshot.temps;
                    self.applied = snapshot.applied;
                    self.history = snapshot.history;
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
                .try_send(request)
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

    fn poll(daemon_pid: u32, requests: Receiver<Request>, updates: &Mutex<Updates>) {
        let mut next = Instant::now();
        loop {
            let request =
                match requests.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Ok(request) => request,
                    Err(RecvTimeoutError::Timeout) => Request::Snapshot,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
            let action = !matches!(request, Request::Snapshot);
            let response = ipc::call(daemon_pid, &request);
            {
                let Ok(mut updates) = updates.lock() else {
                    break;
                };
                match response {
                    Ok(reply) => {
                        if let Some(snapshot) = reply.snapshot {
                            updates.snapshot = Some(Ok(snapshot));
                        }
                        if action {
                            updates.result = Some(reply.result);
                        }
                    }
                    Err(error) => {
                        let message = format!("无法连接风扇后台：{error}");
                        updates.snapshot = Some(Err(message.clone()));
                        if action {
                            updates.result = Some(Err(message));
                        }
                    }
                }
            }
            next = Instant::now() + CONTROL_INTERVAL;
        }
    }
}
