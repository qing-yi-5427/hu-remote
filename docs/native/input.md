# Windows Studio 输入迁移

基线为 v0.3.5 的 `vendor/viewer/ard/{desk-controls,studio-text,ard-patch}.js` 和 `vendor/viewer/noVNC/core/{rfb,input/gesturehandler,input/keyboard}.js`。迁移后的输入实现位于 `crates/ard-desktop/src/input.rs` 和 `input/`，由 `RemoteInput::set_studio` 启用。原屏继续使用既有缩放、离散滚轮、按键与文本同步路径。关闭或回滚 Studio 的接入可单独恢复原屏行为。JS 仅用于测试基线。

## 行为与边界

| 模块 | 迁移及验证范围 |
| --- | --- |
| 设置 | 沿用配置目录内的 `studio-controls.json`，保留旧版 10 个快捷键默认值和三指向上、向下、向左、向右、轻点的五个绑定。旧文件可省略 `capsLockPassthrough`。写入使用同目录临时文件并原子替换。快捷键使用 Mac 键义，按显示顺序按下、反序释放，绕开物理键映射。 |
| 物理键 | Ctrl、Win、Alt 的六种布局保留左右侧。仅在已捕获、聚焦的查看窗口内观察修饰键和 egui 遗漏的特殊键。普通键只记录不含内容的事件分隔符，超限即释放，失焦移除观察。连续 LCtrl、RAlt 间隔小于 50 毫秒时识别 AltGr。 |
| 输入法 | 默认单击 Caps Lock 发送 Mac Control+Space，过滤重复、组合触发和本地大写灯对拉丁字母的影响。允许直接转发 Caps Lock。启用 egui IME 输出，预编辑留在本地，提交按 Unicode 标量分段且保留 CRLF，避免重复的 Text 事件。 |
| 相对定位 | 锁定时只消费 raw MouseMoved，按每点像素数换算，再统一映射至裁剪、缩放和偏移后的图像。Esc、失焦、只读、阻塞和关闭释放本地捕获及已按远端键。方向键每次移动 12 点，Enter 超过 550 毫秒为右击。 |
| 滚动和缩放 | 将 egui 内容方向换算为 DOM 增量，点、行、页的倍率分别为 1、19、456，按自然滚动设置同时翻转两轴。核心生成 ARD 0x17 两条记录。支持能力 23 的 Mac 收到固定锚点的开始、变化、结束和取消阶段。独立 Zoom 事件停顿 150 毫秒后结束。 |
| 触控板模式 | 单指相对移动，一指或两指点击，双指质心滚动与每帧 0.82 衰减的惯性，双指间距变化超过 9% 时在本地缩放至 0.25–6 倍。三指位移小于 22 点为轻点，否则按主方向触发绑定。过滤 egui-winit 为同一触点生成的伴随鼠标事件。 |
| 直接触摸 | 轻点、双击位置吸附、长按右键、拖动和双指方向判定沿用旧版阈值。双指滚动使用 ARD 精细增量。支持原生捏合时发送 magnify，缺少能力时保留 Control 加滚轮。原生 Touch 和离散 Zoom 的事件源不同，后者缺少能力时缩放本地视图。 |

## 可复测证据

在独立工作树根目录运行以下命令。Windows 与 Node 均使用本地进程。测试无需 Mac、账户、Windows 剪贴板内容或真实按键注入。

```powershell
cargo test --locked -p ard-desktop --no-default-features input::
node qa/native/input/compare.mjs
node --test vendor/viewer/ard/tests/test.studio-text.js vendor/viewer/ard/tests/test.studio-images.js
```

2026-12-28 的输入单元测试 37 项通过，另有 1 项差分由 Node 单独唤起。旧版文本及图像测试 111 项通过。差分从原始 JS 处理器收集 2,089 条快捷键解析、84 条修饰键与 Caps Lock 映射、768 条滚动、10 个手势场景及其 10 份配置、104 帧按键、鼠标与触摸事件。整数、标签和事件顺序一致。惯性只在小数转换时容许 0.00001 点的浮点误差。每次测试创建临时数据文件，结束后删除。滚轮差分检查送入 ARD 的增量，实际 wire 另由核心 `gestures::tests` 验证。

本轮没有连接 Mac，未访问用户的真实剪贴板。合成 egui、Win32 消息元数据及 JS DOM 回放不能覆盖驱动层输入。还需实测 Windows 高 DPI、多显示器、物理左右键与 AltGr 布局、触控板、触屏、输入法候选窗口、失焦和捕获恢复，验证 GPU 层指针、端到端输入延迟、快捷键触发图片同步，以及只读和重连场景。完成这些检查前保留旧版路径。
