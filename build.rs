fn main() {
    use std::{
        env, fs,
        path::{Path, PathBuf},
        process::Command,
    };
    println!("cargo:rerun-if-changed=windows.manifest");
    println!("cargo:rerun-if-changed=assets/fan-app.ico");
    println!("cargo:rerun-if-env-changed=WindowsSdkVerBinPath");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = root.join("windows.manifest");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let icon = root.join("assets").join("fan-app.ico");
    let rc_path = out.join("app.rc");
    let res_path = out.join("app.res");
    let icon_path = icon.display().to_string().replace('\\', "\\\\");
    let version = env!("CARGO_PKG_VERSION");
    let file_version = concat!(
        env!("CARGO_PKG_VERSION_MAJOR"),
        ",",
        env!("CARGO_PKG_VERSION_MINOR"),
        ",",
        env!("CARGO_PKG_VERSION_PATCH"),
        ",0"
    );
    let resources = format!(
        r#"101 ICON "{icon_path}"
LANGUAGE 0x04, 0x02
1 VERSIONINFO
FILEVERSION {file_version}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0
FILEOS 0x00040004L
FILETYPE 0x1L
FILESUBTYPE 0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "080404B0"
        BEGIN
            VALUE "FileDescription", "小新风扇控制\0"
            VALUE "FileVersion", "{version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0804, 1200
    END
END
"#
    );
    // A UTF-16LE BOM preserves the caption and paths on any Windows code page.
    let encoded: Vec<u8> = std::iter::once(0xfeff)
        .chain(resources.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    fs::write(&rc_path, encoded).expect("write application resources");
    let sdk_dir = env::var_os("WindowsSdkVerBinPath")
        .map(PathBuf::from)
        .map(|path| path.join("x64").join("rc.exe"));
    let sdk_root = PathBuf::from(
        env::var_os("ProgramFiles(x86)").unwrap_or_else(|| r"C:\Program Files (x86)".into()),
    )
    .join(r"Windows Kits\10\bin");
    let rc = sdk_dir
        .filter(|path| path.is_file())
        .or_else(|| {
            fs::read_dir(sdk_root)
                .ok()?
                .flatten()
                .map(|entry| entry.path().join("x64").join("rc.exe"))
                .filter(|path| path.is_file())
                .max()
        })
        .unwrap_or_else(|| Path::new("rc.exe").into());
    let status = Command::new(rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .expect("start Windows SDK resource compiler (rc.exe)");
    assert!(status.success(), "failed to compile application resources");
    for target in ["xiaoxin-fan", "xiaoxin-fan-daemon"] {
        println!("cargo:rustc-link-arg-bin={target}=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin={target}=/MANIFESTUAC:NO");
        println!(
            "cargo:rustc-link-arg-bin={target}=/MANIFESTINPUT:{}",
            manifest.display()
        );
        println!("cargo:rustc-link-arg-bin={target}={}", res_path.display());
    }
}
