use crate::control::Mode;
use std::{
    collections::VecDeque,
    io,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicIsize, AtomicU32, Ordering},
        Arc, Mutex,
    },
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, GetLastError, ERROR_CLASS_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT,
        POINT, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
    },
    System::{
        LibraryLoader::GetModuleHandleW,
        Power::{
            RegisterSuspendResumeNotification, UnregisterSuspendResumeNotification, HPOWERNOTIFY,
        },
        Threading::{
            CreateEventW, CreateMutexW, ReleaseMutex, SetEvent, WaitForSingleObject, INFINITE,
        },
    },
    UI::{Shell::*, WindowsAndMessaging::*},
};

pub const TITLE: &str = "小新风扇控制";
const NOTIFICATION: u32 = WM_APP + 1;
const TRAY_ACTION: u32 = WM_APP + 2;
const TRAY_MENU: u32 = WM_APP + 3;
const TRAY_REFRESH: u32 = WM_APP + 4;
const TRAY_ERROR: u32 = WM_APP + 5;
const TRAY_POWER: u32 = WM_APP + 6;
const TRAY_REBUILD: u32 = WM_APP + 7;
const OPEN_PANEL: usize = 1;
const AUTOMATIC: usize = 2;
const MANUAL: usize = 3;
const CURVE: usize = 4;
const EXIT: usize = 5;
const PROFILE_BASE: usize = 100;
const MAX_MENU_PROFILES: usize = 32;
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;
static EXPLORER_RESTARTED: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayCommand {
    Open,
    Automatic,
    Manual,
    Curve,
    SelectProfile(usize),
    Resume,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrayStatus {
    pub mode: Mode,
    pub active_profile: usize,
    pub profiles: Vec<String>,
}

#[derive(Clone)]
pub struct TrayNotifier {
    hwnd: Arc<AtomicIsize>,
    errors: Arc<Mutex<VecDeque<String>>>,
}

impl TrayNotifier {
    fn new(window: HWND) -> Self {
        Self {
            hwnd: Arc::new(AtomicIsize::new(window as isize)),
            errors: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    fn detach(&self) {
        self.hwnd.store(0, Ordering::Release);
    }

    pub fn refresh(&self) {
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            unsafe { PostMessageW(raw as HWND, TRAY_REFRESH, 0, 0) };
        }
    }

    pub fn report_error(&self, error: String) {
        if let Ok(mut queue) = self.errors.lock() {
            if queue.len() < 8 {
                queue.push_back(error);
            }
        }
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            unsafe { PostMessageW(raw as HWND, TRAY_ERROR, 0, 0) };
        }
    }

    fn take_error(&self) -> Option<String> {
        self.errors.lock().ok()?.pop_front()
    }
}

struct DetachOnDrop(TrayNotifier);

impl Drop for DetachOnDrop {
    fn drop(&mut self) {
        self.0.detach();
    }
}

struct PowerNotification(HPOWERNOTIFY);

impl PowerNotification {
    unsafe fn register(window: HWND) -> Option<Self> {
        let handle =
            RegisterSuspendResumeNotification(window.cast(), DEVICE_NOTIFY_WINDOW_HANDLE);
        (handle != 0).then_some(Self(handle))
    }
}

impl Drop for PowerNotification {
    fn drop(&mut self) {
        unsafe {
            UnregisterSuspendResumeNotification(self.0);
        }
    }
}

struct SuspendHook {
    window: HWND,
    callback: *mut Box<dyn Fn()>,
}

impl SuspendHook {
    unsafe fn install(window: HWND, callback: Box<dyn Fn()>) -> Self {
        let callback = Box::into_raw(Box::new(callback));
        SetWindowLongPtrW(window, GWLP_USERDATA, callback as isize);
        Self { window, callback }
    }
}

impl Drop for SuspendHook {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            drop(Box::from_raw(self.callback));
        }
    }
}

fn truncate_utf16(text: &str, max_units: usize) -> String {
    let mut out = String::new();
    let mut units = 0;
    for ch in text.chars() {
        let len = ch.len_utf16();
        if units + len > max_units {
            break;
        }
        out.push(ch);
        units += len;
    }
    out
}

