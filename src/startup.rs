use std::{
    env,
    ffi::{c_void, OsString},
    fs, io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::{self, NonNull},
    slice, thread,
};

use windows_sys::{
    core::{BSTR, GUID, HRESULT, IUnknown_Vtbl, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            CloseHandle, DISP_E_EXCEPTION, ERROR_INSUFFICIENT_BUFFER, GetLastError, HANDLE,
            LocalFree, RPC_E_CHANGED_MODE, S_FALSE, S_OK, SysAllocString, SysFreeString,
            SysStringLen, VARIANT_FALSE, VARIANT_TRUE,
        },
        Security::{
            Authorization::ConvertSidToStringSidW, GetTokenInformation, LookupAccountNameW, PSID,
            SID_NAME_USE, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::{
            Com::{
                CLSIDFromProgID, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance,
                CoInitializeEx, CoUninitialize, DISPATCH_METHOD, DISPATCH_PROPERTYGET,
                DISPATCH_PROPERTYPUT, DISPPARAMS, EXCEPINFO,
            },
            Ole::DISPID_PROPERTYPUT,
            Threading::{GetCurrentProcess, OpenProcessToken},
            Variant::{
                VARIANT, VT_BOOL, VT_BSTR, VT_DISPATCH, VT_EMPTY, VT_I2, VT_I4, VT_INT, VT_NULL,
                VT_UI4, VariantClear, VariantInit,
            },
        },
    },
};

const INSTALL_KEY: &str = r"SOFTWARE\XiaoXinFanControl";
const WINDOWS_SETUP_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion";
const APP_DIRECTORY: &str = "XiaoXinFanControl";
const EXE_NAME: &str = "XiaoXinFanControl.exe";
const TASK_SOURCE: &str = "XiaoXinFanControl-82L5-UserLogon";
const TASK_DESCRIPTION: &str = "Launch XiaoXin Fan Control when this user signs in";
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const INSTALL_REQUIRED: &str = "开机自启需要通过正式安装程序安装，并从 Program Files 中启动。";

const LOCALE_USER_DEFAULT: u32 = 0x0400;
const HRESULT_FILE_NOT_FOUND: HRESULT = 0x8007_0002_u32 as i32;
const IID_NULL: GUID = GUID {
    data1: 0,
    data2: 0,
    data3: 0,
    data4: [0; 8],
};
const IID_IDISPATCH: GUID = GUID::from_u128(0x0002_0400_0000_0000_C000_0000_0000_0046);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct State {
    pub enabled: bool,
    pub tray: bool,
}

#[link(name = "kernel32")]
extern "system" {
    fn CompareStringOrdinal(
        first: *const u16,
        first_len: i32,
        second: *const u16,
        second_len: i32,
        ignore_case: i32,
    ) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        key: isize,
        subkey: *const u16,
        name: *const u16,
        flags: u32,
        value_type: *mut u32,
        data: *mut c_void,
        size: *mut u32,
    ) -> i32;
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn registry_path(subkey: &str, value_name: &str) -> Result<Option<PathBuf>, String> {
    const LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
    const REG_SZ_64: u32 = 0x0001_0002;
    let key = wide(subkey);
    let name = wide(value_name);
    let mut size = 0;
    let read = |data: *mut c_void, size: &mut u32| unsafe {
        RegGetValueW(
            LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            REG_SZ_64,
            ptr::null_mut(),
            data,
            size,
        )
    };
    let error = |code| {
        format!(
            "读取安装路径 {value_name} 失败：{}",
            io::Error::from_raw_os_error(code)
        )
    };
    match read(ptr::null_mut(), &mut size) {
        0 => {}
        2 | 3 => return Ok(None),
        code => return Err(error(code)),
    }
    if size == 0 || size > 65_536 {
        return Err(format!("安装路径 {value_name} 无效"));
    }
    // Allow space for a terminating null even if an older installer omitted it.
    let mut buffer = vec![0u16; size.div_ceil(2) as usize + 1];
    size = (buffer.len() * 2) as u32;
    let code = read(buffer.as_mut_ptr().cast(), &mut size);
    if code != 0 {
        return Err(error(code));
    }
    let len = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    let directory = PathBuf::from(OsString::from_wide(&buffer[..len]));
    let local_drive = matches!(
        directory.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    );
    if !local_drive
        || !directory.is_absolute()
        || directory
            .components()
            .any(|part| part == Component::ParentDir)
    {
        return Err(format!("安装路径 {value_name} 必须是本机磁盘上的绝对路径"));
    }
    Ok(Some(directory))
}

