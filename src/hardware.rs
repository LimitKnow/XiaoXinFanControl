//! EC access for Lenovo 82L5 (IT8987). Verified BIOS versions allow full control;
//! other 82L5 BIOS versions open in read-only monitoring mode.
//! Protocol and signed module provenance are in assets/THIRD-PARTY.txt.

use std::ffi::{c_char, c_void, CStr};
use std::io;
use std::path::Path;
use std::ptr;
use std::time::Duration;

type Result<T> = std::result::Result<T, String>;
type Handle = isize;
type OpenFn = unsafe extern "system" fn(*mut Handle) -> i32;
type LoadFn = unsafe extern "system" fn(Handle, *const u8, usize) -> i32;
type ExecuteFn = unsafe extern "system" fn(
    Handle,
    *const c_char,
    *const u64,
    usize,
    *mut u64,
    usize,
    *mut usize,
) -> i32;
type CloseFn = unsafe extern "system" fn(Handle) -> i32;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegGetValueW(
        key: Handle,
        subkey: *const u16,
        name: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut c_void,
        bytes: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: Handle, flags: u32) -> Handle;
    fn FreeLibrary(module: Handle) -> i32;
    fn GetProcAddress(module: Handle, name: *const c_char) -> *const c_void;
    fn CreateMutexExW(
        attributes: *const c_void,
        name: *const u16,
        flags: u32,
        access: u32,
    ) -> Handle;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    fn ReleaseMutex(handle: Handle) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn registry_string(key: &str, name: &str) -> Result<String> {
    const HKLM: Handle = 0x8000_0002u32 as i32 as isize;
    const REG_SZ_64: u32 = 0x0001_0002; // RRF_SUBKEY_WOW6464KEY | RRF_RT_REG_SZ
    let mut buffer = [0u16; 512];
    let mut bytes = std::mem::size_of_val(&buffer) as u32;
    let status = unsafe {
        RegGetValueW(
            HKLM,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            REG_SZ_64,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return Err(format!(
            "读取系统标识 {name} 失败：{}",
            io::Error::from_raw_os_error(status)
        ));
    }
    let value = &buffer[..bytes as usize / 2];
    String::from_utf16(value.strip_suffix(&[0]).unwrap_or(value))
        .map_err(|_| format!("系统标识 {name} 不是有效字符串"))
}

const VERIFIED_BIOS: &[&str] = &["GSCN40WW"];
const READ_ONLY_ERROR: &str = "当前 BIOS 版本尚未经过调速验证，仅支持只读监控";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelAccess {
    Full,
    ReadOnly,
}

fn evaluate_model(maker: &str, product: &str, bios: &str) -> Result<ModelAccess> {
    if !maker.trim().eq_ignore_ascii_case("LENOVO") || product.trim() != "82L5" {
        return Err(format!(
            "当前机器为 {maker} {product} / {bios}，支持的型号为联想 82L5"
        ));
    }
    if VERIFIED_BIOS
        .iter()
        .any(|verified| bios.trim().eq_ignore_ascii_case(verified))
    {
        Ok(ModelAccess::Full)
    } else {
        Ok(ModelAccess::ReadOnly)
    }
}

fn check_model() -> Result<ModelAccess> {
    let key = r"HARDWARE\DESCRIPTION\System\BIOS";
    let maker = registry_string(key, "SystemManufacturer")?;
    let product = registry_string(key, "SystemProductName")?;
    let bios = registry_string(key, "BIOSVersion")?;
    evaluate_model(&maker, &product, &bios)
}

fn check_writable(read_only: bool) -> Result<()> {
    if read_only {
        Err(READ_ONLY_ERROR.into())
    } else {
        Ok(())
    }
}

pub(crate) struct Library(Handle);

impl Library {
    fn pawnio() -> Result<Self> {
        // Read the machine-wide installation root instead of trusting the current
        // directory, PATH or process environment when running elevated.
        let program_files = registry_string(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion",
            "ProgramFilesDir",
        )?;
        let path = Path::new(&program_files).join(r"PawnIO\PawnIOLib.dll");
        if !path.is_absolute() {
            return Err("PawnIO 安装路径无效".into());
        }
        Self::load(&path)
    }

    pub(crate) fn load(path: &Path) -> Result<Self> {
        let name = wide(&path.to_string_lossy());
        let library = unsafe { LoadLibraryExW(name.as_ptr(), 0, 0x0000_0800) }; // dependencies in System32
        if library == 0 {
            return Err(format!(
                "无法加载 {}：{}",
                path.display(),
                io::Error::last_os_error()
            ));
        }
        Ok(Self(library))
    }

    pub(crate) fn symbol(&self, name: &CStr) -> Result<*const c_void> {
        let entry = unsafe { GetProcAddress(self.0, name.as_ptr()) };
        if entry.is_null() {
            return Err(format!("动态库缺少入口 {}", name.to_string_lossy()));
        }
        Ok(entry)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

fn check_pawn(status: i32, operation: &str) -> Result<()> {
    if status >= 0 {
        return Ok(());
    }
    let reason = match status as u32 {
        0x80070005 => "。请以管理员身份启动",
        0x80070002 | 0x80070003 => "。请检查 PawnIO 驱动是否已安装并启动",
        _ => "",
    };
    Err(format!("PawnIO {operation} 失败（0x{status:08X}）{reason}"))
}

/// Each signed module gets its own driver handle. Used by the EC and sensors.
pub(crate) struct PawnModule {
    handle: Handle,
    execute: ExecuteFn,
    close: CloseFn,
    _library: Library,
}

impl PawnModule {
    pub(crate) fn load(blob: &[u8]) -> Result<Self> {
        let library = Library::pawnio()?;
        // Exact WINAPI signatures are from the installed PawnIOLib.h. The
        // Library field keeps the module loaded until after pawnio_close.
        let open: OpenFn = unsafe { std::mem::transmute(library.symbol(c"pawnio_open")?) };
        let load: LoadFn = unsafe { std::mem::transmute(library.symbol(c"pawnio_load")?) };
        let execute: ExecuteFn = unsafe { std::mem::transmute(library.symbol(c"pawnio_execute")?) };
        let close: CloseFn = unsafe { std::mem::transmute(library.symbol(c"pawnio_close")?) };
        let mut handle = 0;
        check_pawn(unsafe { open(&mut handle) }, "打开设备")?;
        let module = Self {
            handle,
            execute,
            close,
            _library: library,
        };
        check_pawn(
            unsafe { load(handle, blob.as_ptr(), blob.len()) },
            "加载签名模块",
        )?;
        Ok(module)
    }

    pub(crate) fn execute(&self, name: &CStr, input: &[u64], output: &mut [u64]) -> Result<usize> {
        let mut written = 0;
        let status = unsafe {
            (self.execute)(
                self.handle,
                name.as_ptr(),
                input.as_ptr(),
                input.len(),
                output.as_mut_ptr(),
                output.len(),
                &mut written,
            )
        };
        if status < 0 {
            check_pawn(status, &name.to_string_lossy())?;
        }
        if written > output.len() {
            return Err("PawnIO 模块返回了无效的数据长度".into());
        }
        Ok(written)
    }
}

impl Drop for PawnModule {
    fn drop(&mut self) {
        unsafe { (self.close)(self.handle) };
    }
}

pub(crate) struct NamedMutex(Handle);
// Only the thread that acquired a Win32 mutex may release it.
pub(crate) struct BusLock<'a> {
    mutex: &'a NamedMutex,
    _same_thread: std::marker::PhantomData<*mut ()>,
}

impl NamedMutex {
    pub(crate) fn open(name: &str) -> Result<Self> {
        let name = wide(name);
        let handle = unsafe { CreateMutexExW(ptr::null(), name.as_ptr(), 0, 0x0010_0001) };
        if handle == 0 {
            return Err(format!(
                "无法打开硬件总线互斥锁：{}",
                io::Error::last_os_error()
            ));
        }
        Ok(Self(handle))
    }

    pub(crate) fn lock(&self) -> Result<BusLock<'_>> {
        match unsafe { WaitForSingleObject(self.0, 500) } {
            // Ownership is granted also when the last owner died.
            0 | 0x80 => Ok(BusLock {
                mutex: self,
                _same_thread: std::marker::PhantomData,
            }),
            0x102 => Err("硬件总线正忙，等待超时".into()),
            _ => Err(format!("硬件总线加锁失败：{}", io::Error::last_os_error())),
        }
    }
}

impl Drop for NamedMutex {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

impl Drop for BusLock<'_> {
    fn drop(&mut self) {
        unsafe { ReleaseMutex(self.mutex.0) };
    }
}

const FLAGS: u16 = 0x4F2;
const MANUAL_BIT: u8 = 0x08;
const SETPOINT: [u16; 2] = [0x88E, 0x88F];
const FIRMWARE_TARGET: [u16; 2] = [0x884, 0x885];
const TACH: [u16; 2] = [0x181E, 0x1820];
pub const MIN_RPM: u32 = 2000;
pub const MAX_RPM: u32 = 7300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Reading {
    pub rpm: [u32; 2],
    pub firmware: [u32; 2],
    pub manual: bool,
    #[serde(default)]
    pub read_only: bool,
}

// The high-address selector is shared by all LPC clients. Keep its cache in
// the same object as the ISA lock, never across transactions or retries.
struct EcTransaction<'a, const COMBINE_PORTS: bool> {
    io: &'a PawnModule,
    _lock: BusLock<'a>,
    page: Option<u8>,
}

