# 互

在 Windows 上通过局域网连接 Mac，使用 macOS 自带的屏幕共享。可跟随窗口大小创建虚拟屏，也可操作 Mac 原屏。支持键鼠控制、双向剪贴板和文件传输。

[下载 Windows x64 便携版](https://github.com/qing-yi-5427/hu-remote/releases/latest/download/hu-remote.exe)

## 使用

1. 在 Mac 的「系统设置 → 通用 → 共享」启用「屏幕共享」或已授权的「远程管理」，允许所用账户访问。
2. 下载 **hu-remote.exe**，放在固定文件夹后双击，输入 Mac 的地址和账户。勾选记住密码时使用 Windows 凭据管理器。
3. 选择「随窗口创建虚拟屏」或「使用 Mac 原屏」。高性能虚拟屏需要支持该模式的 Apple 芯片 Mac、可用的媒体 UDP 通路，以及 Windows 上的 Edge WebView2 Runtime。受限网络可使用原屏兼容连接。

虚拟屏默认「自动（清晰优先）」。在高 DPI 显示器上使用 Retina，窗口很大时将传输保持在约 4K 像素预算内，Mac 字号可能稍大。选择「匹配 Windows 工作区」可优先保留逻辑桌面尺寸。窗口小于 Mac 接受的显示模式时，客户端会等比缩小画面。需要指定分辨率时，可选「匹配窗口物理像素」、Retina 或「固定 4K 分辨率」。使用 Mac 原屏时，工具栏可切换「适应窗口」与 1:1 原始像素，按住 Alt 拖动可平移。

会话工具可收发文件和剪贴板图片，单个文件上限为 128 MiB。Windows Ctrl 默认映射为 Mac ⌘，可在设置中关闭。

打开「设置」可查看当前版本。点击「检查更新」，发现新版后点「立即更新」，程序会下载、校验、替换原文件并重新启动。首次从 0.2.3 或更早版本升级，请手动下载一次。连接配置沿用当前 Windows 用户的 `%LOCALAPPDATA%\PerchDesk`，已保存的密码沿用 Windows 凭据管理器。若旧快捷方式指向其他文件名，可从程序内重新创建。界面可选简体中文或 English。

## 性能与已知限制

0.2.6 候选版改进了高 DPI 虚拟屏和丢包恢复。接收端发现同一幅画面的条带缺包时，窗口保留上一幅完整桌面，避免上下半屏显示两个时刻。两次在真实 4K 会话中丢弃第三条画带的一个包，均在约半秒内恢复 HEVC，窗口采样中混帧次数从修复前的 3 次和 2 次降至 0 次。正常的局部更新仍可单独显示。

虚拟屏的自动编码会检查 NVIDIA 4K HEVC 4:4:4 硬解、WebView2 共享内存和 WebGL2。通过检查时优先使用 HEVC，以保留细小彩字的色彩细节。其他支持 H.264 的电脑优先使用整帧传输，避免四条编码之间的横向色差。高级设置可手动指定编码。

在支持 NVIDIA HEVC 4:4:4 硬解的宽色域 Windows 显示器上，启动器会为局域网虚拟屏自动选择 DirectComposition 呈现。原生呈现不可用时会在同一连接重试共享 HEVC。如需手动使用共享呈现，从 PowerShell 运行 `.\hu-remote.exe --shared-gpu`。

在 RTX 5090 D 和局域网 Mac 上，以 3840×2160 连续滚动办公窗口 30 秒。Windows 合成窗口观测到 1,801 幅不同画面，平均每秒 59.99 幅，跳过 1 个 Mac 绘制编号，最长更新间隔 37.5 毫秒。有效时段内的 7,128 条画带均有对应的解码输出和呈现确认。静止图另以 Windows 150% 缩放测量，9–15 点 Menlo 字形与 Mac 源图的笔画匹配度 F1 为 0.996–0.999。

在 RTX 5090 D、Windows 150% 缩放和局域网 Mac 上，3840×2160 HEVC 办公滚动测了两轮，每轮 45 秒。窗口三段各 15 秒分别观察到每秒 60.06、60.00、60.00 次新画面，重复测试为 43.06、60.00、60.00 次。降速期间 Mac 持续传来约每秒 60 幅的条带量，Windows 为追上桌面省略了部分旧画面的呈现。反复读取画布像素的压力测试中降至约每秒 30 次，也曾因积压自动切换编码。整帧 H.264 在同机约为每秒 52–53 幅。稳定 4K60 尚未达标。

0.2.5 在 Windows 150% 缩放下通过了真实 Mac 的虚拟屏尺寸、点击、拖动、滚轮和窗口还原测试。同机交替运行两组 12 秒 4K 办公负载，0.2.4 每秒呈现 54.25–54.34 个完整画面，0.2.5 为 54.20–54.37。两版均未达到稳定 4K60。

0.2.0 在局域网 3840×2160 的十分钟主动办公样本中，Windows 视频画布平均每秒呈现 59.72 张完整画面，帧间隔 p95 为 20.8 ms。另一次无操作测试在约 588 秒时停流。自动双向系统剪贴板的完整实机验收受 Windows 测试桌面锁屏限制；文字面板可独立收发。

## 构建

使用 Windows x64、Rust MSVC 工具链、Visual Studio C++ 生成工具和 Python 3。

```powershell
cargo build --workspace --release --locked
cargo test --workspace --locked
node --test (Get-ChildItem vendor/viewer/ard/tests/test.*.js).FullName
python tools/package.py
```

便携程序生成在 `dist/hu-remote.exe`。原屏和高级共享共用这一文件，高级共享由同一程序的子进程运行。

发布新版本时，将该 EXE 上传至对应的 `v版本号` GitHub Release，再把本次生成的 `dist/update.json` 复制到仓库根目录并提交到 `main`。客户端据此检查版本和文件校验值。

## 开源组件

高级共享使用 noVNC-ARD；H.264 组帧部分改写自 Mirra 公开的 MPL-2.0 文件。程序内「开源许可」列出主要组件，可按需查看完整声明。[Mirra 对应源码](https://mirra.qust.me/licenses/HpVideoAssembler.kt) · [音频组件对应源码](vendor/viewer/ard/hp/vendor/libav/sources/) · [重建脚本](vendor/viewer/tools/build-libav.sh)
