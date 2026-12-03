# 小新风扇控制 · XiaoXinFanControl

一款用 Rust 编写的 Windows 双风扇监控和调速工具，面向联想小新 Pro 16ACH 2021（IdeaPad 5 Pro 16ACH6）。

## 兼容性

| 项目 | 已实测配置 |
| --- | --- |
| 机型 | Lenovo 82L5 |
| BIOS / 嵌入式控制器 | GSCN40WW / IT8987 |
| CPU / 独显 | Ryzen 7 5800H / GeForce RTX 3050 Laptop GPU |
| 系统 / 驱动 | Windows 11 x64 / PawnIO 2.2.0 |

程序会核对机型、BIOS 和嵌入式控制器。其他 CPU 或 GPU 配置的温度传感器尚未适配。开始调速需要有效的 CPU 和独显温度，Windows 确认独显处于 D3 时可用 CPU 温度设定初始目标。调速期间，缺少任一温度或独显休眠时保持两路已应用的转速目标，温度读数齐全后继续调速。

## 安装

在仓库的 Releases 页面下载 `XiaoXinFanControl-Setup-<版本>-x64.exe`。双击打开中文安装向导，按提示获得管理员权限。安装器将面板和后台程序安装到系统的 `%ProgramFiles%\XiaoXinFanControl`，创建开始菜单入口，并提供创建桌面快捷方式的选项。安装或卸载前，请在托盘菜单选择「退出」。

调速需要 [PawnIO 官方签名驱动](https://pawnio.eu/)。安装器可离线安装主程序。在未检测到 PawnIO 的机器上，可以选择让安装器联网下载并验证 PawnIO 2.2.0。

可通过 Windows 的「已安装的应用」卸载。卸载保留个人配置和 PawnIO 驱动。

## 功能

- 查看两颗风扇的实际转速、固件目标转速、后台记录的最近 60 秒走势和 CPU／GPU 温度。
- 单独设置两路风扇目标，或使用取 CPU／GPU 较高温度的自定义曲线。支持保存和读取配置。
- 关闭面板或最小化到托盘会释放面板进程。后台继续调速，可从托盘重新打开面板、切换模式或退出。「恢复固件自动」和托盘「退出」都会交还控制权。
- 可选在启动时恢复上次调速模式，目标取自保存的设置。选项默认关闭，新会话默认由固件调速。通过安装向导部署后，可设置登录 Windows 后自启及自启进入托盘。

手动目标范围为 2,000–7,300 RPM，步进 100 RPM。曲线支持 20–89 °C，升温可立即提高目标，降温需低于当前控制温度至少 2 °C 并保持 5 秒。生效转速目标至少达到固件要求。

手动和曲线模式下，CPU 达到 90 °C 或 GPU 达到 85 °C 时，两路风扇目标均提升到 7,300 RPM。温度读数暂缺时，高温提速和固件最低散热要求仍可提高目标。CPU 降至 85 °C 或以下，同时 GPU 降至 80 °C 或以下，两个条件连续满足 20 秒后恢复原调速。风扇持续显著低于目标等硬件故障仍会交还控制权。使用本程序调速时，请退出其他会写入同一风扇控制器的工具。

## 构建

使用 Rust Windows x64 MSVC 工具链和 Windows SDK。生成安装包另需支持原生 x64 安装器的 [Inno Setup 7](https://jrsoftware.org/inno-setup/downloads)。

```powershell
cargo test --locked
cargo build --release --locked --bin xiaoxin-fan
cargo build --release --locked --no-default-features --bin xiaoxin-fan-daemon
.\Build-Installer.ps1 -CompilerPath 'C:\Program Files\Inno Setup 7\ISCC.exe'
```

单元测试可在普通权限终端运行。直接运行构建产物时，将两个 EXE 保存在同一目录。安装包输出到 `dist`，构建目录位于 `target`。

项目使用 [本地修补的 eframe 0.31.1](vendor/eframe/PATCHES.md)，修复 Windows 窗口隐藏后事件循环持续占用 CPU 的问题。

## 许可证

项目的应用代码采用 [MIT](LICENSE)。IT8987 协议来源于 GeniusJunP 的机型插件，原 MIT 版权和许可声明见 [THIRD-PARTY.txt](assets/THIRD-PARTY.txt)。随附的两个 PawnIO 模块使用 LGPL 2.1 或更新版本，固定版本的完整源码、构建材料和对应关系见 [PawnIO 模块源码](third-party/pawnio/SOURCES.md)。Rust 依赖的许可见 [依赖声明](third-party/rust/DEPENDENCIES.md)。
