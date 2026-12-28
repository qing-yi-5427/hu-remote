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

`WindowsAudio::new(muted, volume)` 为每个会话创建独立工作线程。收到第一帧才加载解码器并打开默认渲染设备。回调 submit 只交付帧，不等待设备。队列容量 25 帧，超限丢弃最旧待处理帧并计数。断线 reset 或收到更新的代次会清空旧输入、重建解码器及 PCM 储备，停止并重置旧端点。设备丢失后下一次音频输入触发重试，最短间隔 500 ms。空闲 2 秒释放设备。会话最终退出时显式调用幂等的 `shutdown()`。即使回调仍持有引用，后续输入也会被拒绝，设备与诊断线程开始收尾。故障驱动拖延超过 150 ms 时记录超时并允许窗口退出。

硬件输出使用 [WASAPI 共享模式事件驱动](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudioclient-initialize)，48 kHz 立体声浮点，端点按需转换。音量只影响应用内 PCM。静音仍按播放速率消费数据，并提交 SILENT。实际显示后传入 `shown(generation, stamp, shown_at)`。[IAudioClock](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudioclock-getposition) 到达对应样本后才估计声画时间差，正值表示视频更晚。缺任一路真实 SR 时不显示同步估计，硬件队列时间不能代替扬声器和屏幕的物理测量。

### 设备时钟校正

初始版本用设备位置加 [GetCurrentPadding](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudioclient-getcurrentpadding) 推算新数据的位置。混音器已从应用缓冲取走的帧仍可能排在实际播放头之前，旧算法会提前报告已听到音频。现在用初始化静音帧总量和每次成功提交的帧数确定流内序号。设备时钟赶过写入位置时才按当前位置与剩余缓冲重新对齐。用 [IAudioClock::GetPosition](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudioclock-getposition) 的 100 ns QPC 观测时间对齐本机单调时钟，等播放头实际越过对应帧才更新估计。播放内容、设备格式和播放速率均未变更。

本机一次静音测试的端点缓冲为 1056 对样本。已交付两组各 480 对静音后，第一对媒体样本序号为 2016。旧算法以位置 490 加当前缓冲 576 得到 1066，相差 950 对或约 19.8 ms。不同启动相位和设备的差值会变化。旧公式的偏差不能用固定常量修正。这个估计是音频设备时钟与视频提交时钟的差值，声画物理延迟仍需同源标记与独立采集设备验证。

### 可重放的计时记录

仅 QA 构建可在已有私有桌面测试进程的环境中设置 `HU_QA_AUDIO_TIMING=1` 和已有本地目录 `HU_QA_NATIVE_OUTPUT`。启动时只新建 `audio-0.csv` 至 `audio-7.csv` 内的空闲文件。每个工作线程最多记录 16,384 个事件，诊断写盘线程每 32 个事件异步写一次。若磁盘停滞则保留完整前缀，音频回调不会等待写盘。A 记录已获准的音频输入，V 记录窗口已提交画面的时刻，R 记录设备读取。统计中没有媒体内容、绝对 NTP、地址、RTP 时间戳或账户信息。门开启前仅在认证通过的同一代 RTP 上累计到包间隔与传输时间变化范围，不向解码器交付内容。

```powershell
python -B qa/native/audio/timing.py --legacy path/to/audio-0.csv
```

`--legacy` 逐次要求旧 60 ms 起播、欠载加 20 ms 到 100 ms 的模型与日志中的已提交样本、队列余量和欠载次数完全一致。60、80、100 ms 的重放只改变初始档位，使用同一批到包和设备读取时序。它无法代替物理声卡和网络测试。若仅有 CSV 表头，说明该实例未记录到音频，不能作为通过样本。

## 复测与边界

```powershell
python qa/native/audio/run.py --dll target/release/hu-avcodec-aac.dll --features qa
python qa/native/audio/run.py --dll target/release/hu-avcodec-aac.dll --features qa --no-default-features
```

脚本使用 Node 运行 v0.3.5 旧解码器，再启动隔离临时目录中的桌面测试。预期的无效 AAC 测试包会在旧库中打印 Invalid data。测试不播放外部媒体，打开真实音频设备时只使用静音输入和静音输出。2026-12-28 在本机的默认特性加 QA 构建中通过 6 项检查，包括 DLL 搜索范围、静音样本、坏帧恢复、增益、丢包填充、设备时钟、切代及旧回调拒绝。190 帧全部解码，2 个缺失帧以静音填补，87,840 对样本全部按 SILENT 提交，无欠载、设备错误或队列丢弃。随后以禁用默认特性的纯原生目标加 QA 重跑这 6 项，190 帧全部解码，87,360 对样本全部静音提交，计数同样无欠载、设备错误或队列丢弃。

同一静音帧逐帧解码，预热 256 次后取 4,096 次。计时包含各自解码器调用边界，不含设备和网络。Node 24.14.0 旧 WASM 的 P50/P95/P99 分别为 6.70/12.60/30.30 μs，MSVC 优化 DLL 经 Rust 测试程序的结果为 3.50/3.60/3.60 μs。静音帧无法代表复杂信号的解码开销或音质。测试时间戳为合成值，不能充当 Mac 实机音画同步结果。非静音监听、长时间运行、默认端点热切换、真实网络和 Mac 到设备的端到端延迟仍需独立验收。
