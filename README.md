# 互

在 Windows 上通过局域网连接 Mac，使用 macOS 自带的屏幕共享。可跟随窗口大小创建虚拟屏，也可操作 Mac 原屏。支持键鼠控制、双向剪贴板和文件传输。

[下载 Windows x64 便携版](https://github.com/qing-yi-5427/hu-remote/releases/latest/download/hu-remote.exe)

## 使用

1. 在 Mac 的「系统设置 → 通用 → 共享」启用「屏幕共享」或已授权的「远程管理」，允许所用账户访问。
2. 下载 **hu-remote.exe**，放在固定文件夹后双击，输入 Mac 的地址和账户。勾选记住密码时使用 Windows 凭据管理器。
3. 已保存的 Mac 可从「已保存」直接连接。只有一条保存记录时，启动器会自动选中它。选择「随窗口创建虚拟屏」或「使用 Mac 原屏」。高性能虚拟屏需要支持该模式的 Apple 芯片 Mac、可用的媒体 UDP 通路，以及 Windows 上的 Edge WebView2 Runtime。受限网络可使用原屏兼容连接。

虚拟屏默认「自动（清晰优先）」。在高 DPI 显示器上使用 Retina，窗口很大时将传输保持在约 4K 像素预算内，Mac 字号可能稍大。选择「匹配 Windows 工作区」可优先保留逻辑桌面尺寸。窗口小于 Mac 接受的显示模式时，客户端会等比缩小画面。需要指定分辨率时，可选「匹配窗口物理像素」、Retina 或「固定 4K 分辨率」。使用 Mac 原屏时，工具栏可切换「适应窗口」与 1:1 原始像素，按住 Alt 拖动可平移。

控制高性能虚拟屏时，默认由 Windows 绘制光标。关闭高级设置中的「显示本机光标」可改为显示 Mac 视频里的指针。

会话工具可收发文件和剪贴板图片，单个文件上限为 128 MiB。Windows Ctrl 默认映射为 Mac ⌘，可在设置中关闭。

在远程窗口双击标题栏可最大化或还原，点击标题栏的全屏按钮可切换全屏。互会记住每台 Mac 的普通窗口大小，下次连接时恢复。

启动器首页显示当前版本。点「检查更新」，发现新版后点「立即更新」，程序会下载、校验、替换原文件并重新启动。首次从 0.2.3 或更早版本升级，请手动下载一次。连接配置沿用当前 Windows 用户的 `%LOCALAPPDATA%\PerchDesk`，已保存的密码沿用 Windows 凭据管理器。若旧快捷方式指向其他文件名，可从程序内重新创建。界面可选简体中文或 English。

## 性能与已知限制

在配有 RTX 5090 D 的 Windows 电脑上，通过局域网连接 Mac 的 3840×2160 虚拟屏。0.2.6 候选版在 60 秒办公滚动测试中平均显示 59.95 帧/秒，最长更新间隔 43.8 毫秒。重复测试中也出现过约 43 帧/秒的区间。硬件、网络和负载都会影响帧率。

支持 NVIDIA HEVC 4:4:4 硬解的宽色域电脑优先使用 DirectComposition 呈现，以保留代码和彩色小字细节。原生呈现中断时，客户端会在同一连接内恢复共享 HEVC 呈现。启动时会在独立进程探测 NVIDIA 驱动，探测失败时自动选择 H.264，并优先请求整帧传输。整帧绘制耗时过高时，客户端使用视频合成器，并在后台将 Mac 的 Display P3 桌面转换为 sRGB 输出。一次 4K 局域网办公滚动实测中，Windows 窗口连续 30 秒平均显示 52.79 个不同源帧/秒。四组测试颜色与 Mac 原始色值的最大通道差在滚动时为 5/255，静止时为 3/255。高级设置可手动选择编码。

视频缺包时，客户端保留上一幅完整桌面，等新画面就绪后再显示。虚拟屏调整分辨率时，鼠标输入会等新画面可用后恢复，防止点到旧画面的位置。使用 Mac 原屏时，如果服务端改变输出尺寸，客户端会保留旧画面，等新尺寸的所有像素到齐后再切换。

Windows 系统剪贴板的自动双向粘贴仍待完整实机验收。旧版曾在 Mac 显示器休眠时停流，本版尚未复测长时间无人操作后的恢复。

## 构建

使用 Windows x64、Rust MSVC 工具链、Visual Studio C++ 生成工具和 Python 3。

```powershell
cargo build --workspace --release --locked
cargo test --workspace --locked
node --test (Get-ChildItem vendor/viewer/ard/tests/test.*.js).FullName
python tools/package.py
```

便携程序生成在 `dist/hu-remote.exe`。原屏和高级共享共用这一文件。需要离线程序包和源码 ZIP 时，运行 `python tools/package.py --archives`。

发布新版本时，将该 EXE 上传至对应的 `v版本号` GitHub Release，再把本次生成的 `dist/update.json` 复制到仓库根目录并提交到 `main`。客户端据此检查版本和文件校验值。

## 开源组件

高级共享使用 noVNC-ARD；H.264 组帧部分改写自 Mirra 公开的 MPL-2.0 文件。程序内「开源许可」列出主要组件，可按需查看完整声明。[Mirra 对应源码](https://mirra.qust.me/licenses/HpVideoAssembler.kt) · [音频组件对应源码](vendor/viewer/ard/hp/vendor/libav/sources/) · [重建脚本](vendor/viewer/tools/build-libav.sh)
