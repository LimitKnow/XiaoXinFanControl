use std::{
    io,
    mem::{size_of, zeroed},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc, Arc,
    },
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, GetLastError, ERROR_CLASS_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT,
        POINT, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM,
    },
    System::{
        LibraryLoader::GetModuleHandleW,
        Threading::{
            CreateEventW, CreateMutexW, GetCurrentProcessId, ReleaseMutex, ResetEvent, SetEvent,
            WaitForSingleObject, INFINITE,
        },
    },
    UI::{Shell::*, WindowsAndMessaging::*},
};

pub const TITLE: &str = "小新风扇控制";
const NOTIFICATION: u32 = WM_APP + 1;
const TRAY_ACTION: u32 = WM_APP + 2;
const WINDOW_TRAY_CLASS: &str = "XiaoXinFanControl.WindowTray";
const OPEN_PANEL: usize = 1;
const EXIT: usize = 2;
static EXPLORER_RESTARTED: AtomicU32 = AtomicU32::new(0);

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn win_error(context: &str) -> String {
    format!("{context}：{}", io::Error::last_os_error())
}

unsafe fn show_panel(window: HWND) {
    if IsIconic(window) != 0 {
        ShowWindowAsync(window, SW_RESTORE);
    } else if IsWindowVisible(window) == 0 {
        ShowWindowAsync(window, SW_SHOW);
    }
    SetForegroundWindow(window);
}

pub struct Instance {
    mutex: HANDLE,
    show: HANDLE,
}

impl Instance {
    pub fn acquire(handoff: bool, tray_only: bool) -> Result<Option<Self>, String> {
        unsafe {
            let mutex = CreateMutexW(null(), 0, wide(r"Local\XiaoXinFanControl.UI").as_ptr());
            if mutex.is_null() {
                return Err(win_error("无法锁定程序实例"));
            }
            let show = CreateEventW(null(), 0, 0, wide(r"Local\XiaoXinFanControl.Show").as_ptr());
            if show.is_null() {
                let error = win_error("无法打开程序唤醒事件");
                CloseHandle(mutex);
                return Err(error);
            }
            let timeout = if handoff { 8000 } else { 0 };
            match WaitForSingleObject(mutex, timeout) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => {
                    if handoff {
                        ResetEvent(show);
                    }
                    Ok(Some(Self { mutex, show }))
                }
                _ => {
                    if !tray_only {
                        let window = FindWindowW(null(), wide(TITLE).as_ptr());
                        if window.is_null() {
                            SetEvent(show);
                        } else {
                            show_panel(window);
                        }
                    }
                    CloseHandle(show);
                    CloseHandle(mutex);
                    if handoff {
                        Err("托盘进程等待主窗口退出超时".into())
                    } else {
                        Ok(None)
                    }
                }
            }
        }
    }

    /// Returns true to open the GUI. Until then the process has no renderer,
    /// sensor workers or PawnIO handles.
    pub fn wait_in_tray(&self) -> Result<bool, String> {
        unsafe {
            let window = create_tray_window("XiaoXinFanControl.Tray")?;
            let tray = Notification::new(window);
            let mut ready = false;
            for attempt in 0..12 {
                if tray.add() {
                    ready = true;
                    break;
                }
                if attempt < 11 && WaitForSingleObject(self.show, 500) == WAIT_OBJECT_0 {
                    return Ok(true);
                }
            }
            if !ready {
                return Err("Windows 通知区域暂时不可用".into());
            }
            loop {
                match MsgWaitForMultipleObjects(1, &self.show, 0, INFINITE, QS_ALLINPUT) {
                    WAIT_OBJECT_0 => return Ok(true),
                    reason if reason == WAIT_OBJECT_0 + 1 => {
                        let mut message: MSG = zeroed();
                        while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                            if message.message == WM_QUIT {
                                return Ok(message.wParam == OPEN_PANEL);
                            }
                            if message.hwnd == window && message.message == TRAY_ACTION {
                                return Ok(message.wParam == OPEN_PANEL);
                            }
                            TranslateMessage(&message);
                            DispatchMessageW(&message);
                        }
                    }
                    _ => return Err(win_error("托盘消息循环失败")),
                }
            }
        }
    }
}

