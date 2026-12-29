# HP 媒体数据面

范围为 `crates/ard-core/src/hp_media`。基线是 v0.3.5，控制协商和反馈报文构造见 [hp-control.md](hp-control.md)。此处的回放、回环和微基准不能替代 Mac 实机验收。

## 数据流和回滚

- Windows 原有 SRTP 代码移到共享 `srtp.rs`，旧入口保留转发。新旧路径使用相同的报文校验、重放窗口和密钥代次约束，反馈密文按通道维护索引。旧版 JS 的组帧和调度仍保留在 `vendor/viewer/ard/hp`，Node 仅参与测试。
- `MediaWorker` 由会话的实际 TCP 本地和对端地址绑定 UDP 5900、5901，支持 IPv4 和 IPv6。两个 socket 和 SRTP 状态由同一线程持有。mio 唤醒处理命令、定时器和收包，每轮最多 64 个报文，控制队列 32 项。退出时取消后续回调，回调内部销毁不会 join 自身。其他线程销毁最多等待 100 ms，回调仍应尽快返回。
- 按协商顺序执行 `set_ports`、`stage`、发送 Offer、`commit`。预备密钥只处理对应代次，在 Answer 前缓存已认证数据，上限 8 MiB 或 16,384 包。失败回退用 `abort`，重协商时旧会话可以单独暂停反馈。反馈包括逐图 ACK、50 ms 速率反馈、每秒 RR 和按控制器要求发送的 FIR。
- 单解码器接收同一代的有序 Annex B 码流。解码顺序号 DON、各 SSRC 的 RTP 序号、Mac 采集帧号各自展开。AVC 支持带私有封装的 avcC、STAP 和 FU，HEVC 支持带 DON 的单 NAL、聚合和分片。保留 H.264 参数集、真正的帧内切片和 HEVC 随机访问判断。每个图像最多 8,192 个分片，组帧缓存限制 512 张图像和 64 MiB。损坏或超时会报告恢复事件，不能把任意后续 P 帧当关键帧。
- `AvcColor::metadata_for_picture` 根据切片实际引用的 PPS/SPS 获取 H.273 色彩标签和首帧释放提示。每次换代重建跟踪器，每个 DON 独立保存计算结果。Android 可在自含参数集的关键帧使用 `VideoPicture::display_p3()`，按原版匹配 SMPTE 432 原色。
- `CaptureQueue<T>` 将解码器返回的资源按采集帧号和条带行号合并。首张桌面建立全部行，后续可更新脏行。显示高度按真实非尾行高度确定，最后一行裁去底边填充。使用已呈现帧的回执和在途条带情况决定等待时间。旧资源、迟到帧、已替换行和取消时的清理由 `T::drop` 负责。
- 音频为 48 kHz 双声道 AAC-ELD，每帧 480 对样本。4 包乱序窗口，连续丢包最多插入 500 ms 静音。共享 PCM 环按 60 ms 起播，欠载后每次加 20 ms，最多 100 ms，超过 250 ms 回到目标储备。
- `Timeline` 按各 SSRC 的 SR 与 RTP 建立单调时钟映射。缺 SR、时钟跃变及切代时以到达时间为准。只有两路都收到 SR 才能用 `AvSync` 比较相应输出时间。正数表示视频晚于音频。收到时间包括传输和排队，不能直接换算成端到端延迟。

## 平台接线

`crates/ard-core/src/video/driver.rs` 中已有控制器接线。以下展示回调交接，省略平台持有、错误上报和锁。

```rust
let worker = MediaWorker::bind(tcp.local_addr()?, tcp.peer_addr()?, deliver)?;
worker.set_ports(ports)?;
worker.stage(generation, &keys)?;
// 由控制层发送 Offer 并校验 Answer
worker.commit(config)?;
let mut queue = CaptureQueue::<TextureHandle>::new(config)?;

// MediaEvent::Video(picture)
queue.submit(&picture)?;
decoder.submit(picture.don, picture.data)?;

// 解码输出回调必须先校验 generation
queue.decoded(don, width, height, texture, Instant::now())?;
while let Some(capture) = queue.poll(Instant::now()) {
    let source = capture.source;
    presenter.present(capture)?;
    queue.acknowledge(source, Instant::now());
}
timer.set(queue.deadline(Instant::now()));
```

