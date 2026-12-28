# Windows 原生文件与图片交换回归

在独立开发工作树的根目录运行。默认需要 Node、Python 的 cryptography 和 Rust Windows 工具链。无需 Mac、WebView2、真实账户、输入注入或用户剪贴板。

```powershell
& ./qa/native/exchange_windows/check.ps1
```

## 生产边界

- `ard-desktop/src/studio/exchange` 沿用 `mirra-win-ui.js` 的上传、接收、Finder 与剪贴板操作。上传从本地文件选择器或拖放取得路径，可多选并依次发送。下载、桌面、文稿为 Mac 目标文件夹快捷位置。Mac 文件协议沿用单个普通文件 128 MiB 的上限，不递归发送本地目录。Finder 通过 Option+Command+C 获取最多 16 个候选路径，需用户选取并点击接收。接收后只保存用户确认的本地路径，取消保存仍保留结果，关闭面板清除结果。
- 只有主动的可写 Studio 会话可开始交换。剪贴板按方向开关分流。保存 Windows 文件先暂存再提交，确认后新出现或元数据已变化的目标会被拒绝。自动同步不会在初次连接时发送已有截图。含文本的本地剪贴板优先处理文本。独立面板可明确选取图片或文本。文本预览与 Finder 不自动写入 Windows。
- 与 v0.3.5 一致，发送支持 PNG、JPEG，接收还支持 TIFF。保留单张输入 8 MiB、压缩载荷 7 MiB、位图 16,777,216 像素的边界。计算 PNG、SHA-256、zlib 和文件读写均在工作线程执行。UI 线程重新核对焦点、会话、方向和序列后才将图片排入 ARD。粘贴须在图片进入同一有序队列后发送 Command+V。Mac 没有单独的图片写入确认。
- 旧的原屏文本剪贴板无需该模块。Studio 共享一条有界回复队列，超时或失效请求留下顺序标记，防止旧回包被新的 Finder 或手动读取接受。图片写 Windows 前在锁内复核剪贴板序号及会话权限。读写同一图片时抑制回传，新的本地复制使上一任务失效。仅原有文本复制允许在限定时间内完成失焦前已发出的明确复制。

## 2026-12-28 本机观察

| 运行项 | 结果 |
| --- | --- |
| 旧版传输、图片、文本及保存脚本测试 | 117 通过 |
| `node qa/native/exchange-reference.mjs` | 10 个上传、下载和还原后剪贴板向量吻合 |
| Rust 核心交换与预处理 | 13 通过，含只读切换、写入顺序、读取取消和压缩预算 |
| Windows PNG、DIBV5 和写入守护纯测试 | 6 通过 |
| 桌面输入、剪贴板与交换 | 67 通过，7 个外部驱动测试默认跳过 |
| `node qa/native/input/compare.mjs` | 旧版与 Rust 输入差分通过，详见 docs/native/input.md |
| `node qa/native/exchange_windows/compare.mjs` | 192 个 v0.3.5 图片状态场景的读取、发送和去重写回计数吻合 |
| `python -B qa/native/exchange_windows/loopback.py` | 加密回环通过，229 条加密记录，0 个遗留按键 |

回环只监听随机 IPv4 本地端口，使用项目内 `android/tests/mac_fixture.py` 的内存测试端及其合成账户。测试覆盖文本往返、图片先于粘贴按键、Finder、双轴滚轮、固定锚点 1.5 倍捏合、0/32,769/2,097,153 字节顺序上传、接收 27 字节及 2,097,153 字节回显、临时目录另存并逐字节比较、取消后继续传输和只读拒绝。测试端内置 16 MiB 上限，128 MiB 边界由核心测试覆盖。测试没有连接真实 Mac，也没有运行 GPU 渲染。

[输入与剪贴板计时](../../../docs/native/input.md#输入到指定回显帧) 采用单独的加密 RFB 合成会话，对照文本、图片发送至标记帧和读取请求至完整字节验证两段延迟。默认脚本执行小样本回归，并核对两端对反色不符和跳号帧的 4 次拒绝。性能实测另用 release 程序，每种剪贴板载荷每端 256 项。均未操作 Win32 剪贴板。

## 128 MiB 文件、短读和回滚

[大文件测试及逐轮数据](files.md) 记录加密 A/B 的文件完整性、进程峰值和取消结果。默认脚本包含小文件、多选、路径与错误恢复。加测大文件和双向取消可运行以下命令。

```powershell
python -B qa/native/exchange_windows/limits.py --release --rounds 2
```

## Win32 剪贴板仍待隔离验收

```powershell
& ./qa/native/exchange_windows/check.ps1 -IsolatedWin32
```

最后一项只在新建的非交互窗口站及其独立桌面上运行。子进程在任何剪贴板访问前检查窗口站的身份、名称与不可见属性。禁止退回当前用户窗口站。在当前环境，`CreateWindowStationW` 使用 GENERIC_ALL 及最小权限集均返回 Windows 错误 5，拒绝访问。Windows Sandbox 与本地虚拟机命令也未发现。本轮在创建隔离对象时终止，未访问用户剪贴板。这项检查未通过验收，默认回归集不会将它计为通过。

实机仍需验证真实应用制作的 PNG、DIBV5、TIFF、文字与图片共存场景，连续截图、剪贴板争用、接收前切换窗口、Finder 多选、取消和重连、Windows 选择器交互与 Mac 确认，以及 128 MiB 文件和同步时帧时间。未移除旧版入口。
