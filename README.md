# 互

用 Windows 电脑、Android 平板或手机远程操作 Mac。Mac 端只需打开系统自带的「屏幕共享」。

**[下载 Windows x64](https://github.com/qing-yi-5427/hu-remote/releases/download/v0.4.6/hu-remote.exe)　·　[下载 Android 11+](https://github.com/qing-yi-5427/hu-remote/releases/download/v0.4.6/hu-android-0.4.6.apk)**

[v0.4.6 更新记录](https://github.com/qing-yi-5427/hu-remote/releases/tag/v0.4.6) · [SHA-256 校验值](https://github.com/qing-yi-5427/hu-remote/releases/download/v0.4.6/SHA256SUMS.txt) · [官网与演示](https://huremote.qyvega.top/) · [English](https://huremote.qyvega.top/en/)

Windows 和 Android 共用 Rust 会话核心。两端均使用原生界面，运行时无需 WebView、JavaScript 或 noVNC。Windows 直接打开 EXE，Android 正式版可覆盖安装并保留设置。[升级与验证范围](docs/native/README.md) · [v0.3.6 历史版本](https://github.com/qing-yi-5427/hu-remote/releases/tag/v0.3.6)

## 第一次连接

1. 在 Mac 的「系统设置 → 通用 → 共享」中打开「屏幕共享」，允许你的账户访问。
2. 让两台设备连到同一局域网。打开「互」，选择自动发现的 Mac，也可以手动输入地址。
3. 输入 Mac 用户名和密码，选择接着用原屏，或新建一块适合当前窗口的虚拟屏。

高性能虚拟屏支持 Mac 声音和最高 60 帧/秒，需要 Apple 芯片 Mac 和 macOS 14 或更新版本。同一账户连接时，Mac 本机可能熄屏。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="crates/ard-desktop/assets/connection-window-dark.png">
  <img alt="Windows 连接首页，可查找局域网内的 Mac，选择虚拟屏或原屏" src="crates/ard-desktop/assets/connection-window.png">
</picture>

**Windows 剪贴板**　打开「高级设置 → 键鼠与剪贴板 → Windows → Mac」后，即使窗口最小化，新复制的内容仍会发送到最近操作的那台 Mac。复制敏感内容前可暂停同步。只有前台远程窗口能更新 Windows 剪贴板。[多窗口和双向同步说明](WINDOWS.md#常用操作)

## 键盘和触控板

| 默认布局 | Ctrl | Win / 四叶键（Meta） | Alt | 复制 / 粘贴 |
| --- | --- | --- | --- | --- |
| Windows | ⌘ Command | ⌃ Control | ⌥ Option | Ctrl+C / Ctrl+V |
| Android | ⌃ Control | ⌘ Command | ⌥ Option | 四叶键+C / 四叶键+V |

两端均可在「修饰键映射」里选六种排列。Windows 从「高级设置 → 键鼠与剪贴板」进入，Android 从「键盘与指针」或「会话工具 → 更多」进入。小米键盘上，Fn 和 Alt 之间印着四个小圆圈的就是四叶键。想让空格旁的 Alt 对应 Mac 的 ⌘，可选 **Ctrl → ⌃、四叶键（Windows 上为 Win）→ ⌥、Alt → ⌘**。

## 用平板触控板操作 Mac

在「键盘与指针」里打开「会话中自动接管触控板」。可先用「触控板自测」确认键盘盖能传几个触点。

- **双指捏合**　把指针移到网页或 PDF 上，在支持的 Mac 应用中连续缩放。Mac 无需另装软件。连接不支持原生手势时会自动改用快捷键。
- **双指滑动或轻点**　横向、纵向滚动，或轻点呼出右键菜单。
- **三指滑动**　左右切换桌面，上滑打开调度中心，下滑查看当前应用的所有窗口。也可以改成三指拖移、四指切换桌面。
- **单按 Esc**　释放指针，让触控板回到 Android。[查看手势演示](https://huremote.qyvega.top/#android) · [设置指南](https://huremote.qyvega.top/guides/tablet-trackpad/)

连接中，下拉顶部小横条或触发一次 Android 返回即可展开工具栏。点「更多」查看详细设置。**工具栏展开时再返回，或点红色退出按钮，就会断开连接。**

[Windows 指南](WINDOWS.md) · [Android 指南](android/README.md) · [实测与限制](android/tests/acceptance.md)

## 从源码构建

在 Windows 的 PowerShell 7 中运行 `./build.ps1 Both`，生成 Windows EXE 和 Android 预览 APK。也可以单独指定 `Windows` 或 `Android`。两端共用根目录 `Cargo.toml` 的版本号。[构建环境与签名](android/README.md#从仓库根目录构建) · [离线测试](android/tests/LOOPBACK.md)

首次贡献可先在 Windows 上用 PowerShell 7、Python 3.12+ 和 Node.js 24 运行本机检查，无需连接 Mac、安装 Android SDK 或配置签名。Node.js 用来对照旧版的诊断导出和多屏选择逻辑。解压正式版的源码包后也能直接运行这些检查。

```powershell
python -m pip install cryptography paramiko Pillow pywin32 pefile
./build.ps1 -CheckOnly
```

完整构建加 `-Test`。旧版 JS 和 WebView 实现供 `-Legacy` 构建与对照测试使用。许可证请按各目录、文件头和第三方声明核对，详见 [Windows 依赖](crates/ard-desktop/licenses/overview.json)、[Android 依赖](android/app/src/native/assets/notices.txt)和[旧版查看器许可](vendor/viewer/LICENSE)。
