# 互

在 Windows 上通过局域网连接 Mac，使用 macOS 自带的屏幕共享。可跟随窗口大小创建虚拟屏，也可操作 Mac 原屏。支持键鼠控制、双向剪贴板和文件传输。

[下载 Windows x64 便携版](https://github.com/qing-yi-5427/hu-remote/releases/latest/download/Hu.exe)

## 使用

1. 在 Mac 的「系统设置 → 通用 → 共享」启用「屏幕共享」或已授权的「远程管理」，允许所用账户访问。
2. 下载 **Hu.exe**，放在固定文件夹后双击，输入 Mac 的地址和账户。勾选记住密码时使用 Windows 凭据管理器。
3. 选择「随窗口创建虚拟屏」或「使用 Mac 原屏」。高性能虚拟屏需要支持该模式的 Apple 芯片 Mac、可用的媒体 UDP 通路，以及 Windows 上的 Edge WebView2 Runtime。受限网络可使用原屏兼容连接。

会话工具可收发文件和剪贴板图片，单个文件上限为 128 MiB。Windows Ctrl 默认映射为 Mac ⌘，可在设置中关闭。

升级时退出程序并替换原文件。连接配置沿用当前 Windows 用户的 `%LOCALAPPDATA%\PerchDesk`，已保存的密码沿用 Windows 凭据管理器。若已有快捷方式指向 `互.exe` 或 `PerchDesk.exe`，把下载的文件改为对应名字并放回原路径，或从程序内重新创建快捷方式。

## 性能与已知限制

0.2.0 在局域网 3840×2160 的十分钟主动办公样本中，Windows 视频画布平均每秒呈现 59.72 张完整画面，帧间隔 p95 为 20.8 ms。另一次无操作测试在约 588 秒时停流。自动双向系统剪贴板的完整实机验收受 Windows 测试桌面锁屏限制；文字面板可独立收发。

## 构建

使用 Windows x64、Rust MSVC 工具链、Visual Studio C++ 生成工具和 Python 3。

```powershell
cargo build --workspace --release --locked
cargo test --workspace --locked
node --test (Get-ChildItem vendor/viewer/ard/tests/test.*.js).FullName
python tools/package.py
```

便携程序生成在 `dist/Hu.exe`。原屏和高级共享共用这一文件，高级共享由同一程序的子进程运行。

## 开源组件

高级共享使用 noVNC-ARD；H.264 组帧部分改写自 Mirra 公开的 MPL-2.0 文件。程序内「开源许可」列出主要组件，可按需查看完整声明。[Mirra 对应源码](https://mirra.qust.me/licenses/HpVideoAssembler.kt) · [音频组件对应源码](vendor/viewer/ard/hp/vendor/libav/sources/) · [重建脚本](vendor/viewer/tools/build-libav.sh)
