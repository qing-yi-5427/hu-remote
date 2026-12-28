# Windows 原生 AAC-ELD 与 WASAPI

## 选择依据

本机用 [Microsoft AAC Decoder](https://learn.microsoft.com/en-us/windows/win32/medfound/aac-decoder) 的两种裸帧输入格式实测。正对照为 FFmpeg 生成的 AAC-LC 静音，ARD 样本取自 `android/tests/hp_fixture.py`。两种格式均解出 48 kHz、双声道、32 位、1024 对样本的 LC 数据，ELD 的两次 SetInputType 均返回 `0xC00D36B4`。因此 Windows 侧使用独立的 AAC-ELD 解码库，不依赖 WebAssembly、脚本或浏览器。Mac 和 Android 无需安装 DLL。

## 构建及随包内容

环境为 Windows x64、Python 3.12 以上、Git for Windows、Visual Studio 2022 C++ x64 Build Tools、Windows SDK。构建机可使用已有的 [MSYS2 GNU Make](https://packages.msys2.org/packages/make?repo=msys&variant=x86_64) 包，默认从官方仓库拉取 4.4.1-3 并验证固定 SHA-256。Make 只参与构建，不随程序分发。

```powershell
python qa/native/audio/probe.py
python tools/build_native_audio.py --output target/release
# 离线方式
python tools/build_native_audio.py --output target/release --make-package C:\cache\make-4.4.1-3-x86_64.pkg.tar.zst
```

输出目录须保留两项。

- `hu-avcodec-aac.dll` 是可替换的 LGPL-2.1-or-later 动态库。适配器和 FFmpeg 在同一 DLL 内。Rust 仅按版本化 C ABI 调用，不链接 FFmpeg 静态库。加载使用实际 exe 所在目录的绝对路径，解析依赖限制在 DLL 目录与 System32。缺库或 ABI 不匹配会进入诊断状态，视频仍可继续。
- `hu-avcodec-aac-source/` 含原样的 FFmpeg 9.0 源码包、LGPL 和 FFmpeg 组件说明、构建脚本、适配器完整源码、修改补丁和替换步骤。修改只涉及本地化 MSVC 识别与断言路径。启用唯一解码器 AAC，关闭非自由和 GPL 组件、自动依赖、网络、程序及额外媒体库。构建脚本校验生成配置。用户可在此目录运行 `python build_native_audio.py --output rebuilt`，替换 DLL，无需重编译主程序。保留修改、调试、逆向调试替换库的许可，并在产品许可页保留来源和对应源码位置。分发前复核 [FFmpeg 许可说明](https://www.ffmpeg.org/legal.html)。

2026-12-28 在 MSVC 19.44、SDK 10.0.26100.0 上两次独立构建，其中一次仅使用输出源码目录。结果均为 1,148,928 字节，SHA-256 为 `f771d56d13ed1d0df7ac55ae8d5e2a008c9aa429001206075e483c435de94966`。dumpbin 显示依赖仅为 KERNEL32 和 bcrypt，导出仅有三个 v1 函数。不同编译器和 SDK 版本可能产生不同文件。运行时不固定 DLL 摘要。

## 接线与时钟

`WindowsAudio::new(muted, volume)` 为每个会话创建独立工作线程。正常构建收到第一帧才加载解码器并打开默认渲染设备。回调 submit 只交付帧，不等待设备。队列容量 25 帧，超限丢弃最旧待处理帧并计数。断线 reset 或收到更新的代次会清空旧输入、重建解码器及 PCM 储备，停止并重置旧端点。设备丢失后下一次音频输入触发重试，最短间隔 500 ms。空闲 2 秒释放设备。会话最终退出时显式调用幂等的 `shutdown()`。即使回调仍持有引用，后续输入也会被拒绝，设备与诊断线程开始收尾。故障驱动拖延超过 150 ms 时记录超时并允许窗口退出。

硬件输出使用 [WASAPI 共享模式事件驱动](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudioclient-initialize)，48 kHz 立体声浮点，端点按需转换。音量只影响应用内 PCM。静音仍按播放速率消费数据，并提交 SILENT。实际显示后传入 `shown(generation, stamp, shown_at)`。[IAudioClock](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudioclock-getposition) 到达对应样本后才估计声画时间差，正值表示视频更晚。缺任一路真实 SR 时不显示同步估计，硬件队列时间不能代替扬声器和屏幕的物理测量。

### 设备时钟校正

初始版本用设备位置加 [GetCurrentPadding](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudioclient-getcurrentpadding) 推算新数据的位置。混音器已从应用缓冲取走的帧仍可能排在实际播放头之前，旧算法会提前报告已听到音频。现在用初始化静音帧总量和每次成功提交的帧数确定流内序号。设备时钟赶过写入位置时才按当前位置与剩余缓冲重新对齐。用 [IAudioClock::GetPosition](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudioclock-getposition) 的 100 ns QPC 观测时间对齐本机单调时钟，等播放头实际越过对应帧才更新估计。播放内容、设备格式和播放速率均未变更。

本机一次静音测试的端点缓冲为 1056 对样本。已交付两组各 480 对静音后，第一对媒体样本序号为 2016。旧算法以位置 490 加当前缓冲 576 得到 1066，相差 950 对或约 19.8 ms。不同启动相位和设备的差值会变化。旧公式的偏差不能用固定常量修正。这个估计是音频设备时钟与视频提交时钟的差值，声画物理延迟仍需同源标记与独立采集设备验证。

### 起播与欠载

同一代已认证音频中，只有序号连续、RTP 时钟步长为 480、间隔不超过 250 ms 的包才参与传输延迟变化统计。按 100 包分窗以限制振荡器漂移。原有起播档位为 60、80、100 ms，存储上限为 250 ms。6 个连续 AAC 单元的首末到达时刻相差约 50 ms，因此累计变化不超过 50 ms 的链路沿用 60 ms，超过 50 ms 选 80 ms，超过 70 ms 选 100 ms。只有起播前及欠载后重建储备时可以上调。播放期间保持原采样率、样本顺序及帧数。新一代重置。没有提前观察到抖动时不能预知首次突发停顿。

### 可重放的计时记录

仅 QA 构建可在已有私有桌面测试进程的环境中设置 `HU_QA_AUDIO_TIMING=1` 和已有本地目录 `HU_QA_NATIVE_OUTPUT`。启动时只新建 `audio-0.csv` 至 `audio-7.csv` 内的空闲文件，并在退出时另写同编号的 `control-N.csv`。每个工作线程最多记录 16,384 个事件，诊断写盘线程每 32 个事件异步写一次。若磁盘停滞则保留完整前缀，音频回调不会等待写盘。A 记录已获准的音频输入，V 记录窗口已提交画面的时刻，R 记录设备读取。统计中没有媒体内容、绝对 NTP、地址、RTP 时间戳或账户信息。门开启前仅在认证通过的同一代 RTP 上累计到包间隔与传输时间变化范围，不向解码器交付内容。

```powershell
python -B qa/native/audio/timing.py --legacy path/to/baseline/audio-0.csv
python -B qa/native/audio/timing.py --adaptive path/to/candidate/audio-0.csv
python -B qa/native/audio/jitter.py --blocks 0 72 110 --gates 0 250 500
python -B -m unittest discover -s qa/native/audio -v
```

`--legacy` 逐次要求旧 60 ms 起播、欠载加 20 ms 到 100 ms 的模型与日志中的已提交样本、队列余量和欠载次数完全一致。60、80、100 ms 的重放只改变初始档位，使用同一批到包和设备读取时序。它无法代替物理声卡和网络测试。若仅有 CSV 表头，说明该实例未记录到音频，不能作为通过样本。

`--adaptive` 逐次核对当前接收队列和成功提交量，使用实际每次读取的样本数。D 表示在到包时补写，T 表示定时器到期补写。脚本另用上次写入后的余量减去本次写入前的余量，推算混音器实际取走的样本数，重建立即补满的反事实对照。发生空缓冲时无法还原未被设备取走的全部数据，需将 `zero_padding_events`、`underflows`、队列丢弃、异常和第一笔有效数据到达播放头的时间一并检查。不能仅看软件欠载数。

`control-N.csv` 使用握手期间已有连接的 [SIO_TCP_INFO](https://learn.microsoft.com/en-us/windows/win32/winsock/sio-tcp-info) 和 [TCP_INFO_v0](https://learn.microsoft.com/en-us/windows/win32/api/mstcpip/ns-mstcpip-tcp_info_v0) 查询至多 64 次当前 RTT 估算和最小值。没有额外发包，重复的估算不代表多个独立 RTT。实机多次握手峰值在 3.5–4.3 ms，同一连接仍发生 70 ms 以上音频到达间隔，故不依据这些估算或网卡类型自动加时。

### Windows 音频 QA 开关

当前原生开发版在满足条件的 Windows 端点上默认使用持续播放时的有界补写和 MMCSS Audio。QA 构建可分别用 `HU_QA_AUDIO_DEFER=0`、`HU_QA_AUDIO_MMCSS=0` 回到立即填满和普通线程类别，设为 `1` 则运行相应实测。正常构建忽略这些环境变量。预准备只在 QA 显式开启。

- `HU_QA_AUDIO_DEFER` 只在 [设备周期](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudioclient-getdeviceperiod) 为 10 ms、余量超过一个完整周期且实际多次观察到相同周期时生效。若正在播放的 PCM 暂时不够填满空闲区域，则等数据到达时立即补写，或由本地高精度定时器在最早观测相位后的 16.5 ms 唤醒。下一次混音已取走一周期时仍须有正余量。超时、余量异常、计时器不可用或节奏不稳定时走原有读取与欠载处理。记录实际等待上界、超时、余量见底和距预期第二次混音不足 1 ms 的事件。定时目标不保证等同操作系统实际唤醒时间。
- `HU_QA_AUDIO_MMCSS` 只在活跃音频工作线程使用 Windows [Audio 调度类别](https://learn.microsoft.com/en-us/windows/win32/api/avrt/nf-avrt-avsetmmthreadcharacteristicsw)，停用端点后由[同一线程注销](https://learn.microsoft.com/en-us/windows/win32/api/avrt/nf-avrt-avrevertmmthreadcharacteristics)。注册失败保持原调度。
- `HU_QA_AUDIO_PREPARE` 在连接准备时保留本地 DLL 和未初始化的 COM 对象。未取得授权前不构造解码器、不初始化或启动音频流。第一次获准输入仍按当时的默认设备重新选择。记录准备、解码器初始化、设备激活、共享流初始化及启动各阶段耗时。

### 2026-12-28 局域网与本机观测

本机静音测试把 28 个单元分两批，第一批 14 个消耗完后再延迟一个设备周期补写第二批 14 个，再持续停发。全部 13,440 对样本按顺序提交。真实端点触发两次等待，第一次补写成功，第二次按期记录欠载。独立目录 DLL 加载检查和 11 项音频测试通过。该测试不涉及远端时钟。

随后列出的八次 4K 实机记录使用第一版 QA 补写策略，尚未启用线程调度与预准备。每轮约 20 秒。时间取自已授权首包到播放头的推算值，声画差为有效 RTCP 关联样本的中位数。各轮网络和冷启动时延不同，不能比较均值后直接判定优劣。

| 批次 | 编码 | 起播档 ms | 首包到播放头 ms | 音画差 ms | 即时填满模型欠载 | 实测软件欠载 | 补写成功 | 空端点 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 39 | HEVC | 60 | 87.2 | −93.9 | 1 | 1 | 关闭 | 0 |
| 40 | H.264 | 60 | 88.3 | −56.4 | 1 | 1 | 关闭 | 0 |
| 41 | HEVC | 80 | 49.6 | −103.7 | 0 | 0 | 0 | 1 |
| 42 | H.264 | 60 | 90.1 | −57.5 | 1 | 1 | 3 | 0 |
| 43 | HEVC | 60 | 89.5 | −76.9 | 1 | 0 | 37 | 0 |
| 44 | H.264 | 80 | 152.8 | −100.6 | 0 | 0 | 0 | 0 |
| 45 | HEVC | 60 | 174.1 | −160.9 | 0 | 0 | 关闭 | 0 |
| 46 | H.264 | 80 | 155.3 | −102.8 | 0 | 0 | 关闭 | 0 |

第 40 轮开头约 2 秒和本机构造的 GPU 回读用例重合，排除出性能基线。第 41 轮起始多个包集中到达，累计音频量很快达到 80 ms。设备随后一次回调间隔达到 33.355 ms，空缓冲会影响其后播放头估计，不能计作连续性通过。第 42 轮三次补写后仍有一次欠载。第 43 轮 37 次全部补写成功，最长等待 12.874 ms。第 45 轮首包处理积压约 127 ms，仍需按阶段计时复查。尝试在队列未达到储备时设定固定起播时限，在 92 ms 以上的模拟停顿中引入额外欠载，已排除此方案。未把模拟结果视作实机通过。

### 设备调度复测

第二版补写使用最近五次事件覆盖的四个周期。混音器须逐次取走准确数量的样本，向当前事件投影的相位总跨度不超过 2 ms，按其中最早的预期时刻设置期限。回调短暂变慢再赶回时不会延长等候。2026-12-28 另做 47–54 共八次约 24 秒的 4K 实机测试，均开启补写和 MMCSS Audio，第 49–52 轮另开启预准备。

| 批次 | 起播档 ms | 首包到播放头 ms | 有效音画差中位 ms | 成功补写 | 立即填满模型欠载 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 47 | 80 | 158.9 | −148.0 | 0 | 0 |
| 48 | 80 | 134.6 | −86.6 | 0 | 0 |
| 49 | 60 | 97.1 | −88.2 | 41 | 1 |
| 50 | 80 | 122.5 | −68.7 | 0 | 0 |
| 51 | 60 | 96.9 | −82.1 | 41 | 1 |
| 52 | 60 | 102.8 | −52.0 | 34 | 2 |
| 53 | 60 | 97.7 | −83.3 | 43 | 1 |
| 54 | 80 | 96.1 | −108.6 | 0 | 0 |

共 17,367 个获准音频单元。159 次补写均成功，最长等待 15.858 ms，未发现设备空队列、软件欠载或等待越过 19 ms。逐次重放与实际提交完全吻合。八次首个写入位置相对立即填满模型的时间差均为 0，首个有效输出之后新增的无 PCM 输出时隙均为 0，补写未额外插入排队等待。物理端到端延时仍未测量。声卡共享流初始化 32.694–41.178 ms，预准备另需 7.926–9.679 ms，只减少了几毫秒的库加载及激活时间，未设为默认。第 47 轮仍出现接近 148 ms 的声画偏差，不能把短期连续性结果当作音画同步通过。

静音设备脚本增补了端点使用中重置、定时器待触发时关闭、超时缺包，以及实际打开端点后向统一故障处理注入 `AUDCLNT_E_DEVICE_INVALIDATED`，等冷却结束再获取默认设备。启用补写时通过 12 项和 DLL 搜索隔离检查，关闭补写和 MMCSS 后通过 11 项和隔离检查。故障注入没有更改任何真实端点，仍需物理拔线和系统默认设备切换验证。

## 复测与边界

```powershell
# 在工作副本的 QA 子进程环境中运行，专用补写测试需要 10 ms 共享端点
$env:HU_QA_AUDIO_DEFER = "1"
$env:HU_QA_AUDIO_MMCSS = "1"
python qa/native/audio/run.py --dll target/release/hu-avcodec-aac.dll --features qa
python qa/native/audio/run.py --dll target/release/hu-avcodec-aac.dll --features qa --no-default-features
```

脚本使用 Node 运行 v0.3.5 旧解码器，再启动隔离临时目录中的桌面测试。预期的无效 AAC 测试包会在旧库中打印 Invalid data。测试不播放外部媒体，打开真实音频设备时只使用静音输入和静音输出。2026-12-28 在本机的默认特性加 QA 构建中通过 6 项检查，包括 DLL 搜索范围、静音样本、坏帧恢复、增益、丢包填充、设备时钟、切代及旧回调拒绝。190 帧全部解码，2 个缺失帧以静音填补，87,840 对样本全部按 SILENT 提交，无欠载、设备错误或队列丢弃。随后以禁用默认特性的纯原生目标加 QA 重跑这 6 项，190 帧全部解码，87,360 对样本全部静音提交，计数同样无欠载、设备错误或队列丢弃。

同一静音帧逐帧解码，预热 256 次后取 4,096 次。计时包含各自解码器调用边界，不含设备和网络。Node 24.14.0 旧 WASM 的 P50/P95/P99 分别为 6.70/12.60/30.30 μs，MSVC 优化 DLL 经 Rust 测试程序的结果为 3.50/3.60/3.60 μs。静音帧无法代表复杂信号的解码开销或音质。测试时间戳为合成值，不能充当 Mac 实机音画同步结果。非静音监听、长时间运行、默认端点热切换、真实网络和 Mac 到设备的端到端延迟仍需独立验收。
