# 小新风扇控制 · XiaoXinFanControl

一款用 Rust 编写的 Windows 双风扇监控和调速工具，面向联想小新 Pro 16ACH 2021（IdeaPad 5 Pro 16ACH6）。

<img src="assets/readme/fan-curve.png" alt="小新风扇控制原生面板，显示两路风扇转速、60 秒走势、多套预设和可视化温控曲线" width="760">

*温控曲线面板。图中温度与转速为示例数据。*

## 兼容性

| 项目 | 支持与已实测配置 |
| --- | --- |
| 机型 | Lenovo 82L5 |
| BIOS / 嵌入式控制器 | GSCN40WW（完整调速）/ 同机型其他 BIOS（只读监控）/ IT8987 |
| CPU / 显卡 | AMD Zen 3 处理器（如 Ryzen 5 5600H / Ryzen 7 5800H）/ NVIDIA 独显或 AMD 集显 |
| 系统 / 驱动 | Windows 10 (1809+) / Windows 11 x64 / PawnIO 2.2.0 |

程序会核对机型（`Lenovo 82L5`）、BIOS 与嵌入式控制器（`IT8987`）。已验证白名单 BIOS（`GSCN40WW`）允许完整调速；同机型其他未验证 BIOS 允许连接并进入只读监控模式，仅展示转速与温度并在底层拒绝写入 EC 寄存器。CPU 按 AMD Zen 3（Family `19h`）架构读取温度；独立显卡机型在 Windows 确认独显处于 D3 休眠时跳过 NVML 查询并可用 CPU 温度设定初始目标，在独显休眠或温度暂缺时保持已应用的转速目标（高温或固件要求更高转速时仍可提速），温度齐全后继续按当前模式调速；无独立显卡的集显机型则直接依据 CPU 温度监控与调速。

## 安装

