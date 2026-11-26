use crate::{
    control::{Controller, Mode, Point, Settings},
    hardware::Reading,
    sensors::Temperatures,
};
use std::{
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const CONTROL_INTERVAL: Duration = Duration::from_secs(1);
const OFFLINE: &str = "风扇控制后台已停止";

struct Snapshot {
    mode: Mode,
    status: String,
    reading: Option<Reading>,
    temps: Temperatures,
    applied: [u32; 2],
}

impl From<&Controller> for Snapshot {
    fn from(controller: &Controller) -> Self {
        Self {
            mode: controller.mode,
            status: controller.status.clone(),
            reading: controller.reading,
            temps: controller.temps,
            applied: controller.applied,
        }
    }
}

enum Action {
    Manual([u32; 2]),
    Curve(Vec<Point>),
    Automatic,
}

struct Request {
    action: Action,
    reply: Sender<Result<(), String>>,
}

/// UI-facing state. The worker owns the driver connection and guard, so
/// sampling and thermal protection continue even when the window is hidden.
pub struct Engine {
    requests: Option<Sender<Request>>,
    worker: Option<JoinHandle<()>>,
    latest: Arc<Mutex<Option<Snapshot>>>,
    pub mode: Mode,
    pub status: String,
    pub reading: Option<Reading>,
    pub temps: Temperatures,
    pub applied: [u32; 2],
}

impl Engine {
    pub fn new() -> Result<Self, String> {
        let (sender, receiver) = mpsc::channel();
        let latest = Arc::new(Mutex::new(None));
        let worker_latest = Arc::clone(&latest);
        let worker = thread::Builder::new()
            .name("fan-control".into())
            .spawn(move || run(receiver, &worker_latest))
            .map_err(|err| format!("无法启动风扇控制后台：{err}"))?;
        Ok(Self {
            requests: Some(sender),
            worker: Some(worker),
            latest,
            mode: Mode::Automatic,
            status: "正在连接本机风扇".into(),
            reading: None,
            temps: Temperatures::default(),
            applied: [0; 2],
        })
    }

    pub fn tick(&mut self) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            self.status = OFFLINE.into();
            self.reading = None;
            self.temps = Temperatures::default();
            self.applied = [0; 2];
            return;
        }
        if let Ok(latest) = self.latest.lock() {
            if let Some(snapshot) = latest.as_ref() {
                self.mode = snapshot.mode;
                self.status.clone_from(&snapshot.status);
                self.reading = snapshot.reading;
                self.temps = snapshot.temps;
                self.applied = snapshot.applied;
            }
        }
    }

    fn request(&mut self, action: Action) -> Result<(), String> {
        let (reply, response) = mpsc::channel();
        self.requests
            .as_ref()
            .ok_or(OFFLINE)?
            .send(Request { action, reply })
            .map_err(|_| OFFLINE)?;
        let result = response.recv().map_err(|_| OFFLINE)?;
        self.tick();
        result
    }

    pub fn apply_manual(&mut self, rpm: [u32; 2]) -> Result<(), String> {
        self.request(Action::Manual(rpm))
    }

    pub fn apply_curve(&mut self, points: &[Point]) -> Result<(), String> {
        self.request(Action::Curve(points.to_vec()))
    }

    pub fn automatic(&mut self) -> Result<(), String> {
        self.request(Action::Automatic)
    }

    pub fn save(&mut self, settings: &Settings) -> Result<(), String> {
        Controller::save(settings)
    }

    pub fn load(&self) -> Result<Settings, String> {
        Controller::load()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Disconnect wakes the idle worker and drops its controller, closing
        // the independent guard's input pipe before the process exits.
        drop(self.requests.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run(receiver: Receiver<Request>, latest: &Mutex<Option<Snapshot>>) {
    let mut controller = Controller::new();
    let publish = |controller: &Controller| {
        if let Ok(mut value) = latest.lock() {
            *value = Some(Snapshot::from(controller));
        }
    };
    publish(&controller);
    let mut next_tick = Instant::now() + CONTROL_INTERVAL;
    loop {
        let now = Instant::now();
        if now >= next_tick {
            controller.tick();
            publish(&controller);
            next_tick = Instant::now() + CONTROL_INTERVAL;
        }
        match receiver.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
            Ok(request) => {
                let result = match request.action {
                    Action::Manual(rpm) => controller.apply_manual(rpm),
                    Action::Curve(points) => controller.apply_curve(&points),
                    Action::Automatic => controller.automatic(),
                };
                publish(&controller);
                let _ = request.reply.send(result);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}
