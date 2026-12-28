# 双屏全屏回归（#6）

Windows 端分别记录桌面模式、活动输出信号和目标窗口。Mac 端独立记录活动显示器的逻辑尺寸、像素尺寸和报告刷新率。脚本只写指定的新日志文件，不改显示模式、不发送按键、不读取画面。

## 实机步骤

1. 保留现有 Windows 扩展桌面配置。在「高级显示」对照两屏的桌面模式和活动信号模式。在同一设备、布局及连接配置下分别运行原版、PR 版和待合并版，记录构建摘要。目标复现环境为 1920×1080 60 Hz 与 3840×2160 100 Hz。缺少该组合、混合 DPI 或负坐标等条件时逐项标为未验证。
2. 分开测试原屏、随窗口、固定 4K 和自定义尺寸。每次等客户端显示远程画面后，用同一 Mac 测试账户新开 SSH 会话，再启动新的 Python 进程运行第一条命令。保持连接到该轮采集结束。若需要连接前或断开后的基线，分阶段分别运行，按显示器 ID 的变化确认虚拟屏归属。
3. 在 Windows 运行第二条命令。5 秒内切回待测普通或最大化窗口，等窗口稳定后按 F11，约 5 秒后再按 F11，保持窗口不动至采集结束。每次用新日志名。另用工具栏全屏按钮复测。
4. 主副屏分别检查位置、尺寸、DPI 和最大化状态。最大化后先用 Win+Shift+方向键移到另一屏，等稳定后再启动该轮。采集结束后手动还原一次，检查普通窗口是否留在目标屏并保持预期尺寸。另测手动缩小的固定画面窗口、跨屏边界窗口以及每组连续 10 次进入和退出。
5. 故意在全屏中移动窗口的试验单独记录。窗口跨屏会触发默认检查，此时可另用 `--displays-only` 检查输出，并对照窗口日志手工评估是否回到预期屏及工作区。
6. 在随窗口模式中，退出小窗后分别等待约 20、100、550 毫秒再按 F11。等两秒，对照正常全屏时 Mac 的像素和显示器 ID，退出后再检查。小窗期间应保留进入前的远端分辨率。
7. 另开一轮 `--displays-only`，在启动客户端前开始记录。用 Mac 端读数确认虚拟屏实际为 1920×1080 像素、60 Hz。分别测试 F11 返回、全屏中关闭窗口和断开后重连，程序退出后继续采样至少 3 秒。自定义画面的本地像素不能代替 Mac 端读数。重连后自定义模式按预设大小开窗，其他模式还需检查所记忆的最大化状态。

在 Mac 已安装 Python 3 的情况下运行，可单独复制脚本到 Mac。

```sh
python3 qa/fullscreen_modes.py --seconds 45 --out mac-01.jsonl
```

**如果 Mac 日志里没有活动显示器或读不到模式**，保留错误记录并重新采集。实测在虚拟屏创建前启动的 SSH 采集进程可能得到空的 `CGGetActiveDisplayList`。即使 `CGGetOnlineDisplayList` 能列出虚拟屏 ID，`CGDisplayCopyDisplayMode` 仍可能返回空值。在线 ID 只能用于诊断。等远程画面就绪后，新开 SSH 会话和 Python 进程，以新文件名复测。若仍然只能看到另一登录会话的显示器，将 Mac 虚拟屏标为未验证。错误样本即使随后恢复，也不能计作整轮通过。

在 Windows 10/11 上使用 Python 3.11 或更新版本。

```powershell
python -B qa/fullscreen_modes.py --seconds 20 --out win-01.jsonl
```

支持直接指定已核对的 HWND，十进制或十六进制均可。此时跳过 5 秒等待。仅采集输出时也可以在启动客户端前运行。

```powershell
python -B qa/fullscreen_modes.py --seconds 75 --interval-ms 20 --cycles 10 --hwnd 0x123abc --out win-repeat.jsonl
python -B qa/fullscreen_modes.py --seconds 90 --interval-ms 10 --displays-only --out win-outputs.jsonl
```

## 判读

