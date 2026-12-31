# 互 · Windows x64 原生开发预览

解压整个便携包，打开 `hu-remote.exe`。请把同目录的 `hu-avcodec-aac.dll` 和许可文件一起保留。开发预览沿用原有本地配置和凭据存储，正式版仍可单独运行。不要覆盖已安装的正式版。切回旧版前先关闭所有预览窗口。两个版本共用设置，退出预览不会撤销你主动保存的变更。首页「检查正式版」只查找比当前基线更新的正式版。确认切换后，正式版会替换本文件夹中的预览程序。若要并行保留，请分目录存放。

在 Mac 的系统设置中开启屏幕共享，使用允许远程连接的账户。首次连接请核对主机身份。虚拟屏幕、声音和高性能编码取决于 Mac 提供的能力。只有主动开启会话保活时才使用受信任的 SSH 连接启动系统自带的临时保活命令。无需在 Mac 上安装客户端。

在“高级设置 → 显示与性能”勾选“连接时静音”，可为这台 Mac 保存静音偏好。连接后用工具栏恢复声音，重连会保留这次选择。没有声音时，可在“显示与音频设置”或“会话诊断”查看本机播放问题。

连接后，可在工具菜单选择“发送文件”或“接收文件”。也可把 Windows 文件拖进可操作的远程桌面窗口，核对文件和 Mac 目标文件夹后点“发送”。从 Mac 接收的文件请及时另存，断开连接或切换为仅查看会清除尚未保存的内容。

**验收状态**　本包用于本地评估。Windows 私有桌面和局域网测试不能替代跨显示器实际颜色、实物输入到显示、扬声器与画面同步或所有设备的兼容性验证。当前迁移矩阵和未解决的问题见同批源码包中的 `docs/native/coverage.md`、`docs/native/performance.md` 和 `docs/native/windows.md`。开发分支沿用基线版本号。带编号的预览包在首页版本号后显示 `#` 和包号。精确核对请查看 `build-info.json` 和 SHA-256。

## 许可与源码

- 应用内的开源许可页和 `licenses/catalog.json` 列出第三方许可、原作者及 Rust 移植来源。标有 MPL-2.0 的文件使用 `licenses/MPL-2.0.txt` 中的许可。部分图像还原代码参考 Independent JPEG Group 的工作。This software is based in part on the work of the Independent JPEG Group.
- 与本便携包同时提供的 `Hu-Remote-native-source.zip` 包含本次构建对应的源文件、许可、生成工具和对照测试，保留旧版实现供比较。运行便携包无需 Node.js、JavaScript 或 WebView2。
- 可替换的 `hu-avcodec-aac.dll` 使用 FFmpeg 9.0，由 Fabrice Bellard 及 FFmpeg 贡献者开发，依 LGPL-2.1-or-later 提供，不附担保。模块负责 AAC-ELD 解码。启用可选 HEVC 兼容解码的构建在 `build-info.json` 中标为 `hevc_compatibility_dll`。
- `hu-avcodec-aac-source.zip` 提供完整库源码、修改、编译选项、适配代码、重建脚本和许可。在解压目录查阅 `build_native_audio/NOTICE.txt` 及可选的 `NOTICE-HEVC.txt`。允许为自用修改和替换该库，也允许为调试此类修改进行逆向工程。退出应用，使用兼容的 DLL 替换原文件后重新打开即可。

## 核对本地交付

外层的 `SHA256SUMS.txt` 覆盖两个压缩包和已经解压的 Windows 目录。可用 PowerShell 的 `Get-FileHash -Algorithm SHA256` 核对。重建方式和整包检查命令见源码中的 `docs/native/windows.md`。