fn same_windows_path(first: &Path, second: &Path) -> bool {
    const EQUAL: i32 = 2;
    let first: Vec<u16> = first.as_os_str().encode_wide().collect();
    let second: Vec<u16> = second.as_os_str().encode_wide().collect();
    unsafe {
        CompareStringOrdinal(
            first.as_ptr(),
            first.len() as i32,
            second.as_ptr(),
            second.len() as i32,
            1,
        ) == EQUAL
    }
}

fn verified_executable() -> Result<PathBuf, String> {
    let registered = registry_path(INSTALL_KEY, "InstallPath")?.ok_or(INSTALL_REQUIRED)?;
    // Inno Setup's {commonpf64} uses this 64-bit machine value as well.
    let program_files = registry_path(WINDOWS_SETUP_KEY, "ProgramFilesDir")?
        .ok_or("无法定位 Windows 的 64 位 Program Files 目录")?;
    let expected = program_files.join(APP_DIRECTORY);
    if !same_windows_path(&registered, &expected) {
        return Err(INSTALL_REQUIRED.into());
    }

    let executable = expected.join(EXE_NAME);
    // Task Scheduler expands Windows environment variables in action paths.
    if executable
        .as_os_str()
        .encode_wide()
        .any(|unit| unit == u16::from(b'%'))
    {
        return Err(INSTALL_REQUIRED.into());
    }
    for path in executable.ancestors() {
        let metadata = fs::symlink_metadata(path).map_err(|_| INSTALL_REQUIRED)?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || path == executable && !metadata.is_file()
        {
            return Err(INSTALL_REQUIRED.into());
        }
    }

    let installed = fs::canonicalize(&executable).map_err(|_| INSTALL_REQUIRED)?;
    let mut exact = OsString::from(r"\\?\");
    exact.push(executable.as_os_str());
    let current = env::current_exe().map_err(|_| INSTALL_REQUIRED)?;
    if !same_windows_path(&installed, Path::new(&exact))
        || !(same_windows_path(&current, &executable) || same_windows_path(&current, &installed))
        || fs::canonicalize(current).map_err(|_| INSTALL_REQUIRED)? != installed
    {
        return Err(INSTALL_REQUIRED.into());
    }
    Ok(executable)
}

pub fn status() -> Result<State, String> {
    run_scheduler(Operation::Status, &verified_executable()?)
}

pub fn configure(enabled: bool, tray: bool) -> Result<State, String> {
    let operation = match (enabled, tray) {
        (false, _) => Operation::Remove,
        (true, false) => Operation::Window,
        (true, true) => Operation::Tray,
    };
    run_scheduler(operation, &verified_executable()?)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Operation {
    Status,
    Remove,
    Window,
    Tray,
}

fn run_scheduler(operation: Operation, executable: &Path) -> Result<State, String> {
    let exe = executable.to_path_buf();
    let handle = thread::Builder::new()
        .name("startup-com".into())
        .spawn(move || execute_scheduler(operation, &exe))
        .map_err(|error| format!("启动任务计划工作线程失败：{error}"))?;
    handle
        .join()
        .map_err(|_| "任务计划工作线程异常终止".to_string())?
}

fn execute_scheduler(operation: Operation, executable: &Path) -> Result<State, String> {
    let _com = ComGuard::init()?;
    let sid = current_user_sid()?;
    let name = format!("XiaoXinFanControl.{sid}");
    let working_directory = executable
        .parent()
        .ok_or_else(|| "可执行文件路径缺少父目录".to_string())?;
    let service = TaskService::connect()?;
    let root = service.root_folder()?;
    let mut task = find_owned_task(&root, &name, &sid, executable)?;

    match operation {
        Operation::Status => {}
        Operation::Remove => {
            if task.is_some() {
                root.call_void("DeleteTask", &mut [Variant::bstr(&name)?, Variant::i32(0)])
                    .map_err(|error| format!("删除开机自启任务失败：{error}"))?;
            }
            task = find_owned_task(&root, &name, &sid, executable)?;
            if task.is_some() {
                return Err("删除开机自启任务后任务仍然存在".into());
            }
        }
        Operation::Window | Operation::Tray => {
            if !executable.is_file() {
                return Err(format!("已安装的可执行文件缺失：{}", executable.display()));
            }
            let exe_str = executable
                .to_str()
                .ok_or_else(|| "可执行文件路径包含无效 UTF-8 字符".to_string())?;
            let workdir_str = working_directory
                .to_str()
                .ok_or_else(|| "工作目录路径包含无效 UTF-8 字符".to_string())?;

            let definition = service
                .call("NewTask", &mut [Variant::i32(0)])
                .map_err(|error| format!("创建任务定义失败：{error}"))?
                .as_dispatch()?;

            let reg_info = definition.get_prop("RegistrationInfo")?.as_dispatch()?;
            reg_info.put_prop("Source", Variant::bstr(TASK_SOURCE)?)?;
            reg_info.put_prop("Description", Variant::bstr(TASK_DESCRIPTION)?)?;

            let principal = definition.get_prop("Principal")?.as_dispatch()?;
            principal.put_prop("UserId", Variant::bstr(&sid)?)?;
            principal.put_prop("LogonType", Variant::i32(3))?;
            principal.put_prop("RunLevel", Variant::i32(1))?;

            let settings = definition.get_prop("Settings")?.as_dispatch()?;
            settings.put_prop("Enabled", Variant::bool(true))?;
            settings.put_prop("DisallowStartIfOnBatteries", Variant::bool(false))?;
            settings.put_prop("StopIfGoingOnBatteries", Variant::bool(false))?;
            settings.put_prop("ExecutionTimeLimit", Variant::bstr("PT0S")?)?;
            settings.put_prop("MultipleInstances", Variant::i32(2))?;

            let triggers = definition.get_prop("Triggers")?.as_dispatch()?;
            let trigger = triggers
                .call("Create", &mut [Variant::i32(9)])
                .map_err(|error| format!("创建登录触发器失败：{error}"))?
                .as_dispatch()?;
            trigger.put_prop("Enabled", Variant::bool(true))?;
            trigger.put_prop("UserId", Variant::bstr(&sid)?)?;

            let actions = definition.get_prop("Actions")?.as_dispatch()?;
            let action = actions
                .call("Create", &mut [Variant::i32(0)])
                .map_err(|error| format!("创建任务执行动作失败：{error}"))?
                .as_dispatch()?;
            action.put_prop("Path", Variant::bstr(exe_str)?)?;
            action.put_prop("WorkingDirectory", Variant::bstr(workdir_str)?)?;
            if operation == Operation::Tray {
                action.put_prop("Arguments", Variant::bstr("--tray")?)?;
            }

            let flags = if task.is_none() { 2 } else { 4 };
            root.call_void(
                "RegisterTaskDefinition",
                &mut [
                    Variant::bstr(&name)?,
                    Variant::dispatch(&definition),
                    Variant::i32(flags),
                    Variant::bstr(&sid)?,
                    Variant::empty(),
                    Variant::i32(3),
                    Variant::empty(),
                ],
            )
            .map_err(|error| format!("注册开机自启任务失败：{error}"))?;

            task = find_owned_task(&root, &name, &sid, executable)?;
            let Some(saved) = task.as_ref() else {
                return Err("无法校验已保存的开机自启任务".into());
            };
            let saved_def = saved.get_prop("Definition")?.as_dispatch()?;
            let saved_enabled = saved.get_prop("Enabled")?.as_bool()?
                && saved_def
                    .get_prop("Triggers")?
                    .as_dispatch()?
                    .get_item(1)?
                    .get_prop("Enabled")?
                    .as_bool()?;
            let saved_action = saved_def
                .get_prop("Actions")?
                .as_dispatch()?
                .get_item(1)?;
            let saved_path = saved_action.get_prop("Path")?.as_bstr()?;
            let saved_args = saved_action.get_prop("Arguments")?.as_bstr()?;
            if !saved_enabled
                || !same_windows_path(Path::new(&saved_path), executable)
                || (saved_args == "--tray") != (operation == Operation::Tray)
            {
                return Err("无法校验已保存的开机自启任务".into());
            }
        }
    }

    let Some(registered) = task else {
        return Ok(State::default());
    };
    let definition = registered.get_prop("Definition")?.as_dispatch()?;
    let trigger_enabled = definition
        .get_prop("Triggers")?
        .as_dispatch()?
        .get_item(1)?
        .get_prop("Enabled")?
        .as_bool()?;
    let args = definition
        .get_prop("Actions")?
        .as_dispatch()?
        .get_item(1)?
        .get_prop("Arguments")?
        .as_bstr()?;
    let enabled = registered.get_prop("Enabled")?.as_bool()? && trigger_enabled;
    Ok(State {
        enabled,
        tray: args == "--tray",
    })
}

fn find_owned_task(
    root: &Dispatch,
    name: &str,
    sid: &str,
    exe: &Path,
) -> Result<Option<Dispatch>, String> {
    let registered = match root.call("GetTask", &mut [Variant::bstr(name)?]) {
        Ok(value) => value.as_dispatch()?,
        Err(error) if error.is_not_found() => return Ok(None),
        Err(error) => return Err(format!("查询开机自启任务失败：{error}")),
    };

    let definition = registered.get_prop("Definition")?.as_dispatch()?;
    let task_path = registered.get_prop("Path")?.as_bstr()?;
    let expected_path = format!(r"\{name}");
    let source = definition
        .get_prop("RegistrationInfo")?
        .as_dispatch()?
        .get_prop("Source")?
        .as_bstr()?;
    let actions = definition.get_prop("Actions")?.as_dispatch()?;
    let triggers = definition.get_prop("Triggers")?.as_dispatch()?;
    let principal = definition.get_prop("Principal")?.as_dispatch()?;
    let principal_user = principal.get_prop("UserId")?.as_bstr()?;

    if task_path != expected_path
        || source != TASK_SOURCE
        || actions.get_prop("Count")?.as_i32()? != 1
        || triggers.get_prop("Count")?.as_i32()? != 1
        || principal.get_prop("LogonType")?.as_i32()? != 3
        || principal.get_prop("RunLevel")?.as_i32()? != 1
        || resolve_sid(&principal_user)? != sid
    {
        return Err(format!("任务名称已被其他任务占用或被外部修改：{name}"));
    }

    let working_dir = exe
        .parent()
        .ok_or_else(|| "可执行文件路径缺少父目录".to_string())?;
    let action = actions.get_item(1)?;
    let trigger = triggers.get_item(1)?;
    let action_path = action.get_prop("Path")?.as_bstr()?;
    let action_workdir = action.get_prop("WorkingDirectory")?.as_bstr()?;
    let action_args = action.get_prop("Arguments")?.as_bstr()?;
    let trigger_user = trigger.get_prop("UserId")?.as_bstr()?;

    if action.get_prop("Type")?.as_i32()? != 0
        || !same_windows_path(Path::new(&action_path), exe)
        || !same_windows_path(Path::new(&action_workdir), working_dir)
        || !matches!(action_args.as_str(), "" | "--tray")
        || trigger.get_prop("Type")?.as_i32()? != 9
        || resolve_sid(&trigger_user)? != sid
    {
        return Err(format!("任务的执行动作或触发器与当前安装不匹配：{name}"));
    }

    Ok(Some(registered))
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct LocalAllocGuard(PWSTR);

impl Drop for LocalAllocGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                LocalFree(self.0.cast());
            }
        }
    }
}

