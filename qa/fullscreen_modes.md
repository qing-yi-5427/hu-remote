# 双屏全屏回归（#6）

先确认变化发生在哪一端。Windows 观察器读取所有活动桌面输出的当前模式、DPI、主屏标记和前台目标窗口。Mac 观察器单独读取活动显示器的逻辑尺寸、像素尺寸和报告刷新率。两者都只在本机写入指定的新日志文件，不改显示模式、不发送按键、不读取画面。

## 实机步骤

1. 准备 Windows 扩展桌面。先设主屏为 1920×1080 60Hz、100%，副屏为 3840×2160 100Hz、150% 或 200%。在 Windows「高级显示」确认各屏的桌面模式和活动信号模式。使用同一设备、同一布局，分别跑原版和修复版。
2. 连接 Mac 后，可选在 Mac 终端先运行下方第一条命令。使用独立的终端会话，保持远程窗口连接。按开始连接前后出现的显示器 ID 和系统设置确认虚拟屏归属。原屏、随窗口、固定 4K、自定义尺寸分别复测。
3. 在 Windows 运行第二条命令。5 秒内切回待测的普通或最大化窗口，之后不要切换前台窗口。约第 8 秒按 F11，第 13 秒再按 F11，保持窗口不动至采集结束。每次换新日志名。另用工具栏全屏按钮复测。
4. 检查是否回到原屏、原位置、原大小和原最大化状态，最大化用例再手动还原一次检查普通窗口。每组连续切换 10 次复测，适当增加采集时长。切换主副屏、将 4K 放到左侧或上方、125% 缩放、最大化后 Win+Shift+方向键移到另一屏、手动缩小固定画面窗口后再进全屏都要覆盖。
5. 单独做断屏、全屏中换屏或改 DPI 的恢复测试。主动改变拓扑会触发工具的差异报告，此时手工检查窗口是否在可用工作区、标题栏可见、恢复原布局后能否正常使用。该组不计入模式保持测试。

在 Mac 已安装 Python 3 的情况下运行，可单独复制脚本到 Mac。

```sh
python3 qa/fullscreen_modes.py --seconds 45 --out mac-01.jsonl
```

在 Windows 10/11 上使用 Python 3.11 或更新版本。

```powershell
python -B qa/fullscreen_modes.py --seconds 20 --out win-01.jsonl
```

## 判读

- 按 UTC 对齐两端日志。每约 100 ms 采样一次，仅写初值和变化。Windows 用当前模式的整数 Hz，不能区分 59.94 与近似整数，也不测瞬时 VRR。极短变化可能漏采。窗口与整屏边界必须有明确区别，否则该轮不可判定。
- Windows 的同一输出若从 3840×2160、100Hz 变成 1920×1080、60Hz，保留切换前后日志并核实「高级显示」活动信号模式和显示器 OSD。不要通过应用强写旧模式。仅窗口矩形、所在屏或 DPI 变化时，先排查窗口还原。
- Mac 的 Width、Height 是逻辑尺寸，PixelWidth、PixelHeight 是像素尺寸。1920×1080 点可对应 3840×2160 像素。RefreshRate 为 0 表示没有可用读数。ARD 请求的 60Hz 不代表 Windows 也切到了 60Hz。
- 随窗口模式允许 Mac 虚拟桌面跟随稳定后的画面区变化。固定 4K、自定义画面和原屏应只缩放显示。Windows PASS 只覆盖采到的输出与窗口状态，不能代替 Mac 验收或证明驱动行为。
- 脚本按前台 HWND 选窗，不验证进程名。开始采样时若目标有误，舍弃该轮。不同系统的显示器 ID 不能直接互相匹配。

## 自动回归

从仓库根目录运行。Python 用例只模拟采集数据，Node 用例走实际 RFB 编码和合成会话，Rust 测试包括物理像素布局和全屏命令顺序。实机验证须另行执行。

```powershell
python -B qa/test_fullscreen_modes.py
node --test vendor/viewer/ard/tests/test.virtual-gate.js
cargo test --locked -p ard-links window_size
cargo test --locked -p ard-desktop fullscreen
cargo test --locked -p macdesk-studio window_size
```
