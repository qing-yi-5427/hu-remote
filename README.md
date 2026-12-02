# 互 · 在 Windows 上远程控制 Mac

互是一款 Windows 远程桌面工具，让你用手边的键盘和鼠标操作同一局域网里的 Mac。你可以打开 Mac mini 上的 Xcode 写代码，也可以把做好的文件传回 Windows。Mac 端只需开启系统自带的屏幕共享。

**[下载 Windows 64 位便携版](https://github.com/qing-yi-5427/hu-remote/releases/latest/download/hu-remote.exe)** · [查看更新记录](https://github.com/qing-yi-5427/hu-remote/releases)

![互的 Windows 连接窗口，可选择创建虚拟屏或使用 Mac 原屏](crates/ard-desktop/assets/connection-window.png)

## 可以做什么

- **接着用 Mac 上的桌面。** 选「使用 Mac 原屏」，就能操作 Mac 显示器上已经打开的窗口。
- **给远程工作单独开一块屏幕。** 选「随窗口创建虚拟屏」，Mac 会按 Windows 窗口大小创建桌面，支持 Retina 和 4K。也可以固定 Windows 画面区的大小，例如 `2560 × 1440`，标题栏另算。Mac 按系统设置熄屏并通知会话后，对应的 Windows 远程窗口会自动关闭。
- **在两台电脑之间传内容。** 用会话工具收发文件、传递剪贴板里的文字和图片。Windows 的 Ctrl 快捷键默认对应 Mac 的 ⌘。
- **随时切回 Windows。** 可以全屏操作 Mac，也可以缩成置顶小窗，一边处理 Windows 上的工作，一边看 Mac 上的任务进度。

## 第一次连接

1. **在 Mac 上**打开「系统设置 → 通用 → 共享 → 屏幕共享」，允许你准备登录的 Mac 账户访问。已启用「远程管理」的 Mac，确认该账户有控制权限即可。
2. **在 Windows 上**双击下载的 `hu-remote.exe`，点「查找设备」选择 Mac，也可以直接输入它的局域网 IP 地址或主机名。
3. 选择显示方式，输入 Mac 的账户和密码，点「连接」。点「保存配置」后，下次可从左侧「已保存」直接打开。

高性能虚拟屏需要运行 macOS Sonoma 14 或更高版本的 Apple 芯片 Mac。如果只想访问现有桌面，或使用 Intel Mac，请选「使用 Mac 原屏」。

使用 Mac 账户直连时，首次请在可信局域网确认地址。互会记住该地址和端口的 RSA 登录密钥，后续连接会在发送账户凭据前核对。重装系统或更换 Mac 后，如果提示密钥改变，请先核实设备，再到「高级设置 → 重置 Mac 身份信任」重置。仅支持旧式 DH 账户认证的 Mac 请使用 SSH 隧道，主机身份由 Windows OpenSSH 验证。