/// Notification area host for an existing panel. It only manages visibility
/// and leaves the original process, window and controller in place.
pub struct WindowTray {
    panel: HWND,
    window: HWND,
    stop: Arc<OwnedHandle>,
    stopped: mpsc::Receiver<()>,
}

impl WindowTray {
    pub fn start() -> Result<Self, String> {
        let panel = unsafe {
            let window = FindWindowW(null(), wide(TITLE).as_ptr());
            let mut owner = 0;
            if window.is_null()
                || GetWindowThreadProcessId(window, &mut owner) == 0
                || owner != GetCurrentProcessId()
            {
                return Err("找不到本程序的控制面板窗口".into());
            }
            window
        };
        let stop = unsafe {
            let event = CreateEventW(null(), 1, 0, null());
            if event.is_null() {
                return Err(win_error("无法创建托盘退出事件"));
            }
            Arc::new(OwnedHandle::from_raw_handle(event))
        };
        let worker_stop = Arc::clone(&stop);
        let (ready, started) = mpsc::sync_channel(1);
        let (done, stopped) = mpsc::sync_channel(1);
        let panel_address = panel as usize;
        thread::Builder::new()
            .name("notification-area".into())
            .spawn(move || {
                let result = unsafe {
                    run_window_tray(panel_address as HWND, worker_stop.as_raw_handle(), &ready)
                };
                if let Err(error) = result {
                    let _ = ready.try_send(Err(error));
                }
                let _ = done.send(());
            })
            .map_err(|err| format!("无法启动托盘线程：{err}"))?;
        match started.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(window_address)) => Ok(Self {
                panel,
                window: window_address as HWND,
                stop,
                stopped,
            }),
            Ok(Err(error)) => Err(error),
            Err(_) => {
                unsafe { SetEvent(stop.as_raw_handle()) };
                Err("等待通知区域响应超时".into())
            }
        }
    }

    pub fn hide(&self) -> Result<(), String> {
        unsafe {
            if IsWindow(self.window) == 0 || IsWindow(self.panel) == 0 {
                return Err("托盘或控制面板窗口已关闭".into());
            }
            ShowWindow(self.panel, SW_HIDE);
        }
        Ok(())
    }
}

impl Drop for WindowTray {
    fn drop(&mut self) {
        unsafe {
            SetEvent(self.stop.as_raw_handle());
            PostMessageW(self.window, WM_CANCELMODE, 0, 0);
        }
        // The popup menu has its own modal loop. Never block application exit
        // indefinitely if Explorer or a menu is unresponsive.
        let _ = self.stopped.recv_timeout(Duration::from_millis(400));
    }
}

unsafe fn create_tray_window(name: &str) -> Result<HWND, String> {
    let class_name = wide(name);
    let module = GetModuleHandleW(null());
    let class = WNDCLASSW {
        lpfnWndProc: Some(tray_window),
        hInstance: module,
        lpszClassName: class_name.as_ptr(),
        ..zeroed()
    };
    if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(win_error("无法注册托盘窗口"));
    }
    let window = CreateWindowExW(
        WS_EX_TOOLWINDOW,
        class_name.as_ptr(),
        null(),
        WS_POPUP,
        0,
        0,
        0,
        0,
        null_mut(),
        null_mut(),
        module,
        null(),
    );
    if window.is_null() {
        return Err(win_error("无法创建托盘窗口"));
    }
    let restart = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
    EXPLORER_RESTARTED.store(restart, Ordering::Relaxed);
    // Permit only the Shell callback and Explorer broadcast across integrity levels.
    if restart != 0 {
        ChangeWindowMessageFilterEx(window, restart, MSGFLT_ALLOW, null_mut());
    }
    ChangeWindowMessageFilterEx(window, NOTIFICATION, MSGFLT_ALLOW, null_mut());
    Ok(window)
}

