# 互 · Windows x64 原生版

打开 `hu-remote.exe` 即可使用。正式版沿用已保存的连接和 Windows 凭据，首页「检查更新」可直接升级。完整便携包包含可替换的解码库和许可证。只下载正式版 EXE 时，客户端会按需在 `%LOCALAPPDATA%\HuRemote\Codecs` 准备同版本解码库，无需额外下载。若使用带编号的开发预览，请解压整个目录，保留同目录 DLL。

在 Mac 的系统设置中开启屏幕共享，使用允许远程连接的账户。首次连接请核对主机身份。虚拟屏幕、声音和高性能编码取决于 Mac 提供的能力。只有主动开启会话保活时才使用受信任的 SSH 连接启动系统自带的临时保活命令。无需在 Mac 上安装客户端。

在“高级设置 → 显示与性能”勾选“连接时静音”，可为这台 Mac 保存静音偏好。连接后用工具栏恢复声音，重连会保留这次选择。没有声音时，可在“显示与音频设置”或“会话诊断”查看本机播放问题。

如果退出全屏后另一块显示器的分辨率发生变化，请在首页“外观”勾选“窗口化全屏”，再按 F11。它会用普通窗口铺满当前显示器，对原屏和虚拟屏均有效。取消勾选后，下次全屏恢复默认方式。

在“高级设置 → 键鼠与剪贴板”按设备选择滚轮方向和输入法。默认沿用 Mac 的滚动方向，由 Mac 处理输入和选字。选择“Windows 习惯”可反转滚动。选择“Windows 输入法”可用本地词库，候选框定位在远程鼠标指针附近。原屏的“窗口”和虚拟屏的“工具”菜单都能即时切换。虚拟屏菜单中的改动仅用于本次连接和自动重连。

在同一处选择剪贴板同步方向。开启 Windows → Mac 后，切到本地或最小化仍会发送新复制的内容。连接多台时，先激活要接收的 Mac 窗口，再到 Windows 复制。只有前台远程窗口能写入 Windows 剪贴板。复制敏感信息前可暂停同步。仅查看时双向同步均停用。

连接后，可在工具菜单选择“发送文件”或“接收文件”。也可把 Windows 文件拖进可操作的远程桌面窗口，核对文件和 Mac 目标文件夹后点“发送”。从 Mac 接收的文件请及时另存，断开连接或切换为仅查看会清除尚未保存的内容。

**验证范围**　Windows 隔离测试和局域网实测的环境见源码包中的 `docs/native/coverage.md`、`docs/native/performance.md` 和 `docs/native/windows.md`。如遇多显示器、解码或音频问题，可在会话诊断里查看本机状态，核对版本时请使用 `build-info.json` 和 SHA-256。

## 许可与源码

- 应用内的开源许可页和 `licenses/catalog.json` 列出第三方许可、原作者及 Rust 移植来源。标有 MPL-2.0 的文件使用 `licenses/MPL-2.0.txt` 中的许可。部分图像还原代码参考 Independent JPEG Group 的工作。This software is based in part on the work of the Independent JPEG Group.
- 与本便携包同时提供的 `Hu-Remote-native-source.zip` 包含本次构建对应的源文件、许可、生成工具和对照测试，保留旧版实现供比较。运行便携包无需 Node.js、JavaScript 或 WebView2。
- 可替换的 `hu-avcodec-aac.dll` 使用 FFmpeg 9.0，由 Fabrice Bellard 及 FFmpeg 贡献者开发，依 LGPL-2.1-or-later 提供，不附担保。模块负责 AAC-ELD 解码。启用可选 HEVC 兼容解码的构建在 `build-info.json` 中标为 `hevc_compatibility_dll`。
- `hu-avcodec-aac-source.zip` 提供完整库源码、修改、编译选项、适配代码、重建脚本和许可。在解压目录查阅 `build_native_audio/NOTICE.txt` 及可选的 `NOTICE-HEVC.txt`。允许为自用修改和替换该库，也允许为调试此类修改进行逆向工程。退出应用后，把环境变量 `HU_REMOTE_CODEC_DLL` 设为你信任的兼容 DLL 的绝对路径，重新打开即可。移除变量即恢复内置版本。开发预览可替换 EXE 旁的 DLL。

## 核对本地交付

下载页的 `SHA256SUMS.txt` 覆盖该版本的发布文件，可用 PowerShell 的 `Get-FileHash -Algorithm SHA256` 核对。重建方式和整包检查命令见源码中的 `WINDOWS.md`。
