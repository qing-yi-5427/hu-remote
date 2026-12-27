# 互

用 Windows 电脑、Android 平板或手机远程操作 Mac。Mac 端只需打开系统自带的「屏幕共享」。

**[下载 Windows x64](https://github.com/qing-yi-5427/hu-remote/releases/download/v0.3.2/hu-remote.exe)　·　[下载 Android 11+](https://github.com/qing-yi-5427/hu-remote/releases/download/v0.3.2/hu-android-0.3.2.apk)**

[v0.3.2 更新记录](https://github.com/qing-yi-5427/hu-remote/releases/tag/v0.3.2) · [SHA-256 校验值](https://github.com/qing-yi-5427/hu-remote/releases/download/v0.3.2/SHA256SUMS.txt) · [官网与演示](https://huremote.qyvega.top/) · [English](https://huremote.qyvega.top/en/)

## 第一次连接

1. 在 Mac 的「系统设置 → 通用 → 共享」中打开「屏幕共享」，允许你的账户访问。
2. 让两台设备连到同一局域网。打开「互」，选择自动发现的 Mac，也可以手动输入地址。
3. 输入 Mac 用户名和密码，选择接着用原屏，或新建一块适合当前窗口的虚拟屏。

高性能虚拟屏支持 Mac 声音和最高 60 帧/秒，需要 Apple 芯片 Mac 和 macOS 14 或更新版本。同一账户连接时，Mac 本机可能熄屏。

## 键盘和触控板

| 默认布局 | Ctrl | Win / 四叶键（Meta） | Alt | 复制 / 粘贴 |
| --- | --- | --- | --- | --- |
| Windows | ⌘ Command | ⌃ Control | ⌥ Option | Ctrl+C / Ctrl+V |
| Android | ⌃ Control | ⌘ Command | ⌥ Option | 四叶键+C / 四叶键+V |

两端均可在「修饰键映射」里选六种排列。Windows 从「高级设置 → 键鼠与剪贴板」进入，Android 从「键盘与指针」或「会话工具」进入。小米键盘上，Fn 和 Alt 之间印着四个小圆圈的就是四叶键。想让空格旁的 Alt 对应 Mac 的 ⌘，可选 **Ctrl → ⌃、四叶键（Windows 上为 Win）→ ⌥、Alt → ⌘**。

在平板上，先到「键盘与指针」自测，并开启「会话中自动接管触控板」。支持多点输入的触控板可以双指滚动、三指上滑打开调度中心、三指左右滑切换桌面。单按实体 Esc 释放指针。[键盘盖设置与手势](https://huremote.qyvega.top/guides/tablet-trackpad/)

[Windows 指南](WINDOWS.md) · [Android 指南](android/README.md) · [实测与限制](android/tests/acceptance.md)

## 从源码构建

在 Windows 的 PowerShell 7 中运行 `./build.ps1 Both`，生成 Windows EXE 和 Android 预览 APK。也可以单独指定 `Windows` 或 `Android`。两端共用根目录 `Cargo.toml` 的版本号。[构建环境与签名](android/README.md#从仓库根目录构建) · [离线测试](android/tests/LOOPBACK.md)