计时器到点后再次 poll。异步呈现应在真正成功显示时按 FIFO 调用 acknowledge，失败时进入恢复流程。reference_only 只给出可跳过输出的 DON，仍须将压缩帧送解码器。确认不再回调的 DON 要 retire。切代时 hold 并替换队列，同时清理旧解码器和音频缓存。容量、几何、代次和解码错误均应向控制器报告，不能静默丢弃。

## 复测

安装 Node、Python 3 和支持 libx264/libx265 的 FFmpeg CLI。以下 PowerShell 命令在仓库根目录执行。普通 Rust 测试不依赖这些外部工具。完整回放可显式指定 PYTHON 以兼容 Windows PATH 中带引号的目录。

```powershell
$env:PYTHON = (Get-Command python).Source
node qa/native/hp_media/vectors.mjs
cargo test --release --locked -p ard-core hp_media -- --include-ignored --test-threads=1 --nocapture
cargo test --locked -p macdesk-studio --lib -- --test-threads=1
```

- `oracle.mjs` 拦截 v0.3.5 的测试调用，原样记录输入、输出、丢包、阻塞和时序。74 个视频实例和 19 个音频实例，141,352 次喂包，逐字节匹配 140,109 张编码图像和 72 帧 AAC，另有 10 次停滞和 8 次稀疏阻塞查询。排除 6 个只能出现在 JS 对象中的字段错误，例如 undefined 和超出 u16 的序号。Rust 另测线格式边界。
- `color.mjs` 对照旧版 avc-color.js 和 libx264 生成的 Display P3 SPS，456 次检查覆盖多组 PPS/SPS、低时延提示、损坏字段和截断输入。这项测试不验证显示设备色域或实际像素转换。
- `sparse.mjs` 在受控时钟下重放原生 VideoSink 的分区调度。34 组场景，共 2,386 次有序检查，覆盖 119、120、121 ms 尾行边界。独立 Rust 测试还覆盖回绕、回调迟到、切代和底边裁剪。
- `vectors.mjs` 用固定测试材料通过旧版 WebCrypto 生成比对向量。5 项本机 UDP 测试覆盖预接收、换代、重定向、反馈顺序、空闲唤醒和回调内销毁。客户端及旧入口共用的库测试另行验证。测试不记录真实密钥或桌面内容。

### 共享 PCM 环的逐样本对照

```powershell
cargo test --locked --offline -p ard-core --lib hp_media::differential::legacy_pcm_oracle -- --ignored --test-threads=1
```

`qa/native/hp_media/pcm.mjs` 直接使用 v0.3.5 的 `pcm-ring.js`，将生成的双声道 Float32 测试块与每次请求的预期结果传入 Rust 测试进程。覆盖 128、480、479、481 和 960 对样本的读取，模拟停顿后的集中到包、重置、回卷、端点短读、超量写入和软件队列上限。每次操作对比储备目标、长度、写入、播放、欠载和丢弃计数。所有读取都比较两声道的完整位模式，包括静音和负零。

2026-12-29 本机通过。6 次重置、512 次写入、921 次有效读取、62 次静音读取，共 343,746 对样本。强制超限和欠载是测试输入，用于验证兼容行为。此项不涉及声卡、设备时序、授权入口或额外的到包自适应策略。

## 同输入组帧微基准

2026-12-28，Windows x64，rustc 1.99.0 release，Node 24.14.0。FFmpeg testsrc2 生成 3840×544 的 240 张编码条带，按每次 4 行条带组成 60 次采集，桌面可见区 3840×2160。AVC 为 4:2:0，HEVC 为 4:4:4。每种编码各生成一次输入，Node 和 Rust 预载相同的已解析包。每端预热 4 轮，采样 24 轮，每种编码共 1,440 次。计时包含组帧和交付，SHA-256 一致性检查在计时外。