impl<'a, const COMBINE_PORTS: bool> EcTransaction<'a, COMBINE_PORTS> {
    fn new(io: &'a PawnModule, bus: &'a NamedMutex) -> Result<Self> {
        Ok(Self {
            io,
            _lock: bus.lock()?,
            page: None,
        })
    }

    // Byte transactions are only called inside a complete, bus-locked operation.
    fn out(&self, port: u64, value: u8) -> Result<()> {
        self.io
            .execute(c"ioctl_pio_outb", &[port, u64::from(value)], &mut [])?;
        Ok(())
    }

    fn indexed_out(&self, register: u8, value: u8) -> Result<()> {
        if COMBINE_PORTS {
            // The signed LpcIO module performs the same index/data port pair.
            self.io.execute(
                c"ioctl_superio_outb",
                &[u64::from(register), u64::from(value)],
                &mut [],
            )?;
        } else {
            self.out(0x4E, register)?;
            self.out(0x4F, value)?;
        }
        Ok(())
    }

    fn select_address(&mut self, address: u16) -> Result<()> {
        let [hi, lo] = address.to_be_bytes();
        for (register, value) in [(0x11, hi), (0x10, lo)] {
            if register == 0x11 && self.page == Some(hi) {
                continue;
            }
            self.indexed_out(0x2E, register)?;
            self.indexed_out(0x2F, value)?;
        }
        self.indexed_out(0x2E, 0x12)?;
        self.page = Some(hi);
        Ok(())
    }

