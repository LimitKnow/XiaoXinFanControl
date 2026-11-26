use std::{
    env,
    ffi::{c_void, OsString},
    fs,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
        process::CommandExt,
    },
    path::{Component, Path, PathBuf, Prefix},
    process::{Command, Stdio},
    ptr,
};

const INSTALL_KEY: &str = r"SOFTWARE\XiaoXinFanControl";
const WINDOWS_SETUP_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion";
const APP_DIRECTORY: &str = "XiaoXinFanControl";
const EXE_NAME: &str = "XiaoXinFanControl.exe";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const INSTALL_REQUIRED: &str = "开机自启需要通过正式安装程序安装，并从 Program Files 中启动。";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct State {
    pub enabled: bool,
    pub tray: bool,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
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

fn registry_path(subkey: &str, value_name: &str) -> Result<Option<PathBuf>, String> {
    const LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
    const REG_SZ_64: u32 = 0x0001_0002;
    let key: Vec<u16> = subkey.encode_utf16().chain([0]).collect();
    let name: Vec<u16> = value_name.encode_utf16().chain([0]).collect();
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
            std::io::Error::from_raw_os_error(code)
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

fn system_directory() -> Result<PathBuf, String> {
    let mut buffer = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) as usize };
    if len == 0 || len >= buffer.len() {
        return Err("无法定位 Windows 系统目录".into());
    }
    Ok(std::ffi::OsString::from_wide(&buffer[..len]).into())
}

pub fn status() -> Result<State, String> {
    run_scheduler("status", &verified_executable()?)
}

pub fn configure(enabled: bool, tray: bool) -> Result<State, String> {
    run_scheduler(
        match (enabled, tray) {
            (false, _) => "remove",
            (true, false) => "window",
            (true, true) => "tray",
        },
        &verified_executable()?,
    )
}

fn run_scheduler(operation: &str, executable: &Path) -> Result<State, String> {
    let directory = system_directory()?;
    let shell = directory.join(r"WindowsPowerShell\v1.0\powershell.exe");
    let output = Command::new(&shell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            SCHEDULER,
        ])
        .env("XIAOXIN_FAN_TASK_MODE", operation)
        .env("XIAOXIN_FAN_TASK_EXE", executable)
        .env(
            "PSModulePath",
            shell.parent().unwrap_or(Path::new("")).join("Modules"),
        )
        .current_dir(directory)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("任务计划程序启动失败：{error}"))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = detail.trim().trim_start_matches('\u{feff}');
        return Err(if detail.is_empty() {
            format!("任务计划程序操作失败（{}）", output.status)
        } else {
            format!("任务计划程序操作失败：{detail}")
        });
    }
    match String::from_utf8_lossy(&output.stdout).trim() {
        "0 0" => Ok(State::default()),
        "0 1" => Ok(State {
            enabled: false,
            tray: true,
        }),
        "1 0" => Ok(State {
            enabled: true,
            tray: false,
        }),
        "1 1" => Ok(State {
            enabled: true,
            tray: true,
        }),
        _ => Err("无法解析任务计划程序返回的开机自启状态".into()),
    }
}

const SCHEDULER: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)

function Resolve-Sid([string]$account) {
    if ($account -match '^S-1-') { return $account }
    return [Security.Principal.NTAccount]::new($account).Translate([Security.Principal.SecurityIdentifier]).Value
}

function Find-OwnedTask {
    try {
        $registered = $root.GetTask($name)
    } catch {
        if ($_.Exception.GetBaseException().HResult -eq [int]0x80070002) { return $null }
        throw
    }
    $definition = $registered.Definition
    if ($registered.Path -ne "\$name" -or
        $definition.RegistrationInfo.Source -ne $source -or
        $definition.Actions.Count -ne 1 -or $definition.Triggers.Count -ne 1 -or
        $definition.Principal.LogonType -ne 3 -or $definition.Principal.RunLevel -ne 1 -or
        (Resolve-Sid $definition.Principal.UserId) -ne $sid) {
        throw "Task name already belongs to a different or externally modified task: $name"
    }
    $action = $definition.Actions.Item(1)
    $trigger = $definition.Triggers.Item(1)
    if ($action.Type -ne 0 -or
        -not [string]::Equals($action.Path, $exe, [StringComparison]::OrdinalIgnoreCase) -or
        -not [string]::Equals($action.WorkingDirectory, $workingDirectory, [StringComparison]::OrdinalIgnoreCase) -or
        [string]$action.Arguments -cnotin @('', '--tray') -or
        $trigger.Type -ne 9 -or (Resolve-Sid $trigger.UserId) -ne $sid) {
        throw "Task action or trigger no longer matches this installation: $name"
    }
    return $registered
}

try {
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $name = "XiaoXinFanControl.$sid"
    $source = 'XiaoXinFanControl-82L5-UserLogon'
    $exe = $env:XIAOXIN_FAN_TASK_EXE
    $workingDirectory = [IO.Path]::GetDirectoryName($exe)
    $mode = $env:XIAOXIN_FAN_TASK_MODE
    $service = [Activator]::CreateInstance([type]::GetTypeFromProgID('Schedule.Service'))
    $service.Connect()
    $root = $service.GetFolder('\')
    $task = Find-OwnedTask

    if ($mode -eq 'remove') {
        if ($null -ne $task) { $root.DeleteTask($name, 0) }
        $task = Find-OwnedTask
        if ($null -ne $task) { throw 'Task still exists after removal' }
    } elseif ($mode -eq 'window' -or $mode -eq 'tray') {
        if (-not [IO.File]::Exists($exe)) { throw "Installed executable is missing: $exe" }
        $definition = $service.NewTask(0)
        $definition.RegistrationInfo.Source = $source
        $definition.RegistrationInfo.Description = 'Launch XiaoXin Fan Control when this user signs in'
        $definition.Principal.UserId = $sid
        $definition.Principal.LogonType = 3
        $definition.Principal.RunLevel = 1
        $definition.Settings.Enabled = $true
        $definition.Settings.DisallowStartIfOnBatteries = $false
        $definition.Settings.StopIfGoingOnBatteries = $false
        $definition.Settings.ExecutionTimeLimit = 'PT0S'
        $definition.Settings.MultipleInstances = 2
        $trigger = $definition.Triggers.Create(9)
        $trigger.Enabled = $true
        $trigger.UserId = $sid
        $action = $definition.Actions.Create(0)
        $action.Path = $exe
        $action.WorkingDirectory = $workingDirectory
        if ($mode -eq 'tray') { $action.Arguments = '--tray' }
        $flags = if ($null -eq $task) { 2 } else { 4 }
        $null = $root.RegisterTaskDefinition($name, $definition, $flags, $sid, $null, 3, $null)
        $task = Find-OwnedTask
        if ($null -eq $task -or -not $task.Enabled -or -not $task.Definition.Triggers.Item(1).Enabled -or
            $task.Definition.Actions.Item(1).Path -ne $exe -or
            ($task.Definition.Actions.Item(1).Arguments -eq '--tray') -ne ($mode -eq 'tray')) {
            throw 'Could not verify the saved logon task'
        }
    } elseif ($mode -ne 'status') {
        throw 'Unknown operation'
    }

    if ($null -eq $task) {
        [Console]::WriteLine('0 0')
    } else {
        $tray = $task.Definition.Actions.Item(1).Arguments -eq '--tray'
        $enabled = $task.Enabled -and $task.Definition.Triggers.Item(1).Enabled
        [Console]::WriteLine(('{0} {1}' -f [int]$enabled, [int]$tray))
    }
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}
"#;
