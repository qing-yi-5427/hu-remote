# 双屏全屏回归（#6）

Windows 端分别记录桌面模式、活动输出信号和目标窗口。Mac 端独立记录活动显示器的逻辑尺寸、像素尺寸和报告刷新率。脚本只写指定的新日志文件，不改显示模式、不发送按键、不读取画面。

## 复测 #6 的新反馈

[v0.3.5 用户反馈和三张截图](https://github.com/qing-yi-5427/hu-remote/issues/6#issuecomment-8170589061)中，Mac 使用 1920×1080 原屏，Windows 上的「互」在 1080p 60 Hz 副屏反复切换全屏。异常出现在接入 Intel Graphics 的 4K **主屏**。

| 操作 | 主屏桌面模式 | 主屏活动信号 |
| --- | --- | --- |
| 全屏前 | 3840×2160，100 Hz | 3840×2160，100 Hz |
| 副屏全屏时 | 3840×2160，99.90 Hz | 3840×2160，99.90 Hz |
| 退出后 | 1920×1080，99.90 Hz | 3840×2160，99.90 Hz |

### 反馈者可以直接记录两块屏

在 Windows 验证包中解压并启动 `hu-remote.exe`，使用原来的混合刷新率，把「使用 Mac 原屏」窗口放到副屏。可选的 `hu-display-check.exe` 双击即开始采样，65 秒后自动结束。先试 F11，再单独启动一次记录工具试工具栏。每轮都在退出全屏后留几秒，不用修改任何系统设置。若出现异常，可提前停止切换并等记录结束。

同目录的 `hu-display-日期-时间.txt` 会列出两块屏的起始状态、变化时间和结束摘要。可先查看内容再决定是否分享。工具只读 Windows 显示参数，不记录画面、窗口标题、按键或连接信息，也不会上传数据。日志没有「结束」一行表示采集未完成。这个工具无法判定黑屏，也不检查窗口还原。

开发者可运行 `python -B qa/fullscreen_report.py` 生成同类文本。用 `--seconds 30 --out new.txt` 可以指定时长和新文件名。用 `python -m PyInstaller --onefile --console --name hu-display-check qa/fullscreen_report.py` 可单独打包记录工具。

### 采集窗口和精确输出

1. 保留当前显示设置，记录显卡型号、驱动版本和两屏初始模式。选择「使用 Mac 原屏」，把普通窗口移到副屏，等画面稳定。运行下方命令，5 秒内切回「互」。
2. 用 F11 完成 10 次全屏往返，每次进出各停留约 2 秒，最后保持窗口不动。再用新文件名测试工具栏按钮。记录黑屏时间点，并在「高级显示」选回同一块主屏核对上表三阶段。
3. 只要一块屏的模式变化，哪怕随后恢复，也保留日志。反馈者在双屏都为 60 Hz 时没有遇到异常。已有同刷新率环境可单独作为对照，不能替代混合刷新率测试。

```powershell
python -B qa/fullscreen_modes.py --seconds 65 --interval-ms 10 --cycles 10 --out secondary-f11.jsonl
python -B qa/fullscreen_modes.py --replay secondary-f11.jsonl --interval-ms 10 --cycles 10
```

第二行只在本地回放 Windows 日志，支持 v0.3.5 原始 JSONL。沿用采集时的 `--interval-ms`、`--cycles` 或 `--displays-only`。截图只体现系统显示的数值，不能从中推断精确分数、原始显示源字段或触发原因。

验证修订版的原屏窗口时，两条命令均可附加 `--native-border`。每次进入全屏至少要采到一次保留 `WS_BORDER`、不带其余普通边框样式、客户区原点与屏幕左上角一致的样本。仍要求窗口外框与客户区像素完整覆盖屏幕。旧版、虚拟屏以及没有 `windowStyle` 和 `clientOrigin` 的旧日志不使用此选项。

### 此次 Windows 修订的边界

F11 和工具栏共用 `App::set_fullscreen`。原屏由 eframe 的 OpenGL 窗口显示，egui-winit 0.33.3 请求 winit 0.30.13 的 `Borderless(None)`。底层直接改显示模式的调用位于独占模式分支。没有发现把 Mac 的原屏尺寸写入 Windows 显示配置的调用。

修订版在原生根窗口进入全屏时保留 `WS_BORDER` 样式位，由原有无装饰窗口逻辑保持完整客户区。这借鉴了 [Qt 的 Windows OpenGL 全屏说明](https://doc.qt.io/qt-6/windows-issues.html#fullscreen-opengl-based-windows)。该说明涉及合成问题，不能证明反馈者的 Intel 驱动触发了同一机制。探测显示模式变化时不应通过强写旧模式进行补偿。

显示器重新枚举后若系统提议的外框恰好等于当前屏幕加标准边框，则只修正本窗口的外框。跨屏后的最大化还原会额外核实 Windows 实际记录的普通窗口所在屏。本次基于 v0.3.5 的验证包未改动 WebView2 虚拟屏客户端或 Android。

### 2026-12-29 复核

Windows 11，NVIDIA 显卡，主屏 3840×2160，竖向副屏 2160×3840，两屏均为 159.975 Hz 和 150%。用实际 Windows 窗口在隔离桌面连接本地 1920×1080 合成原屏会话。分别测试已发布的 v0.3.5 和此次 Windows 验证版。

| 项目 | v0.3.5 | 验证版 |
| --- | --- | --- |
| 副屏进入和退出全屏，F11 与工具栏各 12 轮 | 24/24 | 24/24 |
| 主副屏、跨屏、缩小窗口、最大化再还原 | 11/11 | 11/11 |
| 快速连续切换，每组两次往返 | 10/10 | 10/10 |
| 向全屏窗口注入标准边框外扩请求后，窗口和客户区仍精确覆盖本屏 | 0/4 | 4/4 |

表中工具栏使用模拟点击，原版有一次需要重发。最后一行仅验证对特定窗口尺寸请求的处理。前三组两版都没有测到 Windows 桌面或活动信号降档。未在反馈者的 Intel 混合刷新率环境下复现，不能据此认定黑屏或主屏桌面降档已解决。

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
- 报告对比每个屏幕自身的基线，标出每种变化最早出现的样本号和时间。`GDI desktop pixels` 是 Windows 桌面尺寸，`CCD source pixels` 对应 `signals[].sourcePixels`，`active signal pixels` 对应目标有效像素。`active signal vSync` 与 `CCD path refresh` 分开比较精确分数。即使整数刷新率未变，100 → 99.90 Hz 也能单独检出。源尺寸变化同时目标像素不变时，不应将其报告为信号降至 1080p。不要通过应用强写旧模式。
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

## v0.3.5 实测范围

Windows 11 扩展桌面，主屏 3840×2160、159.975 Hz、150%。副屏为竖屏，日常使用 2160×3840、159.975 Hz、150%，混合测试使用 1080×1920、60 Hz、100%。A、B、D 分别为独立构建的 v0.3.4（578d05a）、PR #7（edbf0f0）与发布版。表内为通过案例数和总数，各组会重复覆盖相同操作。

| 环境与操作 | A | B | D |
| --- | --- | --- | --- |
| 混合双屏接真实 Mac，原屏、随窗口、固定 4K | 9/15 | 13/15 | 15/15 |
| 日常双屏接真实 Mac，同三种模式 | 10/12 | 12/12 | 12/12 |
| 真实 Mac 退出小窗后跟随全屏，含间隔 20 和 100 毫秒 | 2/4 | 2/4 | 4/4 |
| 本地合成会话，真实窗口与显示器，四种模式 | 33/48 | 45/48 | 48/48 |
| 本地合成会话，每屏每模式连续往返 10 次 | 50/80 | 80/80 | 80/80 |
| 本地合成会话，超高自定义窗口 | 3/3 | 2/3 | 3/3 |

原屏移到 100% 的副屏后，旧版和 PR 都可能把 664 像素宽的窗口还原成 740 像素。随窗口模式下，退出小窗立即全屏还会让 Mac 虚拟屏停在先前的 2204×1252。发布版分别恢复到原宽度和全屏所需的 3840×2160。

另将真实 Mac 虚拟屏设为 1920×1080 像素、60 Hz。日常双屏用 F11 退出，混合双屏从全屏直接关窗并重开，三版均未测得 Windows 桌面或活动信号降档。有一次重开窗口再关闭后 Mac 枚举短暂为空，随后独立读数回到原屏。Windows 输出采集独立进行。

个别连接结束后，在下一次连接前曾读到 Mac 上不同 ID 的 1080p 60 Hz 显示器，随后回到原屏。固定 4K 关窗专项复测中，三版各两次关闭，约第 7 至 15 秒共 54 次独立复读均为原屏。这个短暂读数的原因仍不确定。

**[Issue #6](https://github.com/qing-yi-5427/hu-remote/issues/6) 仍需反馈。** 本机主屏切至 4K 100 Hz 后，Windows 在启动客户端前就报告目标暂不可用并回到原模式，未能在这个精确组合上完成对照。窗口检查通过不能证明物理降档问题已解决。图像抽样也无法排除极短闪烁和显示器本身的黑屏。