    fn read_byte(&mut self, address: u16) -> Result<u8> {
        self.select_address(address)?;
        let mut output = [0];
        let written = if COMBINE_PORTS {
            self.io
                .execute(c"ioctl_superio_inb", &[0x2F], &mut output)?
        } else {
            self.out(0x4E, 0x2F)?;
            self.io.execute(c"ioctl_pio_inb", &[0x4F], &mut output)?
        };
        if written != 1 || output[0] > 255 {
            return Err(format!("读取 EC 0x{address:04X} 返回无效数据"));
        }
        Ok(output[0] as u8)
    }

    fn rpm(&mut self, address: u16) -> Result<u32> {
        // The EC updates the tachometer while the two bytes are read. Recheck
        // the high byte when a sample crosses a 256-count boundary.
        for _ in 0..3 {
            let hi = self.read_byte(address + 1)?;
            let lo = self.read_byte(address)?;
            if self.read_byte(address + 1)? == hi {
                let tach = u16::from_be_bytes([hi, lo]);
                return Ok(match tach {
                    0 | u16::MAX => 0,
                    t => (2_156_000 + u32::from(t) / 2) / u32::from(t),
                });
            }
        }
        Err("风扇转速尚未稳定，无法获取一致的测速读数".into())
    }

    fn fan_speeds(&mut self) -> Result<[u32; 2]> {
        Ok([self.rpm(TACH[0])?, self.rpm(TACH[1])?])
    }

