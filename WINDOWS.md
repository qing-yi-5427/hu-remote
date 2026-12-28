# 互 · 在 Windows 上远程控制 Mac

互是一款 Windows 远程桌面工具，让你用手边的键盘和鼠标操作同一局域网里的 Mac。你可以打开 Mac mini 上的 Xcode 写代码，也可以把做好的文件传回 Windows。Mac 端只需开启系统自带的屏幕共享。

**[下载 Windows 64 位便携版](https://github.com/qing-yi-5427/hu-remote/releases/latest/download/hu-remote.exe)** · [查看更新记录](https://github.com/qing-yi-5427/hu-remote/releases)

[官网与交互演示](https://huremote.qyvega.top/) · [使用指南](https://huremote.qyvega.top/guides/) · [English website](https://huremote.qyvega.top/en/)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="crates/ard-desktop/assets/connection-window-dark.png">
  <img alt="互的 Windows 连接窗口，右上角可切换外观，连接时可选虚拟屏或 Mac 原屏" src="crates/ard-desktop/assets/connection-window.png">
</picture>

## 可以做什么

- **接着用 Mac 上的桌面。** 选「使用 Mac 原屏」，就能操作 Mac 显示器上已经打开的窗口。
- **给远程工作单独开一块屏幕。** 选「随窗口创建虚拟屏」，Mac 会按 Windows 窗口大小创建桌面，支持 Retina 和 4K。选择「自定义画面尺寸」可以指定初始画面区，例如 `2560 × 1440`，标题栏另算。Mac 按系统设置熄屏并通知会话后，对应的 Windows 远程窗口会自动关闭。
- **在两台电脑之间传内容。** 在虚拟屏里可以收发文件、同步文字和图片。要把 Windows 截图发到 Mac，请勾选「同步剪贴板」和「Windows → Mac」，再截图。使用 Mac 原屏时，剪贴板仅支持文字。Windows 的 Ctrl 快捷键默认对应 Mac 的 ⌘。
- **随时切回 Windows。** 可以全屏操作 Mac，也可以缩成置顶小窗，一边处理 Windows 上的工作，一边看 Mac 上的任务进度。

## 第一次连接

[Windows 连接 Mac 图文指南](https://huremote.qyvega.top/guides/windows-to-mac/) · [无显示器的 Mac mini](https://huremote.qyvega.top/guides/mac-mini/) · [4K 和 Retina 设置](https://huremote.qyvega.top/guides/4k-retina/)

1. **在 Mac 上**打开「系统设置 → 通用 → 共享 → 屏幕共享」，允许你准备登录的 Mac 账户访问。已启用「远程管理」的 Mac，确认该账户有控制权限即可。
2. **在 Windows 上**双击下载的 `hu-remote.exe`，点「查找设备」选择 Mac，也可以直接输入它的局域网 IP 地址或主机名。
3. 选择显示方式，输入 Mac 的账户和密码，点「连接」。点「保存配置」后，下次可从左侧「已保存」直接打开。

高性能虚拟屏需要运行 macOS Sonoma 14 或更高版本的 Apple 芯片 Mac。如果只想访问现有桌面，或使用 Intel Mac，请选「使用 Mac 原屏」。

如果希望虚拟屏在空闲时保持连接，可在直连高性能虚拟屏的「高级设置」中勾选「会话期间保持 Mac 唤醒」。此项默认关闭。修改高级设置后，互会自动记住这台 Mac 的选项，下次打开即可沿用。先在 Mac 上打开「系统设置 → 通用 → 共享 → 远程登录」，允许同一个 Mac 账户通过 SSH 登录（端口 22）。互在会话期间阻止空闲熄屏和休眠，实体显示器也可能保持亮起。会话结束后，Mac 恢复按自己的电源设置休眠。合盖、手动睡眠和锁屏仍由 macOS 处理。

首次启用保持唤醒时，请在可信局域网核实 Mac 的地址。互会单独记住此地址的 SSH 主机密钥。如果密钥改变，请核实设备，再从「高级设置 → 重置 Mac 身份信任 → 忘记防休眠 SSH 主机密钥」重置。

使用 Mac 账户直连时，首次请在可信局域网确认地址。互会记住该地址和端口的 RSA 登录密钥，后续连接会在发送账户凭据前核对。重装系统或更换 Mac 后，如果提示密钥改变，请先核实设备，再到「高级设置 → 重置 Mac 身份信任」重置。仅支持旧式 DH 账户认证的 Mac 请使用 SSH 隧道，主机身份由 Windows OpenSSH 验证。

## 常用操作

- 设备较多时，在左侧按名称或地址搜索。双击已有密码的设备即可连接。高级设置的展开状态也会随设备保存。
- 勾选「记住密码」后，通过首页提交的密码会在登录成功后自动保存。主动点「保存配置」会立即写入。修改已记密的认证方式或连接路径时，请确认目标设备并重新输入密码。
- 备用地址应指向同一台 Mac。直连原屏或虚拟屏时，只有主地址无法建立网络连接才会尝试备用地址。SSH 隧道不会切换为直连。
- 在首页右上角、紧挨「语言」左侧的「外观」里选择「跟随系统」「浅色」或「深色」。首页、原屏和虚拟屏的窗口与菜单会一起切换，Mac 桌面的颜色保持不变。原屏里的「窗口 → 外观」也能修改这项全局设置。「跟随系统」采用 Windows 的应用颜色模式。
- 原屏需要反转滚轮时，在「窗口」菜单勾选「反转鼠标滚动方向」，横向和纵向滚动会一起反转。也可以在连接前打开「高级设置 → 键鼠与剪贴板」勾选。每个已保存的连接会单独记住滚动方向。
- 拖动普通窗口的四边或四角即可调整大小。原屏、「自定义画面尺寸」和「固定 4K 桌面」会保持 Mac 分辨率，按比例缩放画面。按 F11 进入全屏，再按一次恢复先前的窗口状态。两端宽高比不同时，画面两侧或上下会留边。原屏按 1∶1 显示且超出窗口时，按住 Alt 拖动可以平移画面。若把 Alt 映射成 ⌘ 或 ⌃，改用 Ctrl+Alt 拖动，以便将 Alt 加点击传给 Mac。
- 互会按 Mac 记住显示器、位置、大小和最大化状态。原屏和随窗口变化的虚拟屏共用这份布局。「自定义画面尺寸」单独记位置，新连接从指定尺寸打开。全屏、置顶小窗和最小化不会覆盖普通窗口的位置。
- 多屏使用时，先把窗口移到想用的显示器再按 F11。若退出全屏后画面变糊，请在 Windows「设置 → 系统 → 屏幕 → 高级显示」选中对应显示器，对比切换前后的桌面模式、活动信号模式和刷新率。Mac 虚拟屏的分辨率会随显示方式变化，可按[双屏回归步骤](qa/fullscreen_modes.md)分开记录。
- 高性能虚拟屏中，如果 Mac 应用在画面里又画了一枚跟随鼠标的指针，互会在识别后暂时隐藏本机光标，重复指针消失后自动恢复。首次识别时可把鼠标移到两个不同位置，各停一下。若仍看到双指针，可在「工具 → 显示与音频设置 → 左侧齿轮 → 高级」中取消勾选「显示本机光标（高性能模式）」。
- 会话中暂停自动同步后，自动重连会保留暂停状态。全屏时按 F10 显示工具栏。
- 在「高级设置 → 键鼠与剪贴板 → 修饰键映射」中选择 Ctrl、Win、Alt 对应的 Mac 按键。六种排列都让三个按键各司其职，保存配置后按连接记忆。默认 Ctrl → ⌘ Command、Win → ⌃ Control、Alt → ⌥ Option。原来让 Ctrl 和 Win 都发送 ⌘ 的配置会自动改用这个默认值。习惯在终端按 Ctrl+C 中断命令时，可选 Ctrl → ⌃、Win → ⌥、Alt → ⌘，此时复制用 Alt+C。
- 从 Mac 复制文字到 Windows 时，在「高级设置 → 键鼠与剪贴板」中启用「同步剪贴板」和「Mac → Windows」。选中文字后，按当前映射为 ⌘ 的键加 C（默认 Ctrl+C），就可以切回 Windows 粘贴。要手动取回 Mac 上的文字，虚拟屏点「剪贴板 → 接收至 Windows」，原屏点「剪贴板 → 接收 Mac 剪贴板」。
- 在虚拟屏里，先点一下远程画面，再单按 Caps Lock，或点「工具 → 快捷键与输入法 → 切换 Mac 输入法」。这会向 Mac 发送 Control + 空格，切回上一个输入法，不受修饰键映射影响。Mac 需要已启用至少两种输入法和该快捷键。输入大写字母可按住 Shift。要让 Mac 自行处理 Caps Lock，可在「工具 → 输入与后台」里选择「将原始 Caps Lock 键发给 Mac」并保存。
- 直连高性能虚拟屏时，可在「高级设置 → 显示与性能 → 视频格式」里选「自动」。通过本机原生 HEVC 解码和 4K 分区显示检测后，自动模式会优先尝试 HEVC。经常看彩色小字或细线时，也可指定「HEVC 4:4:4（实验）」。若设备不支持，可切回「自动」或「H.264」。
- 在支持 NVDEC 和广色域显示的 Windows 电脑上，直连高性能虚拟屏时，互也会为 4K 四分区 H.264 尝试原生显示。此时「会话诊断」可见 `D3D11 NV12`。这种方式会多用一些显卡和本机内存，保留原始亮度分辨率，改善彩色边缘。设备不支持时会自动使用浏览器解码。H.264 的色度分辨率仍低于 HEVC 4:4:4。
- 画面卡顿时，原屏可在「窗口」菜单查看统计，虚拟屏可打开「工具 → 会话诊断」。其中 `pipeline` 显示最近一段时间的收包、组帧、解码和画面提交次数，`network` 按音视频流列出丢包和抖动。4K 画面可能分成四个区域传输，一次画面提交可以包含多个解码分区。 `inputWaits` 统计点击或按键后，因分区到达稳定而提前提交画面的次数。
- 可一次选择多个文件依次发送。接收文件后，请先点「另存到 Windows」完成保存，再清除结果或关闭面板。

<details>
<summary>开发、回归与本地打包</summary>

使用 Windows x64、Rust MSVC 工具链、Visual Studio C++ 构建工具、Windows SDK 和 WebView2。测试需要 Node.js 22 或更新版本，以及带 Python 3.11 或更新版本的 uv 环境。以下 PowerShell 命令从仓库根目录运行。测试使用本机合成数据，无需 Mac 账户。

```powershell
cargo fetch --locked
cargo test --workspace --all-features --locked -- --test-threads=1
node --test --test-concurrency=4 (Get-ChildItem vendor/viewer/ard/tests/*.js).FullName
cargo build --locked -p ard-desktop --features qa
uv run --with pillow python -B qa/native_loopback.py
uv run --with paramiko python -B qa/keep_awake_ssh_loopback.py
python -B qa/update_loopback.py
python -B qa/test_fullscreen_modes.py
python -B tools/generate_license_catalog.py --check
python -B tools/package.py
```

回环渲染测试会启动临时窗口，覆盖 4K 缩放、原始尺寸、局部更新和分辨率变化。`./build.ps1 Windows`、`./build.ps1 Both` 和 `python -B tools/package.py` 默认都生成 `dist/platforms/windows-x64/hu-remote.exe`，同时生成版本清单与 SHA-256。任务栏快捷方式可固定到这个路径。试验构建请用 `-OutputDirectory` 或 `--output-dir` 指定其他目录。发布前请单独验收真实 Mac 上的音视频、文件保存、休眠与重连。

</details>