- 校对两端时钟后按 UTC 对齐。默认每 50 ms 记录一行，包括未变化的样本、单调时钟 `elapsedMs`、读取耗时 `readMs` 和读取失败时的 `error`。发生读取错误或单次间隔、读取耗时超过目标周期的 3 倍与 50 ms 中的较大值时，该轮不能通过。短于采样间隔的变化仍然可能漏掉。
- 每个 Windows GDI 设备的 `pixels` 和整数 `hz` 是桌面模式。主屏标志、边界和有效 DPI 单独记录。`work` 用于解释任务栏偏移，工作区变化本身不算输出降档。通过前核对首条样本的显示器数量、分辨率和刷新率，只有一个桌面源时不能确认扩展双屏。脚本按首条样本对比后续读数，无法发现采集前已发生的降档。
- 脚本跟踪初始 HWND 和进程 ID，不检查应用名。每轮全屏要求外框和客户区都覆盖原屏，DPI 与显示器一致。退出后至下次进入前，末尾须连续两次采到与基线相同的窗口位置、尺寸、客户区、屏幕、DPI 和最大化状态。下一次进入前允许一条窗口过渡样本，最后一轮须稳定到采集结束。所有样本都检查输出变化、窗口身份、换屏及最小化。快速切换导致还原样本不足时，缩短采样间隔重测，不能用单条匹配判定通过。
- 最大化时每轮还检查 `normalWorkspace`。这是 Windows 保存的普通窗口工作区坐标。脚本会考虑顶部或左侧任务栏的偏移。若坐标仍留在另一屏，或某轮稳定后坐标发生变化，会标为证据不足。跨 DPI 移动后 Windows 可能合理地重新定位，须实际解除最大化，记录普通窗口所在屏、尺寸及标题栏可操作性。即使自动检查通过，跨屏用例仍需完成这一步。
- [QueryDisplayConfig](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-querydisplayconfig) 返回活动路径。按源设备名关联 GDI 设备，在其 `signals` 数组中按适配器与目标 ID 跟踪各输出。`signals[].pixels` 为[目标信号的有效像素](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/ns-wingdi-displayconfig_video_signal_info)，`hz` 为垂直同步频率，`pathHz` 为路径刷新率，两者以分子、分母记录。竖屏桌面 2160×3840 可对应 3840×2160 的原生信号，要按同一输出前后对照。信号读数不等于面板瞬时 VRR 或应用帧率。
- 若 Windows 的同一输出从 3840×2160、100 Hz 变成 1920×1080、60 Hz，保留切换前后日志并核实「高级显示」和显示器 OSD。若仅窗口矩形、所在屏或 DPI 变化，优先排查窗口还原。不要通过应用强写旧模式。
- Mac 的 [CGDisplayMode](https://developer.apple.com/documentation/coregraphics/cgdisplaymode) 读数中，`Width`、`Height` 是逻辑尺寸，`PixelWidth`、`PixelHeight` 是像素尺寸。1920×1080 点可对应 3840×2160 像素。`RefreshRate` 为 0 表示读数未知。两端显示器 ID 独立，ARD 请求的 60 Hz 不能证明 Windows 输出为 60 Hz。
- 随窗口模式允许 Mac 虚拟桌面跟随稳定后的画面区变化。固定 4K、自定义画面和原屏应只缩放显示。Windows PASS 仅覆盖实际采到的状态。`--displays-only` 不验证窗口。此工具不评估画面、闪烁、黑屏或性能，也不能排除采样间隔内的瞬态。

自动化脚本可在 `qa` 路径下导入 `windows_reader(hwnd)` 和 `mac_reader()`。两者返回一次读取函数。Windows 传 0 仅采集所有屏幕。使用 `capture(read, seconds, interval_ms)` 生成样本，`display_verdict(samples, max_gap_ms=50)` 仅检查输出，`verdict(samples, cycles=10, max_gap_ms=50)` 同时检查至少十次完整进入和还原。回放请保留所有原始行和字段，尤其是 `window.client`、`normalWorkspace` 和每个输出的 `signals`。指定 `max_gap_ms` 时每行都要有有效的 `elapsedMs` 和 `readMs`，省略该参数会跳过采样时序检查。两种判定均返回问题列表，空列表表示已检查项通过。

## 自动回归

从仓库根目录运行。Python 用例只模拟采集数据，Node 用例走实际 RFB 编码和合成会话，Rust 测试包括物理像素布局和全屏命令顺序。实机验证须另行执行。

```powershell
python -B qa/test_fullscreen_modes.py
node --test vendor/viewer/ard/tests/test.virtual-gate.js
cargo test --locked -p ard-links window_size
cargo test --locked -p ard-desktop fullscreen
cargo test --locked -p macdesk-studio window_size
```
