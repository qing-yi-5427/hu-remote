# 高性能协商和虚拟屏控制

基线是 `v0.3.5` 的 `0dfb1360cb3dd5ba250bfcfbf1b7697fd36c419d`，迁移代码在 `crates/ard-core/src/hp_control/`。Windows 和 Android 使用同一状态机。旧查看器只作为此模块差分测试的参照。此文记录模块级证据，客户端整体的运行时依赖和真机结果另行验收。

## 复查方法

从仓库根目录运行以下 PowerShell 命令。差分测试需要 Node.js 24，Rust 产品不调用它。全部向量由本地合成数据生成。协商、序号和状态机测试均不连接真实设备，不读取 Mac 凭据。

```powershell
cargo test --locked -p ard-core hp_control::
node qa/native/hp_control/compare.mjs
node --test --test-concurrency=4 (Get-ChildItem vendor/viewer/ard/tests/*.js | Where-Object Name -Match '^test\.(hp-(virtual-display|feedback|seq|negotiation|plist|protobuf|session|capability|zlib)|virtual-gate|studio-fixed-window)\.js$').FullName
```

普通 Rust 测试忽略 `differential::js_v035`，第二条命令生成临时输入、显式执行该测试、用旧端解码 Rust 生成的合成请求，最后删除临时文件。测试以本地 `vendor/viewer/ard` 为准。更新对照源码时需重新标明版本并保留原结果。供下载的原生客户端无需安装 Node。

## 模块范围和结果

2026-12-28 在 Windows x64 运行，Node.js v24.14.0。选定的旧端测试通过 387 项，Rust 独立测试通过 37 项，差分脚本处理 19,363 条记录。记录包括初始化和事件，不能解读为同等数量的独立会话。

| 范围 | 实现 | 观察结果 |
| --- | --- | --- |
| ServerInit 和视频选择 | `mod.rs` | 能力字节全 256 种取值，24 组解码器选择与旧端相同。单独指定的 HEVC 不自动改用 H.264 |
| 0x1d 和像素坐标 | `display.rs` | 1,152 组窗口、固定大小和 DPR 组合，36 条单模式请求及默认单屏、双屏记录一致。另测 4K 面积限制、裁剪、Retina、非整数位置和边界拖动 |
| RTCP、RCTL 和序号 | `feedback.rs` | 16,600 个 RTP 到达记录、79 个发送报告、273 个速率报告、134 个复合接收报告、25 组 ACK 和 FIR 与旧端一致。包含时钟和序号回绕、迟到修复、重复和过期 |
| 1110 与 1010 | `negotiation.rs`、`plist.rs`、`protobuf.rs` | 50 个问候输入、6 个端口分类输入和 428 个应答输入与旧端一致。截断、单流省略分区数、重复分区计数、错误类型和变异数据均有覆盖 |
| 0x1c | 同上 | 24 份固定时间和合成密钥的请求，包头、会话标识、密钥、plist 结构和解压后的 protobuf 逐字节相同。zlib-rs 和 Node CompressionStream 选取的 DEFLATE 码流不同，完整压缩报文 0/24 逐字节相同，长度差最多 3 字节。脚本分别核实长度字段、每份原始 plist 的再编码和解压内容 |
| 会话生命周期 | `session/` | 31 个虚拟时钟场景、244 个事件。逐事件核对状态、失败原因、切换开始和结束、请求次数、编解码器、分区数、重协商和首次等待。另测传输重开、旧代回调、积压、输出停滞、隐藏恢复及仅一次的 AVC 刷新 |
| 桌面所有权及输入 | `route.rs` | 8 项 Rust 测试，覆盖普通虚拟登录授权、延迟元数据、相互矛盾的画面、可见回执、调整大小时的输入锁及 500 毫秒熄屏退抖 |

## 接入约定

