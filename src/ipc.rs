#[cfg(feature = "gui")]
use crate::engine::Reply;
use crate::engine::{EngineHandle, Request};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    io::{self, ErrorKind},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        LocalFree, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::{
        Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{
        ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
        PIPE_ACCESS_DUPLEX,
    },
    System::{
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS,
        },
        Threading::{
            CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
        },
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
    },
};

#[cfg(feature = "gui")]
use windows_sys::Win32::{
    Foundation::GENERIC_READ,
    Storage::FileSystem::{
        CreateFileW, FILE_WRITE_DATA, OPEN_EXISTING, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    },
    System::Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW},
};

const MAX_FRAME: usize = 16 * 1024;
const IDLE_IO: Duration = Duration::from_secs(6);
const REQUEST_IO: Duration = Duration::from_secs(2);
#[cfg(feature = "gui")]
const RESPONSE_IO: Duration = Duration::from_secs(9);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn pipe_name(daemon_pid: u32, diagnostic: bool) -> Vec<u16> {
    let role = if diagnostic { "Diagnostic" } else { "Panel" };
    wide(&format!(
        r"\\.\pipe\XiaoXinFanControl.{role}.v2.{daemon_pid}"
    ))
}

fn event() -> io::Result<OwnedHandle> {
    let handle = unsafe { CreateEventW(null(), 1, 0, null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn create_pipe(diagnostic: bool) -> io::Result<OwnedHandle> {
    // Both executables run elevated. Filtered administrator tokens cannot use
    // this DACL, and lower-integrity processes cannot send control commands.
    let policy = wide("D:P(A;;GA;;;SY)(A;;GA;;;BA)S:(ML;;NW;;;HI)");
    let mut descriptor = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            policy.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let result = open_listener(diagnostic, &security);
    unsafe { LocalFree(descriptor) };
    result
}

fn open_listener(
    diagnostic: bool,
    security: *const SECURITY_ATTRIBUTES,
) -> io::Result<OwnedHandle> {
    let name = pipe_name(std::process::id(), diagnostic);
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            MAX_FRAME as u32,
            MAX_FRAME as u32,
            REQUEST_IO.as_millis() as u32,
            security,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

struct Pipe<'a> {
    handle: OwnedHandle,
    ready: OwnedHandle,
    stop: Option<&'a OwnedHandle>,
}

impl<'a> Pipe<'a> {
    fn new(handle: OwnedHandle, stop: Option<&'a OwnedHandle>) -> io::Result<Self> {
        Ok(Self {
            handle,
            ready: event()?,
            stop,
        })
    }

    fn operation(
        &self,
        deadline: Option<Instant>,
        begin: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> io::Result<u32> {
        let handle = self.handle.as_raw_handle();
        let ready = self.ready.as_raw_handle();
        if unsafe { windows_sys::Win32::System::Threading::ResetEvent(ready) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut op = OVERLAPPED {
            hEvent: ready,
            ..Default::default()
        };
        let mut count = 0;
        if begin(handle, &mut op) != 0 {
            if unsafe { GetOverlappedResult(handle, &op, &mut count, 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(count);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            return Err(error);
        }

        let events = [
            ready,
            self.stop.map_or(null_mut(), AsRawHandle::as_raw_handle),
        ];
        let timeout = deadline.map_or(INFINITE, |time| {
            time.saturating_duration_since(Instant::now())
                .as_millis()
                .min(u128::from(INFINITE - 1)) as u32
        });
        let waited = unsafe {
            WaitForMultipleObjects(
                if self.stop.is_some() { 2 } else { 1 },
                events.as_ptr(),
                0,
                timeout,
            )
        };
        if waited != WAIT_OBJECT_0 {
            let error = match waited {
                WAIT_TIMEOUT => io::Error::new(ErrorKind::TimedOut, "后台通信超时"),
                WAIT_FAILED => io::Error::last_os_error(),
                _ => io::Error::new(ErrorKind::Interrupted, "后台正在退出"),
            };
            // Cancellation is asynchronous. The buffer and OVERLAPPED must
            // remain alive until Windows finishes the cancelled operation.
            unsafe {
                CancelIoEx(handle, &op);
                GetOverlappedResult(handle, &op, &mut count, 1);
            }
            return Err(error);
        }
        if unsafe { GetOverlappedResult(handle, &op, &mut count, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(count)
    }

    fn read_exact(&self, mut buffer: &mut [u8], deadline: Instant) -> io::Result<()> {
        while !buffer.is_empty() {
            let count = self.operation(Some(deadline), |handle, op| unsafe {
                ReadFile(
                    handle,
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    null_mut(),
                    op,
                )
            })? as usize;
            if count == 0 {
                return Err(io::Error::new(ErrorKind::UnexpectedEof, "后台已断开"));
            }
            buffer = &mut buffer[count..];
        }
        Ok(())
    }

    fn write_all(&self, mut buffer: &[u8], deadline: Instant) -> io::Result<()> {
        while !buffer.is_empty() {
            let count = self.operation(Some(deadline), |handle, op| unsafe {
                WriteFile(handle, buffer.as_ptr(), buffer.len() as u32, null_mut(), op)
            })? as usize;
            if count == 0 {
                return Err(io::Error::new(ErrorKind::WriteZero, "后台已断开"));
            }
            buffer = &buffer[count..];
        }
        Ok(())
    }

    fn receive_with_timeouts<T: DeserializeOwned>(
        &self,
        header_timeout: Duration,
        body_timeout: Duration,
    ) -> io::Result<T> {
        let mut header = [0; 4];
        self.read_exact(&mut header, Instant::now() + header_timeout)?;
        let size = u32::from_le_bytes(header) as usize;
        if size == 0 || size > MAX_FRAME {
            return Err(io::Error::new(ErrorKind::InvalidData, "消息长度无效"));
        }
        let mut body = vec![0; size];
        self.read_exact(&mut body, Instant::now() + body_timeout)?;
        serde_json::from_slice(&body).map_err(io::Error::other)
    }

    #[cfg(feature = "gui")]
    fn receive<T: DeserializeOwned>(&self, timeout: Duration) -> io::Result<T> {
        let deadline = Instant::now() + timeout;
        let mut header = [0; 4];
        self.read_exact(&mut header, deadline)?;
        let size = u32::from_le_bytes(header) as usize;
        if size == 0 || size > MAX_FRAME {
            return Err(io::Error::new(ErrorKind::InvalidData, "消息长度无效"));
        }
        let mut body = vec![0; size];
        self.read_exact(&mut body, deadline)?;
        serde_json::from_slice(&body).map_err(io::Error::other)
    }

    fn send(&self, value: &impl Serialize) -> io::Result<()> {
        let body = serde_json::to_vec(value).map_err(io::Error::other)?;
        if body.len() > MAX_FRAME {
            return Err(io::Error::new(ErrorKind::InvalidData, "消息过大"));
        }
        let deadline = Instant::now() + REQUEST_IO;
        self.write_all(&(body.len() as u32).to_le_bytes(), deadline)?;
        self.write_all(&body, deadline)
    }
}

pub struct Server {
    stop: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    pub fn start(engine: EngineHandle, diagnostic: bool) -> io::Result<Self> {
        Self::serve(create_pipe(diagnostic)?, engine, diagnostic, IDLE_IO)
    }

    #[cfg(all(test, feature = "gui"))]
    pub(crate) fn start_test(engine: EngineHandle) -> io::Result<Self> {
        Self::start_test_with_idle(engine, IDLE_IO)
    }

    #[cfg(all(test, feature = "gui"))]
    pub(crate) fn start_test_with_idle(
        engine: EngineHandle,
        idle_timeout: Duration,
    ) -> io::Result<Self> {
        Self::serve(open_listener(false, null())?, engine, false, idle_timeout)
    }

    fn serve(
        handle: OwnedHandle,
        engine: EngineHandle,
        diagnostic: bool,
        idle_timeout: Duration,
    ) -> io::Result<Self> {
        let stop = Arc::new(event()?);
        let stopped = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("fan-ipc".into())
            .spawn(move || {
                let Ok(pipe) = Pipe::new(handle, Some(&stopped)) else {
                    return;
                };
                loop {
                    if unsafe { WaitForSingleObject(stopped.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
                        break;
                    }
                    let result =
                        pipe.operation(None, |handle, op| unsafe { ConnectNamedPipe(handle, op) });
                    if let Err(error) = result {
                        match error.raw_os_error() {
                            Some(code) if code == ERROR_PIPE_CONNECTED as i32 => {}
                            Some(code) if code == ERROR_NO_DATA as i32 => {
                                unsafe { DisconnectNamedPipe(pipe.handle.as_raw_handle()) };
                                continue;
                            }
                            _ => break,
                        }
                    }
                    let mut subscription = None;
                    let mut last = None;
                    while let Ok(request) = pipe.receive_with_timeouts(idle_timeout, REQUEST_IO) {
                        if matches!(request, Request::Watch(_) | Request::Poll(_))
                            && subscription.is_none()
                        {
                            subscription = Some(engine.observe());
                        }
                        let reply = engine.respond(request, last);
                        last = reply
                            .snapshot
                            .as_ref()
                            .map(|snapshot| snapshot.sequence)
                            .or(last);
                        let mut acknowledgement = [0];
                        if pipe.send(&reply).is_err()
                            || pipe
                                .read_exact(&mut acknowledgement, Instant::now() + REQUEST_IO)
                                .is_err()
                            || acknowledgement != [1]
                            || diagnostic
                        {
                            break;
                        }
                    }
                    drop(subscription);
                    unsafe { DisconnectNamedPipe(pipe.handle.as_raw_handle()) };
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        unsafe { SetEvent(self.stop.as_raw_handle()) };
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(feature = "gui")]
pub(crate) struct Client(Pipe<'static>);

#[cfg(feature = "gui")]
impl Client {
    pub fn open(daemon_pid: u32, diagnostic: bool) -> io::Result<Self> {
        let name = pipe_name(daemon_pid, diagnostic);
        unsafe { WaitNamedPipeW(name.as_ptr(), 250) };
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | FILE_WRITE_DATA,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut peer = 0;
        if unsafe { GetNamedPipeServerProcessId(handle.as_raw_handle(), &mut peer) } == 0
            || peer != daemon_pid
        {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "无法确认风扇后台进程",
            ));
        }
        Ok(Self(Pipe::new(handle, None)?))
    }

    pub fn call(&self, request: &Request) -> io::Result<Reply> {
        self.0.send(request)?;
        let reply = self.0.receive(RESPONSE_IO)?;
        self.0.write_all(&[1], Instant::now() + REQUEST_IO)?;
        Ok(reply)
    }
}