fn sid_to_string(sid: PSID) -> Result<String, String> {
    let mut wide_ptr: PWSTR = ptr::null_mut();
    let ok = unsafe { ConvertSidToStringSidW(sid, &mut wide_ptr) };
    if ok == 0 || wide_ptr.is_null() {
        return Err(format!("转换 SID 字符串失败：{}", io::Error::last_os_error()));
    }
    let _guard = LocalAllocGuard(wide_ptr);
    let mut len = 0usize;
    unsafe {
        while *wide_ptr.add(len) != 0 {
            len += 1;
        }
        Ok(String::from_utf16_lossy(slice::from_raw_parts(wide_ptr, len)))
    }
}

fn current_user_sid() -> Result<String, String> {
    let mut token: HANDLE = ptr::null_mut();
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 || token.is_null() {
        return Err(format!("打开当前进程令牌失败：{}", io::Error::last_os_error()));
    }
    let _token_guard = HandleGuard(token);

    let mut needed = 0u32;
    unsafe {
        GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed);
    }
    let err = unsafe { GetLastError() };
    if needed == 0 || err != ERROR_INSUFFICIENT_BUFFER {
        return Err(format!(
            "读取当前用户令牌大小失败：{}",
            io::Error::from_raw_os_error(err as i32)
        ));
    }

    let mut buffer = vec![0u8; needed as usize];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(format!("读取当前用户令牌失败：{}", io::Error::last_os_error()));
    }

    if (needed as usize) < size_of::<TOKEN_USER>() {
        return Err("当前用户令牌缓冲区大小无效".into());
    }
    let token_user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
    sid_to_string(token_user.User.Sid)
}

