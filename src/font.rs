use std::{
    ffi::{c_void, OsString},
    fs::{File, OpenOptions},
    os::windows::{
        ffi::OsStringExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
    },
    path::{Path, PathBuf},
    ptr,
    sync::OnceLock,
};

use eframe::egui::FontData;

const FILE_SHARE_READ: u32 = 0x1;
const PAGE_READONLY: u32 = 0x02;
const FILE_MAP_READ: u32 = 0x04;

#[repr(C)]
struct MappedView {
    address: *const u8,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetSystemWindowsDirectoryW(buffer: *mut u16, size: u32) -> u32;
    fn CreateFileMappingW(
        file: RawHandle,
        attributes: *const c_void,
        protection: u32,
        size_high: u32,
        size_low: u32,
        name: *const u16,
    ) -> RawHandle;
    fn MapViewOfFile(
        mapping: RawHandle,
        access: u32,
        offset_high: u32,
        offset_low: u32,
        size: usize,
    ) -> MappedView;
}

struct MappedFont {
    bytes: &'static [u8],
    // Retaining this handle denies write/delete access for the life of the map.
    _file: File,
}

impl MappedFont {
    fn open(path: &Path) -> Option<Self> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        if len == 0 || len > isize::MAX as usize {
            return None;
        }
        let handle = unsafe {
            CreateFileMappingW(
                file.as_raw_handle(),
                ptr::null(),
                PAGE_READONLY,
                0,
                0,
                ptr::null(),
            )
        };
        if handle.is_null() {
            return None;
        }
        // A view remains valid after its mapping handle closes.
        let mapping = unsafe { OwnedHandle::from_raw_handle(handle) };
        let view = unsafe { MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_READ, 0, 0, len) };
        if view.address.is_null() {
            return None;
        }
        // Only read sharing is allowed while the retained file is open. The
        // view has read-only access and is intentionally kept until process exit,
        // so egui can borrow these bytes for any of its font caches.
        let bytes = unsafe { std::slice::from_raw_parts(view.address, len) };
        Some(Self { bytes, _file: file })
    }
}

fn fonts_directory() -> Option<PathBuf> {
    let mut directory = [0u16; 260];
    let len = unsafe { GetSystemWindowsDirectoryW(directory.as_mut_ptr(), directory.len() as u32) }
        as usize;
    if len == 0 || len >= directory.len() {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&directory[..len])).join("Fonts"))
}

enum SystemFont {
    Mapped(MappedFont),
    Read(Vec<u8>),
}

pub fn interface_font() -> Result<FontData, String> {
    static FONT: OnceLock<Option<SystemFont>> = OnceLock::new();
    let font = FONT.get_or_init(|| {
        let directory = fonts_directory()?;
        // Each face covers Chinese labels, Latin units and tabular digits.
        for name in [
            "msyh.ttc",
            "Deng.ttf",
            "simsun.ttc",
            "simhei.ttf",
            "msjh.ttc",
            "msyhl.ttc",
        ] {
            let path = directory.join(name);
            if let Some(font) = MappedFont::open(&path) {
                return Some(SystemFont::Mapped(font));
            }
            if let Ok(bytes) = std::fs::read(path) {
                if !bytes.is_empty() {
                    return Some(SystemFont::Read(bytes));
                }
            }
        }
        None
    });
    let bytes = match font {
        Some(SystemFont::Mapped(font)) => font.bytes,
        Some(SystemFont::Read(bytes)) => bytes.as_slice(),
        None => return Err("无法加载系统中文字体。请在 Windows 可选功能中安装简体中文补充字体。\nInstall Chinese (Simplified) supplemental fonts in Windows Optional Features.".into()),
    };
    Ok(FontData::from_static(bytes))
}