pub(crate) fn format_tooltip(status: &TrayStatus) -> String {
    let mode_label = match status.mode {
        Mode::Automatic => "固件自动",
        Mode::Manual => "手动调速",
        Mode::Curve => "温控曲线",
    };
    let profile = status
        .profiles
        .get(status.active_profile)
        .map(String::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let text = match profile {
        Some(name) => format!("{TITLE} · {mode_label}（{name}）"),
        None => format!("{TITLE} · {mode_label}"),
    };
    truncate_utf16(&text, 127)
}

fn escape_menu_label(label: &str) -> String {
    label.replace('&', "&&")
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
        mut status_provider: impl FnMut() -> TrayStatus,
        mut on_ready: impl FnMut(TrayNotifier),
        on_suspend: impl Fn(&TrayNotifier) + 'static,
        mut handler: impl FnMut(TrayCommand, &TrayNotifier),
    ) -> Result<(), String> {
        unsafe {
            let window = create_tray_window()?;
            // Drop order is reverse of declaration: unregister power notifications first,
            // then clear GWLP_USERDATA and detach notifier, and destroy the window last.
            let mut tray = Notification::new(window, &format_tooltip(&status_provider()));
            let notifier = TrayNotifier::new(window);
            let _detach = DetachOnDrop(notifier.clone());
            let suspend_notifier = notifier.clone();
            let _suspend_hook = SuspendHook::install(
                window,
                Box::new(move || on_suspend(&suspend_notifier)),
            );
            let _power = PowerNotification::register(window);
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
            on_ready(notifier.clone());
            tray.set_tooltip(&format_tooltip(&status_provider()));
            if open {
                handler(TrayCommand::Open, &notifier);
            }
            loop {
                match MsgWaitForMultipleObjectsEx(
                    1,
                    &self.show,
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                ) {
                    WAIT_OBJECT_0 => handler(TrayCommand::Open, &notifier),
                    reason if reason == WAIT_OBJECT_0 + 1 => {
                        let mut message: MSG = zeroed();
                        while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                            if message.message == WM_QUIT {
                                return Ok(());
                            }
                            if message.hwnd == window {
                                match message.message {
                                    TRAY_ACTION => {
                                        let command = match message.wParam {
                                            OPEN_PANEL => TrayCommand::Open,
                                            AUTOMATIC => TrayCommand::Automatic,
                                            MANUAL => TrayCommand::Manual,
                                            CURVE => TrayCommand::Curve,
                                            EXIT => return Ok(()),
                                            id if id >= PROFILE_BASE
                                                && id < PROFILE_BASE + MAX_MENU_PROFILES =>
                                            {
                                                TrayCommand::SelectProfile(id - PROFILE_BASE)
                                            }
                                            _ => continue,
                                        };
                                        handler(command, &notifier);
                                        continue;
                                    }
                                    TRAY_MENU => {
                                        let status = status_provider();
                                        tray.set_tooltip(&format_tooltip(&status));
                                        show_menu(window, &tray, &status);
                                        continue;
                                    }
                                    TRAY_REFRESH => {
                                        tray.set_tooltip(&format_tooltip(&status_provider()));
                                        continue;
                                    }
                                    TRAY_REBUILD => {
                                        tray.update_tip_buffer(&format_tooltip(&status_provider()));
                                        tray.add();
                                        continue;
                                    }
                                    TRAY_ERROR => {
                                        tray.set_tooltip(&format_tooltip(&status_provider()));
                                        while let Some(error) = notifier.take_error() {
                                            MessageBoxW(
                                                window,
                                                wide(&error).as_ptr(),
                                                wide(TITLE).as_ptr(),
                                                MB_OK | MB_ICONERROR,
                                            );
                                        }
                                        continue;
                                    }
                                    TRAY_POWER => {
                                        if message.wParam as u32 == PBT_APMRESUMEAUTOMATIC {
                                            handler(TrayCommand::Resume, &notifier);
                                        }
                                        continue;
                                    }
                                    _ => {}
                                }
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

struct Notification {
    data: NOTIFYICONDATAW,
    last_tip: String,
}

pub(crate) fn load_app_icon(width: i32, height: i32) -> HICON {
    unsafe {
        LoadImageW(
            GetModuleHandleW(null()),
            101usize as *const u16,
            IMAGE_ICON,
            width,
            height,
            LR_SHARED,
        )
    }
}

impl Notification {
    unsafe fn new(window: HWND, tooltip: &str) -> Self {
        let icon = load_app_icon(GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        let mut data: NOTIFYICONDATAW = zeroed();
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = window;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = NOTIFICATION;
        data.hIcon = icon;
        let mut notification = Self {
            data,
            last_tip: String::new(),
        };
        notification.update_tip_buffer(tooltip);
        notification
    }

    fn update_tip_buffer(&mut self, tooltip: &str) {
        let clamped = truncate_utf16(tooltip, self.data.szTip.len() - 1);
        let encoded = wide(&clamped);
        self.data.szTip.fill(0);
        self.data.szTip[..encoded.len()].copy_from_slice(&encoded);
        self.last_tip = clamped;
    }

    unsafe fn set_tooltip(&mut self, tooltip: &str) {
        let clamped = truncate_utf16(tooltip, self.data.szTip.len() - 1);
        if self.last_tip == clamped {
            return;
        }
        self.update_tip_buffer(&clamped);
        Shell_NotifyIconW(NIM_MODIFY, &self.data);
    }

    unsafe fn add(&self) -> bool {
        if Shell_NotifyIconW(NIM_ADD, &self.data) == 0 {
            return false;
        }
        let mut data = self.data;
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &data);
        true
    }
}

impl Drop for Notification {
    fn drop(&mut self) {
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &self.data);
            DestroyWindow(self.data.hWnd);
        }
    }
}

unsafe extern "system" fn tray_window(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != 0 && msg == EXPLORER_RESTARTED.load(Ordering::Relaxed) {
        // Explorer forgot the icon, but this process still owns the window.
        PostMessageW(window, TRAY_REBUILD, 0, 0);
        return 0;
    }
    match msg {
        NOTIFICATION => match lp as u32 & 0xFFFF {
            NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP => {
                PostMessageW(window, TRAY_ACTION, OPEN_PANEL, 0);
            }
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                PostMessageW(window, TRAY_MENU, 0, 0);
            }
            _ => {}
        },
        WM_POWERBROADCAST => match wp as u32 {
            PBT_APMSUSPEND => {
                EndMenu();
                let ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Box<dyn Fn()>;
                if !ptr.is_null() {
                    (*ptr)();
                }
                return 1;
            }
            PBT_APMRESUMEAUTOMATIC => {
                PostMessageW(window, TRAY_POWER, PBT_APMRESUMEAUTOMATIC as usize, 0);
                return 1;
            }
            _ => return 1,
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

unsafe fn show_menu(window: HWND, tray: &Notification, status: &TrayStatus) {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    AppendMenuW(menu, MF_STRING, OPEN_PANEL, wide("打开控制面板").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    let active_mode_id = match status.mode {
        Mode::Automatic => AUTOMATIC,
        Mode::Manual => MANUAL,
        Mode::Curve => CURVE,
    };
    for (id, label) in [
        (AUTOMATIC, "恢复固件自动"),
        (MANUAL, "应用手动配置"),
        (CURVE, "应用温控曲线"),
    ] {
        let flags = MF_STRING | if id == active_mode_id { MF_CHECKED } else { 0 };
        AppendMenuW(menu, flags, id, wide(label).as_ptr());
    }
    if !status.profiles.is_empty() {
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        for (index, name) in status.profiles.iter().take(MAX_MENU_PROFILES).enumerate() {
            let flags = MF_STRING
                | if index == status.active_profile {
                    MF_CHECKED
                } else {
                    0
                };
            let label = format!("预设：{}", escape_menu_label(name));
            AppendMenuW(menu, flags, PROFILE_BASE + index, wide(&label).as_ptr());
        }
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
            Shell_NotifyIconW(NIM_SETFOCUS, &tray.data);
        }
    }
    DestroyMenu(menu);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_formats_mode_and_active_profile_and_respects_utf16_limit() {
        let status = TrayStatus {
            mode: Mode::Curve,
            active_profile: 1,
            profiles: vec!["静音".into(), "均衡".into(), "强冷".into()],
        };
        assert_eq!(format_tooltip(&status), "小新风扇控制 · 温控曲线（均衡）");

        let long_status = TrayStatus {
            mode: Mode::Manual,
            active_profile: 0,
            profiles: vec!["超长预设名称".repeat(40)],
        };
        let tip = format_tooltip(&long_status);
        assert!(tip.encode_utf16().count() <= 127);
    }
}