fn resolve_sid(account: &str) -> Result<String, String> {
    if account.starts_with("S-1-") {
        return Ok(account.to_string());
    }
    if account.is_empty() {
        return Err("任务计划账户名为空".into());
    }
    let account_w = wide(account);
    let mut sid_len = 0u32;
    let mut domain_len = 0u32;
    let mut sid_use: SID_NAME_USE = 0;

    unsafe {
        LookupAccountNameW(
            ptr::null(),
            account_w.as_ptr(),
            ptr::null_mut(),
            &mut sid_len,
            ptr::null_mut(),
            &mut domain_len,
            &mut sid_use,
        );
    }
    let err = unsafe { GetLastError() };
    if sid_len == 0 || err != ERROR_INSUFFICIENT_BUFFER {
        return Err(format!(
            "解析任务账户 SID 失败（{account}）：{}",
            io::Error::from_raw_os_error(err as i32)
        ));
    }

    let mut sid_buf = vec![0u8; sid_len as usize];
    let mut domain_buf = vec![0u16; domain_len.max(1) as usize];
    let ok = unsafe {
        LookupAccountNameW(
            ptr::null(),
            account_w.as_ptr(),
            sid_buf.as_mut_ptr().cast(),
            &mut sid_len,
            domain_buf.as_mut_ptr(),
            &mut domain_len,
            &mut sid_use,
        )
    };
    if ok == 0 {
        return Err(format!(
            "解析任务账户 SID 失败（{account}）：{}",
            io::Error::last_os_error()
        ));
    }
    sid_to_string(sid_buf.as_mut_ptr().cast())
}