在 [GitHub Releases](https://github.com/LimitKnow/XiaoXinFanControl/releases) 下载 `XiaoXinFanControl-Setup-<版本>-x64.exe`。双击打开中文安装向导，按提示获得管理员权限。安装器将面板和后台程序安装到系统的 `%ProgramFiles%\XiaoXinFanControl`，创建开始菜单入口，并提供创建桌面快捷方式的选项。若检测到旧版正在运行，覆盖安装或卸载向导会询问是否自动交还固件风扇控制并优雅关闭旧版以继续（静默模式下自动确认）；也可以先在托盘菜单手动选择「退出」。

调速需要 [PawnIO 官方签名驱动](https://pawnio.eu/)。安装器可离线安装主程序。在未检测到 PawnIO 的机器上，可以选择让安装器联网下载并验证 PawnIO 2.2.0。

可通过 Windows 的「已安装的应用」卸载。卸载会保留 `%LOCALAPPDATA%\XiaoXinFanControl` 下的个人配置，以及 PawnIO 驱动。

## 首次使用

1. 从开始菜单打开 **小新风扇控制**，确认面板能读取两路风扇转速。开始调速前，查看 CPU（及独显）的温度状态。首次启动默认由固件自动调速。
2. 可在调速设置顶部选择或新建预设（静音、均衡、强冷），修改目标转速后点击 **应用手动目标**，或在曲线图直接拖拽圆点／修改下方数值后点击 **应用温控曲线**。**保存配置** 会将当前预设与参数原子写入配置文件；存在未保存修改时界面会给出提示。使用 **读取配置** 后，仍需点击对应的应用按钮才会生效。
3. 恢复默认调速时，点击面板或托盘菜单的 **恢复固件自动**，并查看面板反馈；也可在托盘右键菜单一键切换模式或已保存的预设。

## 功能

- 查看两颗风扇的实际转速、固件目标转速、生效目标转速、后台记录的最近 60 秒走势和 CPU／GPU 温度（无独显的集显机型直接按 CPU 温度监控与调速）。
- 提供**可视化温控曲线编辑器**（支持鼠标拖拽双风扇锚点、实时控制温度游标及 `85 °C / 90 °C` 高温强冷参考线）与下方精确数值表，支持取 CPU／GPU 较高温度的自动曲线或单独设定两路手动转速。
- 支持**多套调速预设**（内置「静音」「均衡」「强冷」，支持新建、重命名、删除、旧版配置自动迁移与托盘快捷切换），并提供保存/读取配置及未保存修改提示。
- 支持设置**跟随系统 / 浅色 / 深色**外观主题，以及无框窗口四边与四角共八方向边缘缩放。关闭面板会释放面板进程，后台继续调速；开启「最小化到系统托盘」后最小化也会释放面板进程。托盘右键菜单异步响应并标注当前生效模式与预设，动态刷新悬停提示，退出时会尝试恢复固件自动调速。
- 支持**睡眠 / 现代待机（Modern Standby）唤醒自动恢复**：系统挂起前同步交还固件控制并关闭看门狗子进程，唤醒后待读数就绪自动恢复挂起前的调速模式。
- 可选在启动时恢复上次调速模式，目标取自已保存的设置。通过安装向导部署后，可通过原生 Win32 Task Scheduler COM 接口即时设置登录 Windows 自启及自启进入托盘。

手动目标范围为 2,000–7,300 RPM，步进 100 RPM。曲线支持 20–89 °C，升温可立即提高目标，降温需低于当前控制温度至少 2 °C 并保持 5 秒。生效转速目标至少达到固件要求。

手动和曲线模式下，CPU 达到 90 °C 或 GPU 达到 85 °C 时，两路风扇目标均提升到 7,300 RPM。温度读数暂缺时，高温提速和固件最低散热要求仍可提高目标。CPU 降至 85 °C 或以下，同时 GPU 降至 80 °C 或以下（无独显的集显机型仅要求 CPU 满足条件），连续满足 20 秒后恢复原调速。风扇转速持续显著低于目标时，程序会尝试恢复固件自动调速，并显示是否确认恢复。使用本程序调速时，请退出其他会写入同一风扇控制器的工具。

## 构建

使用 Rust Windows x64 MSVC 工具链和 Windows SDK。生成安装包另需 [Inno Setup 7](https://jrsoftware.org/inno-setup/downloads) 和 Windows 自带的 `tar.exe`；维护第三方依赖声明需 Python 3。安装壳、面板、后台及安装模式均使用原生 x64；`Build-Installer.ps1` 会在构建末尾对编译产物及安装包执行本地隐私路径与凭据特征扫描门禁。

```powershell
cargo test --locked
cargo test --locked --no-default-features
python tools\sync_rust_notices.py --check
cargo build --release --locked --bin xiaoxin-fan
cargo build --release --locked --no-default-features --bin xiaoxin-fan-daemon
.\Build-Installer.ps1 -CompilerPath 'C:\Program Files\Inno Setup 7\ISCC.exe'
```

单元测试可在普通权限终端运行。直接运行构建产物时，将两个 EXE 保存在同一目录。安装包输出到 `dist`，构建目录位于 `target`。

项目使用 [本地修补的 eframe 0.31.1](https://github.com/LimitKnow/XiaoXinFanControl/blob/main/vendor/eframe/PATCHES.md)，修复 Windows 窗口隐藏后事件循环持续占用 CPU 的问题。

## 许可证

项目的应用代码采用 [MIT](LICENSE)。IT8987 协议来源于 GeniusJunP 的机型插件，原 MIT 版权和许可声明见 [THIRD-PARTY.txt](assets/THIRD-PARTY.txt)。随附的两个 PawnIO 模块使用 LGPL 2.1 或更新版本，固定版本的完整源码、构建材料和对应关系见 [PawnIO 模块源码](third-party/pawnio/SOURCES.md)。Rust 依赖的许可见 [依赖声明](third-party/rust/DEPENDENCIES.md)（增删依赖后可运行 `python tools\sync_rust_notices.py` 自动同步）。
