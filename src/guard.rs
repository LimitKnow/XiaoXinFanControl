use crate::hardware::{Hardware, Reading};
use std::{
    ffi::c_void,
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const DEADLINE: Duration = Duration::from_secs(8);
const NO_WINDOW: u32 = 0x08000000;

fn confirmed_until(now: Instant, age_ms: u64) -> Option<Instant> {
    let remaining = DEADLINE.checked_sub(Duration::from_millis(age_ms))?;
    (!remaining.is_zero()).then_some(now + remaining)
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(attributes: *const c_void, owner: i32, name: *const u16) -> isize;
    fn CloseHandle(handle: isize) -> i32;
    fn GetLastError() -> u32;
}

struct Instance(isize);
impl Instance {
    fn acquire() -> Result<Self, String> {
        let name: Vec<_> = "Global\\XiaoXinFanControl_82L5_Controller_v1\0"
            .encode_utf16()
            .collect();
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        let err = unsafe { GetLastError() };
        if handle == 0 {
            return Err(format!("无法锁定风扇控制会话（Windows {err}）"));
        }
        let instance = Self(handle);
        if err == 183 {
            return Err("已有一个小新风扇控制实例在运行".into());
        }
        Ok(instance)
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn recover(hw: &mut Hardware) -> Result<(), String> {
    let mut error = String::new();
    for _ in 0..6 {
        match hw.release() {
            Ok(()) => return Ok(()),
            Err(e) => error = e,
        }
        thread::sleep(Duration::from_millis(200));
    }
    Err(error)
}

pub fn serve() -> Result<(), String> {
    let _instance = Instance::acquire()?;
    let mut hw = Hardware::open()?;
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut output = std::io::stdout().lock();
    let mut armed = false;
    let mut expires = None::<Instant>;
    let mut reply = |msg: &str| -> bool {
        writeln!(output, "{msg}")
            .and_then(|_| output.flush())
            .is_ok()
    };
    if !reply("READY") {
        return Ok(());
    }
    loop {
        let next = match expires {
            Some(deadline) if deadline <= Instant::now() => None,
            Some(deadline) => receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok(),
            None => receiver.recv().ok(),
        };
        let Some(command) = next else { break };
        if expires.is_some_and(|deadline| deadline <= Instant::now()) {
            break;
        }
        let mut args = command.split_ascii_whitespace();
        let operation = args.next();
        let result = match (operation, args.next(), args.next(), args.next()) {
            (Some("READ"), age, None, None) => {
                if armed {
                    if let Some(confirmed) = age
                        .and_then(|age| age.parse().ok())
                        .and_then(|age| confirmed_until(Instant::now(), age))
                    {
                        expires = Some(confirmed);
                    }
                }
                hw.read().and_then(|reading| {
                    serde_json::to_string(&reading)
                        .map(|json| format!("READ {json}"))
                        .map_err(|error| error.to_string())
                })
            }
            (Some("AUTO"), None, None, None) => recover(&mut hw).map(|()| {
                armed = false;
                expires = None;
                "OK".into()
            }),
            (Some("SET"), Some(first), Some(second), None) => {
                let target = first.parse().ok().zip(second.parse().ok());
                match target {
                    Some((a, b)) => {
                        // Only this process writes the EC. If a GUI stalls longer
                        // than the timeout, its closed pipe cannot reapply control.
                        match hw.set([a, b]) {
                            Ok(()) => {
                                armed = true;
                                expires = Some(Instant::now() + DEADLINE);
                                Ok("OK".into())
                            }
                            Err(error) => {
                                armed |= hw.needs_release();
                                Err(error)
                            }
                        }
                    }
                    None => Err("无效的风扇目标".into()),
                }
            }
            _ => Err("无效的恢复进程命令".into()),
        };
        let failed = result.is_err();
        let message = match result {
            Ok(message) => message,
            Err(error) => error.replace(['\r', '\n'], " "),
        };
        if !reply(&message) {
            break;
        }
        if armed && matches!(operation, Some("SET" | "READ")) && failed {
            break;
        }
    }
    if armed {
        recover(&mut hw)?;
    }
    Ok(())
}

pub struct Guard {
    child: Child,
    input: Option<ChildStdin>,
    replies: Receiver<String>,
    checked: Option<Instant>,
}
impl Guard {
    pub fn start() -> Result<Self, String> {
        let mut child = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .arg("--guard")
            .creation_flags(NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("恢复进程启动失败：{e}"))?;
        let output = child.stdout.take().ok_or("恢复进程缺少输出通道")?;
        let input = child.stdin.take();
        let (tx, replies) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let guard = Self {
            child,
            input,
            replies,
            checked: None,
        };
        guard.expect("READY")?;
        Ok(guard)
    }
    fn expect(&self, value: &str) -> Result<(), String> {
        match self.replies.recv_timeout(Duration::from_secs(4)) {
            Ok(s) if s == value => Ok(()),
            Ok(s) => Err(s),
            Err(_) => Err("恢复进程无响应，已停止接管".into()),
        }
    }
    fn send(&mut self, value: &str) -> Result<(), String> {
        let pipe = self.input.as_mut().ok_or("恢复进程已关闭")?;
        writeln!(pipe, "{value}")
            .and_then(|_| pipe.flush())
            .map_err(|e| format!("恢复进程已断开：{e}"))
    }
    pub fn set(&mut self, rpm: [u32; 2]) -> Result<(), String> {
        self.send(&format!("SET {} {}", rpm[0], rpm[1]))?;
        self.expect("OK")
    }
    pub fn confirm_cycle(&mut self) {
        self.checked = Some(Instant::now());
    }
    pub fn read(&mut self) -> Result<Reading, String> {
        // A read alone does not certify that the earlier control decision ran.
        if let Some(checked) = self.checked.take() {
            self.send(&format!("READ {}", checked.elapsed().as_millis()))?;
        } else {
            self.send("READ")?;
        }
        let frame = self
            .replies
            .recv_timeout(Duration::from_secs(4))
            .map_err(|_| "恢复进程无转速读数，已停止接管".to_owned())?;
        let json = frame.strip_prefix("READ ").ok_or_else(|| frame.clone())?;
        serde_json::from_str(json).map_err(|error| format!("恢复进程读数无效：{error}"))
    }
    pub fn automatic(&mut self) -> Result<(), String> {
        self.send("AUTO")?;
        self.expect("OK")
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        drop(self.input.take());
        // EOF asks the independent process to restore any armed session before it exits.
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heartbeat_expires_relative_to_the_confirmed_cycle() {
        let now = Instant::now();
        assert_eq!(
            confirmed_until(now, 1200),
            Some(now + Duration::from_millis(6800))
        );
        assert_eq!(confirmed_until(now, 8000), None);
        assert_eq!(confirmed_until(now, u64::MAX), None);
    }
}