struct ComGuard {
    should_uninitialize: bool,
}

impl ComGuard {
    fn init() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninitialize: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninitialize: false,
            })
        } else {
            Err(format!("初始化 COM 环境失败（0x{hr:08X}）"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninitialize {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[repr(C)]
struct IDispatchVtbl {
    base: IUnknown_Vtbl,
    get_type_info_count: unsafe extern "system" fn(this: *mut c_void, pctinfo: *mut u32) -> HRESULT,
    get_type_info: unsafe extern "system" fn(
        this: *mut c_void,
        itinfo: u32,
        lcid: u32,
        pptinfo: *mut *mut c_void,
    ) -> HRESULT,
    get_ids_of_names: unsafe extern "system" fn(
        this: *mut c_void,
        riid: *const GUID,
        rgsz_names: *const PCWSTR,
        c_names: u32,
        lcid: u32,
        rg_dispid: *mut i32,
    ) -> HRESULT,
    invoke: unsafe extern "system" fn(
        this: *mut c_void,
        dispid_member: i32,
        riid: *const GUID,
        lcid: u32,
        w_flags: u16,
        p_disp_params: *mut DISPPARAMS,
        p_var_result: *mut VARIANT,
        p_excep_info: *mut EXCEPINFO,
        pu_arg_err: *mut u32,
    ) -> HRESULT,
}

struct Bstr(BSTR);

impl Bstr {
    fn new(value: &str) -> Result<Self, String> {
        let units = wide(value);
        let raw = unsafe { SysAllocString(units.as_ptr()) };
        if raw.is_null() {
            return Err("分配 COM BSTR 字符串失败".into());
        }
        Ok(Self(raw))
    }

    fn into_raw(self) -> BSTR {
        let raw = self.0;
        std::mem::forget(self);
        raw
    }

    fn from_raw_borrowed(raw: BSTR) -> String {
        if raw.is_null() {
            return String::new();
        }
        let len = unsafe { SysStringLen(raw) } as usize;
        if len == 0 {
            return String::new();
        }
        let units = unsafe { slice::from_raw_parts(raw, len) };
        String::from_utf16_lossy(units)
    }
}

impl Drop for Bstr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                SysFreeString(self.0);
            }
        }
    }
}