    fn reading(&mut self, read_only: bool) -> Result<Reading> {
        Ok(Reading {
            rpm: self.fan_speeds()?,
            firmware: [
                u32::from(self.read_byte(FIRMWARE_TARGET[0])?) * 100,
                u32::from(self.read_byte(FIRMWARE_TARGET[1])?) * 100,
            ],
            manual: self.read_byte(FLAGS)? & MANUAL_BIT != 0,
            read_only,
        })
    }
}

impl EcTransaction<'_, false> {
    fn write_byte(&mut self, address: u16, value: u8) -> Result<()> {
        // Keep the original port calls for control writes and their readbacks.
        self.page = None;
        self.select_address(address)?;
        self.indexed_out(0x2F, value)
    }

    fn switch_manual(&mut self, enabled: bool) -> Result<()> {
        let flags = self.read_byte(FLAGS)?;
        let new = if enabled {
            flags | MANUAL_BIT
        } else {
            flags & !MANUAL_BIT
        };
        if new != flags {
            self.write_byte(FLAGS, new)?;
        }
        if (self.read_byte(FLAGS)? & MANUAL_BIT != 0) != enabled {
            return Err("EC 模式回读与请求不一致".into());
        }
        Ok(())
    }
}

pub struct Hardware {
    io: PawnModule,
    bus: NamedMutex,
    owns_manual: bool,
    read_only: bool,
}

impl Hardware {
    pub fn open() -> Result<Self> {
        let read_only = check_model()? == ModelAccess::ReadOnly;
        let ec = Self {
            io: PawnModule::load(include_bytes!("../assets/LpcIO.bin"))?,
            bus: NamedMutex::open(r"Global\Access_ISABUS.HTP.Method")?,
            owns_manual: false,
            read_only,
        };
        {
            let mut tx = EcTransaction::<false>::new(&ec.io, &ec.bus)?;
            ec.io.execute(c"ioctl_select_slot", &[1], &mut [])?;
            let chip = u16::from_be_bytes([tx.read_byte(0x2000)?, tx.read_byte(0x2001)?]);
            if chip != 0x8987 {
                return Err(format!("嵌入式控制器标识为 0x{chip:04X}，需要 IT8987"));
            }
        }
        Ok(ec)
    }

    pub fn read(&self) -> Result<Reading> {
        EcTransaction::<true>::new(&self.io, &self.bus)?.reading(self.read_only)
    }

    pub fn read_tachometers(&self) -> Result<[u32; 2]> {
        EcTransaction::<true>::new(&self.io, &self.bus)?.fan_speeds()
    }