| 编码 | 输入包数 | 路径 | P50 μs | P95 μs | P99 μs |
| --- | ---: | --- | ---: | ---: | ---: |
| AVC | 10,120 | Node 基线 | 86.80 | 165.60 | 509.00 |
| AVC | 10,120 | Rust | 13.90 | 16.70 | 94.50 |
| HEVC | 4,383 | Node 基线 | 35.70 | 79.60 | 292.70 |
| HEVC | 4,383 | Rust | 6.10 | 7.60 | 57.60 |

表中为第一轮数据。第二轮完整 24 项测试均通过，AVC 两端 P50/P95/P99 为 62.00/96.60/406.50 和 9.50/14.00/61.00 μs，HEVC 为 27.00/52.40/247.50 和 4.20/6.30/35.60 μs。两轮同一编码的各路径输出 SHA-256 相同。负载和编码器版本可改变包数及耗时。独立 SRTP 测试在 32,000 个合成包上两次分别约为 108 万和 99 万包/秒，未包含 socket 开销。以上结果不覆盖真实网络、桌面变化、CPU/GPU 占用、显存、解码、视频呈现、音画同步、重连或长时间运行。相关实机验收以 [performance.md](performance.md) 和 [coverage.md](coverage.md) 为准。

## 来源和许可

源自 v0.3.5 参考实现的文件保留 MPL-2.0 标识。AVC 包格式同时保留 Mirra 0.21 的授权来源，见 `nal.rs` 和 [vendor/viewer/LICENSE](../../vendor/viewer/LICENSE)。发行时应提供对应 MPL 文件源码及修改，保留原始通知。共享代码不需要载入旧 JS 或 WebAssembly。

## 四条带缺失后的恢复

`ae6d86e` 在已启动的四条带视频中等待后续完整编码单元被同一个缺口阻塞 80 ms。允许请求完整刷新的连接在下一次 50 ms 反馈检查时至多请求一次。静止画面不触发。仍等到原组帧期限，若旧包补齐就照常解码。否则只接受从第 0 条带的独立随机访问点开始、解码顺序连续、采集帧号相同且更新、依次覆盖四个区域的完整桌面。显示队列保持上次画面，解码完成后整幅替换。条件不足仍重新协商。用 `cargo test --locked -p ard-core --lib -- hp_media::video::tests hp_media::capture_tests::repair` 检查回绕、缺块、重复、混帧、旧帧、CRA、禁用反馈和迟到输出。

[受控断点记录](windows-refresh-01.json)来自 Windows 隔离桌面。真实 Mac 用只读 4K 虚拟屏，每次 32 秒。临时测试程序在送出 640 个编码单元后仅在本地丢弃下一个待组装单元。两次均保持第一代 NVDEC 和同一音频输出，音频丢失和欠载均为零。时间从本机丢弃起算，间隔为内容变化的 DXGI 提交间隔。未测物理屏幕或扬声器。

| 编码 | 请求刷新 ms | 四块齐备 ms | 最长提交间隔 ms | 因缺口放弃的已缓存单元 |
| --- | ---: | ---: | ---: | ---: |
| H.264 | 92.3 | 159.9 | 212.5 | 31 |
| HEVC | 86.4 | 124.2 | 217.5 | 20 |

4K60 加密回环在第 156 幅画面跳过第二条带，收到刷新请求后从下一幅重新播放完整编码序列。v0.3.6 计时版 H.264 最长间隔 493.0 ms，HEVC 缺少同口径记录。候选分别为 217.9、233.7 ms。两次首幅均完整，回执 1,893/1,920，差额等于从缺失的 DON 621 到恢复前的 647。故障注入仍未通过无损回环标准。无损对照均收到 1,920 条回执和 800 个音频包。四次原生试验均在最后音频输入后 80–88 ms 报一次欠载。早期低精度时钟试验单列，包含未响应刷新时的重配及首次方案的混合画面。自 `88290af` 起发送节奏和提交记录统一用高精度计时器。