struct Variant(VARIANT);

impl Variant {
    fn empty() -> Self {
        let mut inner = VARIANT::default();
        unsafe {
            VariantInit(&mut inner);
        }
        Self(inner)
    }

    fn bstr(value: &str) -> Result<Self, String> {
        let bstr = Bstr::new(value)?;
        let mut var = Self::empty();
        var.0.Anonymous.Anonymous.vt = VT_BSTR;
        var.0.Anonymous.Anonymous.Anonymous.bstrVal = bstr.into_raw();
        Ok(var)
    }

    fn i32(value: i32) -> Self {
        let mut var = Self::empty();
        var.0.Anonymous.Anonymous.vt = VT_I4;
        var.0.Anonymous.Anonymous.Anonymous.lVal = value;
        var
    }

    fn bool(value: bool) -> Self {
        let mut var = Self::empty();
        var.0.Anonymous.Anonymous.vt = VT_BOOL;
        var.0.Anonymous.Anonymous.Anonymous.boolVal =
            if value { VARIANT_TRUE } else { VARIANT_FALSE };
        var
    }

    fn dispatch(disp: &Dispatch) -> Self {
        let mut var = Self::empty();
        unsafe {
            (disp.vtbl().base.AddRef)(disp.0.as_ptr());
            var.0.Anonymous.Anonymous.vt = VT_DISPATCH;
            var.0.Anonymous.Anonymous.Anonymous.pdispVal = disp.0.as_ptr();
        }
        var
    }

    fn vt(&self) -> u16 {
        unsafe { self.0.Anonymous.Anonymous.vt }
    }

    fn as_dispatch(&self) -> Result<Dispatch, String> {
        if self.vt() != VT_DISPATCH {
            return Err(format!("COM 返回值不是 IDispatch（vt={}）", self.vt()));
        }
        let raw = unsafe { self.0.Anonymous.Anonymous.Anonymous.pdispVal };
        let ptr = NonNull::new(raw).ok_or_else(|| "COM 返回空 IDispatch 指针".to_string())?;
        unsafe {
            let vtbl = &*(*(ptr.as_ptr() as *const *const IDispatchVtbl));
            (vtbl.base.AddRef)(ptr.as_ptr());
        }
        Ok(Dispatch(ptr))
    }

    fn as_bstr(&self) -> Result<String, String> {
        match self.vt() {
            VT_BSTR => Ok(Bstr::from_raw_borrowed(unsafe {
                self.0.Anonymous.Anonymous.Anonymous.bstrVal
            })),
            VT_EMPTY | VT_NULL => Ok(String::new()),
            vt => Err(format!("COM 返回值不是字符串（vt={vt}）")),
        }
    }

    fn as_i32(&self) -> Result<i32, String> {
        unsafe {
            match self.vt() {
                VT_I4 => Ok(self.0.Anonymous.Anonymous.Anonymous.lVal),
                VT_INT => Ok(self.0.Anonymous.Anonymous.Anonymous.intVal),
                VT_UI4 => Ok(self.0.Anonymous.Anonymous.Anonymous.ulVal as i32),
                VT_I2 => Ok(i32::from(self.0.Anonymous.Anonymous.Anonymous.iVal)),
                vt => Err(format!("COM 返回值不是整数（vt={vt}）")),
            }
        }
    }

    fn as_bool(&self) -> Result<bool, String> {
        if self.vt() != VT_BOOL {
            return Err(format!("COM 返回值不是布尔值（vt={}）", self.vt()));
        }
        Ok(unsafe { self.0.Anonymous.Anonymous.Anonymous.boolVal } != 0)
    }
}

impl Drop for Variant {
    fn drop(&mut self) {
        unsafe {
            VariantClear(&mut self.0);
        }
    }
}

struct InvokeError {
    hresult: HRESULT,
    scode: HRESULT,
    description: String,
}

impl InvokeError {
    fn is_not_found(&self) -> bool {
        self.hresult == HRESULT_FILE_NOT_FOUND
            || (self.hresult == DISP_E_EXCEPTION && self.scode == HRESULT_FILE_NOT_FOUND)
    }
}

