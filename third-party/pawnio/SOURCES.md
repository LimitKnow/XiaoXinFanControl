# PawnIO 模块对应源码

这两份源码 ZIP 是与仓库中实际分发的两个签名模块对应的固定提交快照。模块文件的字节与 PawnIO 官方签名发布包逐一比较，SHA-256 相同。源码快照包含模块的 Pawn 源文件、头文件、许可文本及上游构建工作流与工具。安装器将两份完整快照打包进同目录的 `PawnIO.Modules-source.tar.xz`，可以用 Windows 自带的 `tar -xf PawnIO.Modules-source.tar.xz` 解开。

| 模块 | 官方签名发布 | 对应固定提交 | 本目录源码包 |
| --- | --- | --- | --- |
| `LpcIO.bin` | [PawnIO.Modules 0.2.11](https://github.com/namazso/PawnIO.Modules/releases/tag/0.2.11) | [52a7e536dff3e53c96917a28caac5e0fa6510696](https://github.com/namazso/PawnIO.Modules/tree/52a7e536dff3e53c96917a28caac5e0fa6510696) | [PawnIO.Modules-0.2.11-source.zip](PawnIO.Modules-0.2.11-source.zip) |
| `AMDFamily17.bin` | [PawnIO.Modules 0.2.9](https://github.com/namazso/PawnIO.Modules/releases/tag/0.2.9) | [3cba9cbcbf01824c39d0bfd1ca33f72f98e9d2e6](https://github.com/namazso/PawnIO.Modules/tree/3cba9cbcbf01824c39d0bfd1ca33f72f98e9d2e6) | [PawnIO.Modules-0.2.9-source.zip](PawnIO.Modules-0.2.9-source.zip) |

| 文件 | SHA-256 |
| --- | --- |
| `LpcIO.bin` | `b3896a1cab0d808fca31fe2ebcae045d59dac690da87b17c858bb8da357eb45e` |
| `AMDFamily17.bin` | `099dc01d6db97ea997fec4a461e191cc64b9d7ce47c9d2153c451c56c2adcf50` |
| `PawnIO.Modules-0.2.11-source.zip` | `3766588abec0a353aa8824a1f138a443a4e54c62a38eec30b2d44d770c59e62a` |
| `PawnIO.Modules-0.2.9-source.zip` | `928909abd497e555bdc192d3aaf6ec7151054fc0b6d51f0539d01fd2fa32c278` |

模块许可证由各源码文件的版权头指定，为 LGPL-2.1-or-later。项目随附 [LGPL 2.1 许可文本](../../assets/LpcIO.COPYING)。

## 构建和重新组合

源码压缩包里的每个顶层目录对应上表的一份快照，各自的 `.github/workflows/ci.yml` 记录上游构建命令。应用源码通过 `include_bytes!` 读取 `assets/LpcIO.bin` 和 `assets/AMDFamily17.bin`。若要替换模块并重新组合应用，可把接口兼容的模块放到这两个相对路径，以相同文件名保存，再按根目录 `README.md` 的构建命令重新编译面板与后台程序（如运行 `cargo build --release --locked --bin xiaoxin-fan` 与 `cargo build --release --locked --no-default-features --bin xiaoxin-fan-daemon`）。完整的应用源码和构建脚本随发行版提供。

PawnIO 官方签名版驱动会按它自己的签名策略验证模块。自行编译得到的模块不会自动获得上游发行签名，测试时需要顾及所用 PawnIO 驱动的模块加载规则。
