# 互

在 Windows 上通过局域网连接 Mac，使用 macOS 自带的屏幕共享。可跟随窗口大小创建虚拟屏，也可操作 Mac 原屏。支持键鼠控制、双向剪贴板和文件传输。

[下载 Windows x64 便携版](https://github.com/qing-yi-5427/hu-remote/releases/latest)

## 使用

1. 在 Mac 的「系统设置 → 通用 → 共享」启用「屏幕共享」或已授权的「远程管理」，允许所用账户访问。
2. 解压整个 Windows 发布包，双击 **互.exe**，输入 Mac 的地址和账户。勾选记住密码时使用 Windows 凭据管理器。
3. 选择「随窗口创建虚拟屏」或「使用 Mac 原屏」。高性能虚拟屏需要支持该模式的 Apple 芯片 Mac、可用的媒体 UDP 通路，以及 Windows 上的 Edge WebView2 Runtime。受限网络可使用原屏兼容连接。

会话工具可收发文件和剪贴板图片，单个文件上限为 128 MiB。Windows Ctrl 默认映射为 Mac ⌘，可在设置中关闭。已有 PerchDesk 快捷方式和配置可继续使用。

## 性能与已知限制

0.2.0 在局域网 3840×2160 的十分钟主动办公样本中，Windows 视频画布平均每秒呈现 59.72 张完整画面，帧间隔 p95 为 20.8 ms。另一次无操作测试在约 588 秒时停流。自动双向系统剪贴板的完整实机验收受 Windows 测试桌面锁屏限制；文字面板可独立收发。0.2.2 新增程序内开源许可页。

## 构建

使用 Windows x64、Rust MSVC 工具链、Visual Studio C++ 生成工具和 Python 3。

```powershell
cargo build --workspace --release --locked
cargo test --workspace --locked
node --test (Get-ChildItem vendor/viewer/ard/tests/test.*.js).FullName
python tools/package.py
```

主程序和高级查看器需放在同一目录。发布包在 `dist/`。展示站源码在 `showcase/`。

## 开源组件

原屏的 ARD/RFB 协议、解码和纹理更新使用 Rust。高级查看器的 Windows 窗口、网络和 SRTP 由 Rust 承载，视频协议使用 noVNC-ARD，并通过 WebCodecs 或 OpenH264 解码。H.264 分包和 Apple 参数集处理的一部分沿用旧工程对 Mirra beta 0.21 公开 Kotlin 文件的 JavaScript 改写，依 MPL-2.0 分发。[noVNC-ARD](https://github.com/peetinc/noVNC-ARD) · [Mirra 许可与对应源码](https://mirra.qust.me/en/licenses/)

从程序的「开源许可」可离线查阅组件、来源、版权声明和许可原文。发布包的 `ThirdParty.zip` 提供许可与相关源码材料。