impl std::fmt::Display for InvokeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.description.is_empty() {
            write!(f, "{}", self.description)
        } else if self.scode != 0 {
            write!(f, "HRESULT 0x{:08X}", self.scode as u32)
        } else {
            write!(f, "HRESULT 0x{:08X}", self.hresult as u32)
        }
    }
}

impl From<InvokeError> for String {
    fn from(error: InvokeError) -> Self {
        error.to_string()
    }
}

struct Dispatch(NonNull<c_void>);

impl Dispatch {
    fn create_from_progid(prog_id: &str) -> Result<Self, String> {
        let prog_id_w = wide(prog_id);
        let mut clsid = GUID::default();
        let hr = unsafe { CLSIDFromProgID(prog_id_w.as_ptr(), &mut clsid) };
        if hr < 0 {
            return Err(format!("查找 COM ProgID {prog_id} 失败（0x{hr:08X}）"));
        }
        let mut raw = ptr::null_mut();
        let hr = unsafe {
            CoCreateInstance(
                &clsid,
                ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IDISPATCH,
                &mut raw,
            )
        };
        if hr < 0 {
            return Err(format!("创建 COM 实例 {prog_id} 失败（0x{hr:08X}）"));
        }
        let ptr = NonNull::new(raw).ok_or_else(|| format!("COM 实例 {prog_id} 返回空指针"))?;
        Ok(Self(ptr))
    }

    unsafe fn vtbl(&self) -> &IDispatchVtbl {
        &*(*(self.0.as_ptr() as *const *const IDispatchVtbl))
    }

    fn dispid(&self, name: &str) -> Result<i32, String> {
        let name_w = wide(name);
        let name_ptr = name_w.as_ptr();
        let mut dispid = 0i32;
        let hr = unsafe {
            (self.vtbl().get_ids_of_names)(
                self.0.as_ptr(),
                &IID_NULL,
                &name_ptr,
                1,
                LOCALE_USER_DEFAULT,
                &mut dispid,
            )
        };
        if hr < 0 {
            return Err(format!("获取 COM 成员 {name} 标识失败（0x{hr:08X}）"));
        }
        Ok(dispid)
    }

    fn invoke_raw(
        &self,
        name: &str,
        flags: u16,
        args: &mut [Variant],
        named_args: &mut [i32],
    ) -> Result<Variant, InvokeError> {
        let dispid = self.dispid(name).map_err(|description| InvokeError {
            hresult: -1,
            scode: 0,
            description,
        })?;

        // IDispatch::Invoke expects positional arguments in reverse order.
        if named_args.is_empty() && args.len() > 1 {
            args.reverse();
        }
        let mut params = DISPPARAMS {
            rgvarg: if args.is_empty() {
                ptr::null_mut()
            } else {
                args.as_mut_ptr().cast::<VARIANT>()
            },
            rgdispidNamedArgs: if named_args.is_empty() {
                ptr::null_mut()
            } else {
                named_args.as_mut_ptr()
            },
            cArgs: args.len() as u32,
            cNamedArgs: named_args.len() as u32,
        };
        let mut result = Variant::empty();
        let mut excep = EXCEPINFO::default();
        let mut arg_err = 0u32;

        let hr = unsafe {
            (self.vtbl().invoke)(
                self.0.as_ptr(),
                dispid,
                &IID_NULL,
                LOCALE_USER_DEFAULT,
                flags,
                &mut params,
                &mut result.0,
                &mut excep,
                &mut arg_err,
            )
        };
        if hr < 0 {
            if hr == DISP_E_EXCEPTION {
                if let Some(fill) = excep.pfnDeferredFillIn {
                    unsafe {
                        fill(&mut excep);
                    }
                }
            }
            let scode = if excep.scode != 0 {
                excep.scode
            } else if excep.wCode != 0 {
                (0x8004_0200_u32 + u32::from(excep.wCode)) as i32
            } else {
                0
            };
            let description = Bstr::from_raw_borrowed(excep.bstrDescription)
                .trim()
                .to_string();
            unsafe {
                if !excep.bstrSource.is_null() {
                    SysFreeString(excep.bstrSource);
                }
                if !excep.bstrDescription.is_null() {
                    SysFreeString(excep.bstrDescription);
                }
                if !excep.bstrHelpFile.is_null() {
                    SysFreeString(excep.bstrHelpFile);
                }
            }
            return Err(InvokeError {
                hresult: hr,
                scode,
                description,
            });
        }
        Ok(result)
    }