### 局域网自然缺失

同一 Mac、4K H.264 四带、NVDEC，静音只读，不注入故障。[第 81、84 和 85 轮](windows-refresh-01.json)分时进行，网络、时长和内容不同。第 81 轮在改动前遇到一次缺口，重新协商视频并重启音频，最长间隔 573.85 ms。

第 84 轮运行 45 分钟，启动到首次提交 3684 ms，变化画面 56.29 Hz，提交间隔 P50/P95/P99 为 17.68/19.15/84.14 ms。约 840、2039 秒出现两个缺口，分别在 222.44、223.99 ms 后恢复。两次第一幅提交都包含四个连续条带，间隔内未呈现的 80 个序号对应组帧跳过 76 个和显示队列替代 4 个。视频、音频各启动一次。进程树 CPU、工作集和专用显存中位数分别为 0.121 核、355.2 MiB、822.3 MiB。退出后核对临时保活和远程连接均为零。

第 85 轮同样运行 45 分钟。首次提交 4563 ms，56.26 Hz，间隔 P50/P95/P99 为 17.67/19.31/84.18 ms。第一个缺口未能在原流恢复，重新协商后间隔 676.76 ms。第二个在同一代恢复，间隔 222.29 ms，跳过 34 个单元，显示队列替代 2 个。两轮相邻两次缺口都相隔约 1200 秒。第 85 轮结束后，Mac 回程为 Wi-Fi，实测地址缓存期限 1200 秒，对端路由剩余 869 秒，与末次缺口相距约 331 秒吻合。仅有时间关联，未改变网络设置。

