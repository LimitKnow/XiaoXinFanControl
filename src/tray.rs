use std::{
    io,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    sync::atomic::{AtomicU32, Ordering},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, GetLastError, ERROR_CLASS_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT,
        POINT, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
    },
    System::{
        LibraryLoader::GetModuleHandleW,
        Threading::{
            CreateEventW, CreateMutexW, ReleaseMutex, SetEvent, WaitForSingleObject, INFINITE,
        },
    },
    UI::{Shell::*, WindowsAndMessaging::*},
};

pub const TITLE: &str = "小新风扇控制";
const NOTIFICATION: u32 = WM_APP + 1;
const TRAY_ACTION: u32 = WM_APP + 2;
const OPEN_PANEL: usize = 1;
const AUTOMATIC: usize = 2;
const MANUAL: usize = 3;
const CURVE: usize = 4;
const EXIT: usize = 5;
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;
static EXPLORER_RESTARTED: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayCommand {
    Open,
    Automatic,
    Manual,
    Curve,
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn win_error(context: &str) -> String {
    format!("{context}：{}", io::Error::last_os_error())
}

/// A title alone is not an identity. Only a window owned by the daemon's
/// tracked panel process may receive focus or a close request.
fn panel_window(pid: u32) -> Option<HWND> {
    let title = wide(TITLE);
    let mut previous = null_mut();
    loop {
        let window = unsafe { FindWindowExW(null_mut(), previous, null(), title.as_ptr()) };
        if window.is_null() {
            return None;
        }
        let mut owner = 0;
        if unsafe { GetWindowThreadProcessId(window, &mut owner) } != 0 && owner == pid {
            return Some(window);
        }
        previous = window;
    }
}

pub fn focus_panel(pid: u32) -> bool {
    let Some(window) = panel_window(pid) else {
        return false;
    };
    unsafe {
        if IsIconic(window) != 0 {
            ShowWindowAsync(window, SW_RESTORE);
        } else if IsWindowVisible(window) == 0 {
            ShowWindowAsync(window, SW_SHOW);
        }
        SetForegroundWindow(window);
    }
    true
}

pub fn close_panel(pid: u32) -> bool {
    panel_window(pid).is_some_and(|window| unsafe { PostMessageW(window, WM_CLOSE, 0, 0) != 0 })
}

pub struct Instance {
    mutex: HANDLE,
    show: HANDLE,
}

impl Instance {
    pub fn acquire(tray_only: bool) -> Result<Option<Self>, String> {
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
            match WaitForSingleObject(mutex, 0) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Some(Self { mutex, show })),
                WAIT_TIMEOUT => {
                    let result = if !tray_only && SetEvent(show) == 0 {
                        Err(win_error("无法唤醒已运行的程序"))
                    } else {
                        Ok(None)
                    };
                    CloseHandle(show);
                    CloseHandle(mutex);
                    result
                }
                _ => {
                    let error = win_error("无法检查程序实例");
                    CloseHandle(show);
                    CloseHandle(mutex);
                    Err(error)
                }
            }
        }
    }

    pub fn run_tray(
        &self,
        open_first: bool,
        mut handler: impl FnMut(TrayCommand) -> Result<(), String>,
    ) -> Result<(), String> {
        unsafe {
            let window = create_tray_window()?;
            let tray = Notification::new(window);
            let mut open = open_first;
            let mut ready = false;
            // Explorer's notification area may come up after a logon task.
            for attempt in 0..12 {
                if tray.add() {
                    ready = true;
                    break;
                }
                if attempt < 11 && WaitForSingleObject(self.show, 500) == WAIT_OBJECT_0 {
                    open = true;
                }
            }
            if !ready {
                return Err("Windows 通知区域暂时不可用".into());
            }
            let mut dispatch = |command| {
                if let Err(error) = handler(command) {
                    MessageBoxW(
                        window,
                        wide(&error).as_ptr(),
                        wide(TITLE).as_ptr(),
                        MB_OK | MB_ICONERROR,
                    );
                }
            };
            if open {
                dispatch(TrayCommand::Open);
            }
            loop {
                match MsgWaitForMultipleObjectsEx(
                    1,
                    &self.show,
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                ) {
                    WAIT_OBJECT_0 => dispatch(TrayCommand::Open),
                    reason if reason == WAIT_OBJECT_0 + 1 => {
                        let mut message: MSG = zeroed();
                        while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                            if message.message == WM_QUIT {
                                return Ok(());
                            }
                            if message.hwnd == window && message.message == TRAY_ACTION {
                                let command = match message.wParam {
                                    OPEN_PANEL => TrayCommand::Open,
                                    AUTOMATIC => TrayCommand::Automatic,
                                    MANUAL => TrayCommand::Manual,
                                    CURVE => TrayCommand::Curve,
                                    EXIT => return Ok(()),
                                    _ => continue,
                                };
                                dispatch(command);
                            } else {
                                TranslateMessage(&message);
                                DispatchMessageW(&message);
                            }
                        }
                    }
                    _ => return Err(win_error("托盘消息循环失败")),
                }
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

unsafe fn create_tray_window() -> Result<HWND, String> {
    let class_name = wide("XiaoXinFanControl.Tray");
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
    // Only the shell's callback and Explorer restart broadcast cross UIPI.
    if restart != 0 {
        ChangeWindowMessageFilterEx(window, restart, MSGFLT_ALLOW, null_mut());
    }
    ChangeWindowMessageFilterEx(window, NOTIFICATION, MSGFLT_ALLOW, null_mut());
    Ok(window)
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
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = NOTIFICATION;
        data.hIcon = icon;
        let tooltip = wide(TITLE);
        data.szTip[..tooltip.len()].copy_from_slice(&tooltip);
        Self(data)
    }

    unsafe fn add(&self) -> bool {
        if Shell_NotifyIconW(NIM_ADD, &self.0) == 0 {
            return false;
        }
        let mut data = self.0;
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &data);
        true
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
        // Explorer forgot the icon, but this process still owns the window.
        let icon = std::mem::ManuallyDrop::new(Notification::new(window));
        icon.add();
        return 0;
    }
    match msg {
        NOTIFICATION => match lp as u32 & 0xFFFF {
            NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP => {
                PostMessageW(window, TRAY_ACTION, OPEN_PANEL, 0);
            }
            WM_RBUTTONUP | WM_CONTEXTMENU => menu(window),
            _ => {}
        },
        WM_CLOSE => {
            PostMessageW(window, TRAY_ACTION, EXIT, 0);
        }
        WM_ENDSESSION if wp != 0 => {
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
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    for (id, label) in [
        (AUTOMATIC, "恢复固件自动"),
        (MANUAL, "应用手动配置"),
        (CURVE, "应用温控曲线"),
    ] {
        AppendMenuW(menu, MF_STRING, id, wide(label).as_ptr());
    }
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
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
        if selected != 0 {
            PostMessageW(window, TRAY_ACTION, selected, 0);
        } else {
            let icon = std::mem::ManuallyDrop::new(Notification::new(window));
            Shell_NotifyIconW(NIM_SETFOCUS, &icon.0);
        }
    }
    DestroyMenu(menu);
}