    fn call(&self, name: &str, args: &mut [Variant]) -> Result<Variant, InvokeError> {
        self.invoke_raw(name, DISPATCH_METHOD, args, &mut [])
    }

    fn call_void(&self, name: &str, args: &mut [Variant]) -> Result<(), InvokeError> {
        self.invoke_raw(name, DISPATCH_METHOD, args, &mut [])
            .map(|_| ())
    }

    fn get_prop(&self, name: &str) -> Result<Variant, String> {
        self.invoke_raw(name, DISPATCH_PROPERTYGET, &mut [], &mut [])
            .map_err(|error| format!("读取 COM 属性 {name} 失败：{error}"))
    }

    fn get_item(&self, index: i32) -> Result<Self, String> {
        self.invoke_raw(
            "Item",
            DISPATCH_PROPERTYGET | DISPATCH_METHOD,
            &mut [Variant::i32(index)],
            &mut [],
        )
        .map_err(|error| format!("读取 COM 集合项 Item({index}) 失败：{error}"))?
        .as_dispatch()
    }

    fn put_prop(&self, name: &str, value: Variant) -> Result<(), String> {
        let mut args = [value];
        let mut named = [DISPID_PROPERTYPUT];
        self.invoke_raw(name, DISPATCH_PROPERTYPUT, &mut args, &mut named)
            .map(|_| ())
            .map_err(|error| format!("设置 COM 属性 {name} 失败：{error}"))
    }
}

impl Clone for Dispatch {
    fn clone(&self) -> Self {
        unsafe {
            (self.vtbl().base.AddRef)(self.0.as_ptr());
        }
        Self(self.0)
    }
}

impl Drop for Dispatch {
    fn drop(&mut self) {
        unsafe {
            (self.vtbl().base.Release)(self.0.as_ptr());
        }
    }
}

struct TaskService {
    dispatch: Dispatch,
}

impl TaskService {
    fn connect() -> Result<Self, String> {
        let dispatch = Dispatch::create_from_progid("Schedule.Service")?;
        dispatch
            .call_void("Connect", &mut [])
            .map_err(|error| format!("连接任务计划服务失败：{error}"))?;
        Ok(Self { dispatch })
    }

    fn root_folder(&self) -> Result<Dispatch, String> {
        self.dispatch
            .call("GetFolder", &mut [Variant::bstr(r"\")?])
            .map_err(|error| format!("打开任务计划根文件夹失败：{error}"))?
            .as_dispatch()
    }

    fn call(&self, name: &str, args: &mut [Variant]) -> Result<Variant, InvokeError> {
        self.dispatch.call(name, args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_user_sid_has_valid_prefix() {
        let sid = current_user_sid().expect("current process user SID");
        assert!(sid.starts_with("S-1-"), "unexpected SID: {sid}");
    }

    #[test]
    fn resolve_sid_handles_sid_and_nt_account() {
        let sid = current_user_sid().expect("current process user SID");
        assert_eq!(resolve_sid(&sid).expect("pass-through SID"), sid);

        let system_sid = resolve_sid(r"NT AUTHORITY\SYSTEM").expect("resolve SYSTEM account");
        assert_eq!(system_sid, "S-1-5-18");

        if let Ok(user) = env::var("USERNAME") {
            let resolved = resolve_sid(&user).expect("resolve current username");
            assert_eq!(resolved, sid);
        }
    }

    #[test]
    fn com_task_service_connects_and_queries_nonexistent_task_read_only() {
        let handle = thread::Builder::new()
            .name("startup-com-test".into())
            .spawn(|| -> Result<(), String> {
                let _com = ComGuard::init()?;
                let sid = current_user_sid()?;
                let service = TaskService::connect()?;
                let root = service.root_folder()?;
                let dummy_exe = Path::new(r"C:\Program Files\XiaoXinFanControl\XiaoXinFanControl.exe");
                let missing = find_owned_task(
                    &root,
                    "XiaoXinFanControl.__NonExistent_UnitTest__",
                    &sid,
                    dummy_exe,
                )?;
                assert!(missing.is_none(), "expected nonexistent task to return None");
                Ok(())
            })
            .expect("spawn COM test thread");
        handle
            .join()
            .expect("join COM test thread")
            .expect("COM Task Scheduler read-only query");
    }
}