    pub fn set(&mut self, rpm: [u32; 2]) -> Result<()> {
        check_writable(self.read_only)?;
        if rpm
            .iter()
            .any(|v| !(MIN_RPM..=MAX_RPM).contains(v) || v % 100 != 0)
        {
            return Err(format!(
                "每路目标须为 {MIN_RPM}–{MAX_RPM} RPM，步进 100 RPM"
            ));
        }
        let write_result = {
            let mut tx = EcTransaction::<false>::new(&self.io, &self.bus)?;
            if !self.owns_manual && tx.read_byte(FLAGS)? & MANUAL_BIT != 0 {
                return Err(
                    "已有手动控制，请先释放其他控制程序，或明确选择恢复固件自动控制".into(),
                );
            }
            for (register, target) in FIRMWARE_TARGET.into_iter().zip(rpm) {
                let required = u32::from(tx.read_byte(register)?) * 100;
                if required > target {
                    return Err(format!("固件散热需求已升至 {required} RPM，请重新应用目标"));
                }
            }
            // Mark before the first write, including a potentially partial
            // transition. A failed transaction must still restore automatic mode.
            self.owns_manual = true;
            (|| {
                for (register, target) in SETPOINT.into_iter().zip(rpm) {
                    let value = (target / 100) as u8;
                    if tx.read_byte(register)? != value {
                        tx.write_byte(register, value)?;
                    }
                    if tx.read_byte(register)? != value {
                        return Err(format!("EC 转速目标 {target} RPM 回读失败"));
                    }
                }
                tx.switch_manual(true)
            })()
        };
        if let Err(err) = write_result {
            return match self.release() {
                Ok(()) => Err(format!("{err}；已恢复固件自动控制")),
                Err(rollback) => Err(format!("{err}；自动控制恢复失败：{rollback}")),
            };
        }
        Ok(())
    }

    fn release_once(&self) -> Result<()> {
        let mut tx = EcTransaction::<false>::new(&self.io, &self.bus)?;
        if tx.read_byte(FLAGS)? & MANUAL_BIT == 0 && !self.owns_manual {
            return Ok(());
        }
        // Clearing active setpoints before restoring automatic mode would stop
        // both fans. Check that the EC accepted the mode change first.
        tx.switch_manual(false)?;
        for register in SETPOINT {
            tx.write_byte(register, 0)?;
        }
        if tx.read_byte(FLAGS)? & MANUAL_BIT != 0 {
            return Err("EC 尚未交回固件自动控制".into());
        }
        Ok(())
    }

    /// Explicit recovery also releases a previous process's abandoned mode.
    pub fn release(&mut self) -> Result<()> {
        check_writable(self.read_only)?;
        let mut result = self.release_once();
        for _ in 0..2 {
            if result.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
            result = self.release_once();
        }
        if result.is_ok() {
            self.owns_manual = false;
        }
        result
    }

    pub fn needs_release(&self) -> bool {
        self.owns_manual
    }
}

impl Drop for Hardware {
    fn drop(&mut self) {
        if self.owns_manual {
            let _ = self.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_check_allows_verified_bios_full_and_other_82l5_bios_read_only() {
        assert_eq!(
            evaluate_model("LENOVO", "82L5", "GSCN40WW"),
            Ok(ModelAccess::Full)
        );
        assert_eq!(
            evaluate_model("lenovo", "82L5", "gscn40ww"),
            Ok(ModelAccess::Full)
        );
        assert_eq!(
            evaluate_model("LENOVO", "82L5", "GSCN39WW"),
            Ok(ModelAccess::ReadOnly)
        );
        assert_eq!(
            evaluate_model("LENOVO", "82L5", "GSCN41WW"),
            Ok(ModelAccess::ReadOnly)
        );
        assert!(evaluate_model("LENOVO", "82JQ", "GSCN40WW").is_err());
        assert!(evaluate_model("DELL", "82L5", "GSCN40WW").is_err());
    }

    #[test]
    fn read_only_guard_blocks_ec_writes_and_reading_defaults_writable() {
        assert!(check_writable(false).is_ok());
        assert_eq!(
            check_writable(true),
            Err("当前 BIOS 版本尚未经过调速验证，仅支持只读监控".into())
        );
        let decoded: Reading =
            serde_json::from_str(r#"{"rpm":[2400,2500],"firmware":[2400,2500],"manual":false}"#)
                .unwrap();
        assert!(!decoded.read_only);
    }
}