1. 由已验证身份的 RFB 会话独占 `HpSession`，用同一单调时钟传入毫秒。先绑定原连接对应的 UDP 通道。仅当 `MediaReady`、`Encrypted` 和有效的 `Message1` 都到达后才会交付密钥。1110 和 1010 载荷均包含起始的两个大端长度字节。收到 1010 类型 1 时更新端口，协商答复仍须等待。
2. 严格按序消费动作。先 `stage` 新代的两个 92 字节密钥块，再把 `Offer.wire` 送入已加密隧道。旧请求被拒绝时撤销待定密钥。动作和密钥不能被格式化到日志，离开作用域后清零。会话仅持有 SSRC 与非机密配置。应答解压上限为每个媒体描述 1 MiB，超过上限、zlib 校验或终止标记无效时拒绝。
3. 在 `Activate` 时先切换 gate 和渲染器的代号，再激活相同代的媒体。确认第一幅完整画面前保留旧图，所有过期异步回调按代号丢弃。媒体线程负责保护和发送反馈，正常缩放期间保留旧端反馈，恢复时立即停止。视频与声音的采样时钟分别为 24 kHz 和 48 kHz。
4. 未获 ARD 命令 2 授权时，普通虚拟屏直接拒绝。高性能虚拟屏先以观察模式连接，屏蔽临时 RFB 图像、输入、剪贴板和文件。使用已加密的 v5 DisplayInfo2 证明虚拟归属。只有 `before_reveal` 或延迟的 `display_info` 给出 `Reveal` 才可显示。首次可见回执 `presented` 完成后恢复用户原来的控制或仅观看选择。延迟布局与画面矛盾时发起新的协商，7 秒内没有确认则拒绝。
5. 调整窗口时保留上一幅画面和原逻辑尺寸。收到新尺寸后锁住指针直到新表面可见。没有得到新画面的尺寸请求最多追加一次同模式重试。HP 已接收媒体应答后停止像素请求，同时保留 AutoFBUpdate 以继续收到光标和布局。
6. 调用方每轮更新等待虚拟屏资格、几何是否已变和实际接收进度，并送入 `Tick`。连接媒体最多 3 秒，首次 1110 等待 5 秒，仍在创建且已加密的虚拟屏可再等 5 秒。首次完整可见画面 5 秒，替换画面 2.5 秒，AVC 刷新 300 毫秒。30 秒内最多恢复三次，局部传输重开最多一次。自动 HEVC 才能启用兼容回退，GPU 队列压力重试保留原编码。备用呈现器必须由具备对应能力的平台显式启用。

## 首次协商与会话结束

旧版依据见 `vendor/viewer/ard/ard-patch.js` 的 `awaitingVirtualOffer`、`_ardHpOnState` 与 `vendor/viewer/ard.html` 的 `ardApplySessionChoice`、`ardOnHpState` 和断开处理。显式 HEVC 必须使用高性能通道。自动选中的 HEVC 可以按原协商流程改用 H.264。

* `SessionControl::video_outcome()` 记录高性能通道的最终决定，在派发失败事件之前写入，连接关闭后仍可读取。历史原因不能用于授予输入或显示权限。
* 已加密且尚在启动的虚拟屏经过 5 秒和一次 5 秒宽限仍无 Message 1，返回 `StartupTimeout`。开启重连、尚未重试且未开始流时，客户端可按原配置再试一次。
* 只有 Mac 明确批准虚拟登录、没有开始协商、窗口仍允许普通虚拟像素且没有强制 HEVC 时，才可能进入 `Standard`，由同一连接重新请求 RFB。只有媒体确认的虚拟画面不能代替登录授权。其余情况报告 `Failed`，撤销原画面的输入、显示和延迟回调权限。新连接重新检查所有授权。
* 以 `cargo test --locked -p ard-core --lib -- video::fallback_tests advanced::tests hp_control::route` 检查授权、编码、加密、宽限、显示器报告改变、既有代次、关闭和迟到激活。以上为核心测试，平台完整回环和真实 Mac 结果另列。

## 保留的边界

上述用例无法验证真实 Mac 接受请求、两端 GPU 的实际可见回调、平台音画同步、输入到光子的延迟、网络损失率或长时间运行稳定性。旧端的 WebSocket、WebCodecs 和页面计时由同源原生传输、原生展示和显式事件替代，平台必须各自接入。旧端基线和对照工具保留到整体验收。涉及的移植源文件标注 MPL-2.0，原许可证为 `vendor/viewer/LICENSE`。本模块未新增第三方运行时依赖。

## 回滚

按依赖逆序还原接入改动，再回退 `7e4051a`、`c67146a`、`f6bb777`、`d0e35fb`、`2d84db3`。全量对照应检出单独的 `v0.3.5` 工作树。不要在含用户未提交改动的主检出目录重置分支。