**未通过连续性验收。** 组帧缺失、视频队列追帧和[音频欠载](windows-audio.md#第-84-轮原速播放)均计入。此项只观察恢复行为，未验证物理显示延迟或音画感受。

## 持续拥塞下的完整画面

调用 `reference_only(now, android)` 只读地计算可以省略显示的 DON。所有输入仍按顺序送入解码器。只有平台收到非空省略请求后，才用同一时间和实际接受的 DON 调用 `commit_reference_only(now, android, &omitted)`。在收到该目标或更新画面的 FIFO 提交确认前，`catching_up()` 返回 true，禁止继续把目标向后移动，也禁止批次优化略过它。更早的图层会被释放，参考帧完成时仍需 `retire(don)`。旧输出晚到时按过时图层计数，不能重新绘制。该保护对应基线 `video-sink.js` 的 `_catchUpSource` 和 `_minimumSource`。

`cargo test -p ard-core hp_media::capture_tests -- --include-ignored --test-threads=1` 覆盖 640 条持续到达的条带与 10 次有界追帧、捕获号回绕、延迟 ACK、部分接受及旧组释放，并与原 JS 定时参考做差分。

## 经过真实发送报告关联的声画观测

每次收到有效的 RTCP SR 时，将该来源的 48 kHz 音频或 24 kHz 视频时间投影到同一 NTP 时间轴。缺少 SR、时间基准不合理或发生时钟突变时，不能用到达时间替代发送时间估算同步误差。视频只使用本次实际提交的条带。相同来源的多次解码保留最终可见的 DON。按屏幕从上到下选取第一个具备该来源真实 SR 映射的条带，不依赖解码回调顺序或测得的延迟。没有映射时保留 `None`，不复用前一次刷新留在屏幕上的其他条带。

- `MediaStats.sender_reports`、`media_units`、`correlated_units` 为五个来源各自的累计数。第 0 项是音频，第 1 至 4 项是视频，从上到下。分别表示可建立映射的发送报告数、送往平台的完整单元数、其中具有真实映射的单元数。分片、门控后的设备消费量及视频提交次数不属于此口径。
- `CaptureStats.correlated_commits` 为携带映射的实际确认次数。`first_correlated_commits` 同时模拟原来按最初解码输出选择的方法，两者均以 `commits` 为分母。更新前的旧日志没有这两项，不能追补估算。关联覆盖率与音画时差分别报告。
- 单元测试覆盖多条带乱序回调，最新 DON 替换已有图层，当前条带无 SR 且屏幕仍显示其他条带，以及 SR 的 SSRC 回绕、断点和通道不匹配。测试不涉及真实声卡或屏幕。

### 同一采集帧的条带时钟

只在 QA 构建设置 `HU_QA_STRIPE_CLOCKS=1` 后采集。Mac 可能只为部分视频 SSRC 提供 SR。每个会话代使用独立的 64 槽环，先按 16 位采集号展开，按同一采集内第一个完整的条带单元对比，和解码顺序号及提交顺序分离。只保留六组配对的累计计数。不会把重复条带、迟到超过窗口的条带或不同代的同号帧配对。不会移动解码、呈现或音频播放时钟。

- `unique`、`repeats`、`changed_repeats`、`too_old` 分别记录各条带首次完整单元数、重复总数、重复中 RTP 时间戳不同的次数和超出 64 个采集号窗口的次数。前两类与超窗数之和等于全部送出的完整视频单元数。
- `overlap` 和 `equal_rtp` 统计同一采集内两个条带同时出现的次数及其中 RTP 时间戳一致的次数。横向比较的基准为每对首次相遇时的相对偏移，按 32 位回绕计算。`different_offset` 是偏离该基准的次数，`largest_shift_ticks` 是相对偏移变化的最大绝对值。仅报告变化，不记录 SSRC 或绝对时间。
- `one_mapped` 和 `both_mapped` 按已收到真实 SR 的来源区分。同帧时间戳一致只能说明这些配对样本的相对偏移为零。没有 SR 的条带仍然不能计入直接关联的声画同步覆盖率。

运行 `python -B qa/native/soak.py .work/session --output .work/session-report.json` 校验每代样本单调性、完整单元收支和六对计数。开关已请求但没有数据时报告失败。单测 `hp_media::stripe_clocks` 覆盖乱序、重复、RTP 及采集号回绕、旧帧和代际隔离。

### 单条带发送时钟的观测边界

每个 SSRC 仍只接受自己的有效 RTCP SR。标准 `sender_ntp`、`correlated_units`、`correlated_commits`、`skew_us` 和音频连续性记录不使用跨条带推算。Windows 的逐图通知只传本轮标识、编码和画面规格，避免把反馈配置及收发 SSRC 带到界面，保留每次通知不超过 256 字节的编译检查。

测试构建可启用 `HU_QA_STRIPE_CLOCKS=1`。接收端以同一轮协商内展开的 16 位画面号配对，只取每条带的首个完整单元，在最近 64 个画面内比较六组相对偏移。输出只含计数和最大差值，不含绝对时钟、流地址或画面。单开此选项没有任何推算。

另加 `HU_QA_STRIPE_ESTIMATE=1` 才会记录独立的估算。该实验检验其它条带与条带 0 共享 24 kHz 视频时钟的假设。两次参考 SR 的发送时间需相隔 0.5 至 2 秒，RTP 增量与之相差至多 48 个时钟单位。目标条带须从未给出自己的 SR，并在至少 4 个不同时间点有相同画面号、相同 RTP 时刻的重叠，跨度至少 250 ms。距最近重叠超过 1 秒或距参考 SR 超过 2 秒时，不再给出估算。每次重新协商都清空依据。

通过 `qa/native/studio.py` 录制，再调用 `qa/native/soak.py`。只有当前实际提交的条带没有直接映射时，独立字段 `estimated_video_skew_us` 才可能有值。分析工具单列窗口快照中直接、估算的数量及后者的有符号和绝对偏差。若出现同画面时钟不等、重复单元时钟冲突、超出观测环、协商代次不符、计数矛盾或证据不完整，整次测试不输出估算分位数。单元计数和界面快照分母不同。该推算不能用于定时播放、填补直接覆盖率或给出物理声画同步结论。