unsafe fn run_window_tray(
    panel: HWND,
    stop: HANDLE,
    ready: &mpsc::SyncSender<Result<usize, String>>,
) -> Result<(), String> {
    let window = create_tray_window(WINDOW_TRAY_CLASS)?;
    let tray = Notification::new(window);
    if !tray.add() {
        return Err("Windows 通知区域暂时不可用".into());
    }
    if ready.send(Ok(window as usize)).is_err() {
        return Ok(());
    }
    loop {
        match MsgWaitForMultipleObjects(1, &stop, 0, INFINITE, QS_ALLINPUT) {
            WAIT_OBJECT_0 => return Ok(()),
            reason if reason == WAIT_OBJECT_0 + 1 => {
                let mut message: MSG = zeroed();
                while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if message.message == WM_QUIT {
                        return Ok(());
                    }
                    if message.hwnd == window && message.message == TRAY_ACTION {
                        match message.wParam {
                            OPEN_PANEL => show_panel(panel),
                            EXIT => {
                                PostMessageW(panel, WM_CLOSE, 0, 0);
                            }
                            _ => {}
                        }
                        continue;
                    }
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            _ => {
                show_panel(panel);
                return Err(win_error("托盘消息循环失败"));
            }
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.mutex);
            CloseHandle(self.mutex);
            CloseHandle(self.show);
        }
    }
}

struct Notification(NOTIFYICONDATAW);

impl Notification {
    unsafe fn new(window: HWND) -> Self {
        let icon = LoadImageW(
            GetModuleHandleW(null()),
            101usize as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        );
        let mut data: NOTIFYICONDATAW = zeroed();
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = window;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = NOTIFICATION;
        data.hIcon = icon;
        let tooltip = wide(TITLE);
        data.szTip[..tooltip.len()].copy_from_slice(&tooltip);
        Self(data)
    }
    unsafe fn add(&self) -> bool {
        Shell_NotifyIconW(NIM_ADD, &self.0) != 0
    }
}

impl Drop for Notification {
    fn drop(&mut self) {
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &self.0);
            DestroyWindow(self.0.hWnd);
        }
    }
}

unsafe extern "system" fn tray_window(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != 0 && msg == EXPLORER_RESTARTED.load(Ordering::Relaxed) {
        // Re-add after Explorer restarts. Ownership remains with the original guard.
        let icon = std::mem::ManuallyDrop::new(Notification::new(window));
        icon.add();
        return 0;
    }
    match msg {
        NOTIFICATION => match lp as u32 {
            WM_LBUTTONUP => {
                PostMessageW(window, TRAY_ACTION, OPEN_PANEL, 0);
            }
            WM_RBUTTONUP | WM_CONTEXTMENU => menu(window),
            _ => {}
        },
        WM_CLOSE => {
            PostMessageW(window, TRAY_ACTION, EXIT, 0);
        }
        _ => return DefWindowProcW(window, msg, wp, lp),
    }
    0
}

unsafe fn menu(window: HWND) {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    AppendMenuW(menu, MF_STRING, OPEN_PANEL, wide("打开控制面板").as_ptr());
    AppendMenuW(menu, MF_STRING, EXIT, wide("退出").as_ptr());
    let mut point: POINT = zeroed();
    if GetCursorPos(&mut point) != 0 {
        SetForegroundWindow(window);
        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            window,
            null(),
        ) as usize;
        PostMessageW(window, WM_NULL, 0, 0);
        if selected == OPEN_PANEL || selected == EXIT {
            PostMessageW(window, TRAY_ACTION, selected, 0);
        }
    }
    DestroyMenu(menu);
}
