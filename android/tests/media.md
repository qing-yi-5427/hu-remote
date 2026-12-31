# Android 旧版 WebView 离线媒体基准

当前发布版请使用[原生回环验收](LOOPBACK.md#原生版)。以下套件保留用于新旧实现对照。

该测试通过应用内 WebView 播放本地生成的 H.264 图案与静音 AAC-ELD 数据，运行实际的解码、分区调度、画面提交和音轨代码。测试页和码流只加入 debug 包。全链路传输另由 `HpLoopbackAndroidTest` 验证。

## 在仓库根目录运行

安装 Node.js 22.15 以上版本、Python 3.11 以上版本和带 libx264 的 FFmpeg。以下 PowerShell 命令假定 Android、Rust 及构建依赖已在本机准备好。

```powershell
node --test android/tests/media.test.mjs
python -B android/tests/media-fixtures.py --tablet
./android/build-relay.ps1 -Offline
./android/gradlew.bat --offline -p android -PhuNative=false :app:assembleDebug :app:assembleDebugAndroidTest
```

省略 `--tablet` 时只生成 1920×1080。带该参数时同时生成 2728×1818 和 3408×2272。测试码流存放在 `android/app/build/generated/mediaFixtures`，可随构建目录一起清理。

在已授权的测试设备上运行时，将 `$serial` 设为目标模拟器或平板的序列号。以下示例选择 3408×2272。

```powershell
adb -s $serial install -r android/app/build/outputs/apk/debug/app-debug.apk
adb -s $serial install -r android/app/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk
adb -s $serial shell 'am instrument -w -e huMedia true -e huSize 3408x2272 -e class top.qyvega.hu.ViewerAndroidTest#mediaThroughProductionWebView top.qyvega.hu.debug.test/androidx.test.runner.AndroidJUnitRunner'
adb -s $serial shell run-as top.qyvega.hu.debug cat files/benchmark.json
```

省略 `-e huSize 3408x2272` 默认测试 1080p。加入 `-e huWeb true` 可单独检验视频的 WebCodecs 回退路径。

## 临时模拟器上的高性能回环

按[回环测试说明](LOOPBACK.md)准备两个 debug APK 和 1080p 测试码流。仅使用开启飞行模式、关闭 Wi-Fi 的一次性模拟器。下面的命令使用 `$serial` 指定该模拟器，每次调用运行一轮。

```powershell
python -B android/tests/tablet.py --disposable-emulator $serial --media-only --media-cycles 1 --measure-udp --measure-surface --report android/.qa/steady.json
python -B android/tests/tablet.py --disposable-emulator $serial --media-only --media-cycles 1 --measure-udp --measure-surface --media-pause-ms 4500 --require-reoffer --report android/.qa/recovery.json
```

`--measure-udp` 在每次 instrumentation 调用前后只读模拟器 `/proc/net/snmp` 的 `Udp: RcvbufErrors`。报告根部的 `vmUdpRcvbufErrorsDelta` 是整台虚拟机在这次调用期间的计数增量，包含其他进程的 UDP 活动。一次调用若包含多轮，只有一个总量，不能拆分到某一轮、音频或视频。需要逐轮对照时，分别执行 `--media-cycles 1`。没有读取权限、列缺失、计数倒退或读取失败时省略该字段。有效的零值会保留。仅测量时不影响通过条件。启用[连续性验收](LOOPBACK.md#可选性能验收)后，缺少该值或增量不为零均判定失败。应用的拒收数需要另行检查。

长暂停测试在第 180 帧后停止发送音视频，继续处理反馈。新协商可以提前结束暂停。`--require-reoffer` 与至少 3000 ms 的暂停一起使用时，要求夹具实际暂停至少 3000 ms，且首个新协商在暂停至少 3000 ms 后到达并打断暂停。此项证据记录为 `reofferedAfter3sPause`。随后还需在新代测满 5 秒，并通过原有进展和零拒收检查。过早重启后即使有稳定窗口，也不能通过长暂停测试。仅凭时序无法确认客户端内部触发恢复的具体原因。

`--measure-surface` 会在同一采样窗口读取系统的 SurfaceFlinger 时间戳。直出视频选择 SurfaceView 的 BLAST 子图层，TextureView 只能观察主窗口，可能包含工具栏或其他界面刷新。只统计该窗口内唯一的呈现时间戳。请检查 `android.surface.valid`、首尾覆盖和统计时长。有重名图层、历史空档或样本覆盖不足时会给出无效原因，不用提交率填补。使用该选项会额外查询系统，进行对照时各组应保持一致。

每轮的 `assemblyStalls` 为组帧中断次数，`maxRejected` 保留会话内观察到的拒收峰值。发送端的音频和视频最长间隔不跨换流计算。旧流和新流的画面提交、解码和显示计数分别重新开始，跨代时重新选择五秒采样窗口。

### 定位长帧

默认回环通过说明音视频持续推进。需要逐轮验收帧率和长帧时，可设置 `--min-commit-hz`、`--min-surface-hz` 和 `--max-surface-over50ms`。后两项需要 `--measure-surface`。先看同一轮里的下列指标。

| 环节 | 记录和判断方法 |
| --- | --- |
| 主机模拟发送 | `fixture.peakFrameSendGapUs` 统计相邻完整视频帧发送完成的最大间隔。 |
| 调试转发 | `android.tunnelVideo` 统计整轮，含静默和重新协商。`android.sampleTunnelVideo` 只统计稳定窗口内的连续视频包。`gapsGe25ms`、`gapsGt50ms`、`peakGapUs` 分别记录 ≥25 毫秒、>50 毫秒的间隔数和最大间隔。计时点在 Android 读完每个测试包之后，包含 ADB、线程调度和上一包的 UDP 发送耗时。同一帧可以有多个包。 |
| UDP 读包 | 首次请求 `media-stats` 后，`audioReceiveGaps`、`videoReceiveGaps` 统计来自已连接设备、非空且尚未校验的相邻数据报读取间隔。带 `Blocked` 后缀的次数是其中等待过本机队列空间的子集。 |
| 查看器 | 调试包用 `audioDeliveryGaps`、`videoDeliveryGaps` 统计已到达查看器的本机媒体包间隔，用 `submitGaps` 统计向视频解码器提交画面的间隔。 |
| 中继 | `videoQueuePeakBytes`、`audioQueuePeakBytes` 是各队列已观察到的高水位，含长度头，不含处理中的块。`peakBatchUs` 与 `peakBatchChannel`、`peakBatchAccepted`、`peakBatchFeedUs`、`peakBatchFlushUs` 指向同一轮最慢的处理。全局 `peakFlushUs` 可能来自其他轮。 |
| 播放 | 联读 `commitsHz`、`updatesHz`、`surface.fps`、`surface.p99Ms` 与 `surface.over50ms`。提交、解码器回调和系统图层呈现是不同阶段。图层时间戳无法证明内容每帧都变了。音频另外检查欠载、丢样和补偿。 |

读取 SurfaceFlinger 图层时，初次查询保留完整超时，窗口内按刷新周期限制单次查询等待。轮询超时后丢弃不完整输出，立即重读一次。只有新旧快照有交集且整个采样窗口覆盖合格，结果才有效。成功恢复时 `pollTimeouts` 记录重读次数。再次超时或历史断档均不使用这一轮。

新增的 `Gaps` 计数只包含严格大于 50 ms 的间隔。`Delta` 为两次采样的计数差，`GapPeakUs` 为累计峰值，单位为微秒。缺少某一阶段表示没有测量。新连接不沿用旧连接的最后到达时间。统计中不保存地址、包内容或绝对时钟。

排查时先看长间隔出现在哪一段。若音频和视频在读包处同时出现空档，先核对主机发送、传输、接收线程调度及队列等待。若仅查看器有空档，再看中继送出和 WebView 的排队。若只有画面提交不连续，先查缺片、组帧和追帧。静态桌面也会减少画面更新，因此应使用连续变化的负载。各段计数可能指向同一次停顿，不相加，也不能单凭一个峰值判定故障来源。

对照时固定 APK 架构、分辨率、分区数、输入和采样参数，交替运行旧版与候选版。记录预热和冷启动情况。不同窗口的百分位数分别报告，不对多个 P99 求平均。比较总帧率时用各轮间隔数之和除以采样时间之和。出现拒收、重协商、采样失效时保留失败记录。

## 高性能 H.264 编号负载

需要核对高性能回环中实际观察到的内容变化时，按[手动回环步骤](LOOPBACK.md)准备调试包和测试环境，改用下面的命令生成素材并启动模拟端。仅支持 1920×1080 单分区。生成器的 `--numbered` 只写入 `media-numbered.bin`，与 `--tablet` 互斥。省略 `--numbered` 时使用原有负载。

```powershell
python -B android/tests/media-fixtures.py --numbered
python -B android/tests/hp_fixture.py --numbered --stripes 1 --once --report android/.qa/hp-numbered.json
```

视频以 60 Hz 发送，每 64 帧一个关键帧。画面中央两排黑白方格互补，7 位编号从 0 到 127 循环，按视频帧序号递增。发送端重新协商后从 0 开始。选取同一次协商内的连续录屏，等标记出现再开始，在退出前结束。保持图像宽度铺满、垂直居中，录屏可用 480×320。下方共用分析器需要录屏高度至少为宽度的 5/8，不能直接传入 16:9 裸画面。

```powershell
python -B android/tests/motion_markers.py android/.qa/hp-numbered.mp4 --motion-fps 60
python -B -m unittest discover -b -s android/tests -p test_hp_numbered.py
```

这里按下节的口径统计内容变化、重复和未观察到的编号。发送停顿、解码显示和录屏漏采均可能影响结果。高性能模拟端没有逐帧发送时间日志，不使用标准桌面的 `--timing`。

### 控制高性能视频的到达间隔

仅在无个人数据、开启飞行模式且关闭 Wi-Fi 的一次性模拟器中使用 `hp_pacer.c`。它替代调试包的转发助手，允许在不带测试代码的预览包里测量。模拟器、录屏和测试端只使用合成数据。先生成上面的编号素材，启动同一个 `hp_fixture.py`，建议在命令中加 `--seconds 90`。预先在客户端填好 `127.0.0.1:15910`、`fixture` 和 `fixture-pass`，选择高性能虚拟屏，暂不连接。

以下示例针对 Windows、x86_64 模拟器和 NDK。令 `$serial` 为目标模拟器编号，`$ndk` 为本机 NDK 目录。目标端口和文件名须空闲。若任一步失败请中止，尤其不要覆盖其他测试的转发规则。

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if ($serial -notmatch '^emulator-\d+$' -or
    (adb -s $serial shell getprop ro.kernel.qemu) -ne '1' -or
    (adb -s $serial shell cmd connectivity airplane-mode) -ne 'enabled' -or
    (adb -s $serial shell settings get global wifi_on) -ne '0') { throw '请确认离线模拟器' }
& "$ndk/toolchains/llvm/prebuilt/windows-x86_64/bin/clang.exe" --target=x86_64-linux-android30 -O2 -Wall -Wextra -Werror android/tests/hp_pacer.c -o android/.qa/hp_pacer
adb -s $serial push android/.qa/hp_pacer /data/local/tmp/hu-hp-pacer
adb -s $serial shell chmod 700 /data/local/tmp/hu-hp-pacer
adb -s $serial reverse --no-rebind tcp:15910 tcp:15910
adb -s $serial reverse --no-rebind tcp:15911 tcp:15911
adb -s $serial shell /data/local/tmp/hu-hp-pacer 1 | Tee-Object android/.qa/hp-clock.log
```

末尾数字选取时序。默认匀速发送 60 Hz 视频和 100 Hz 静音音频。可在模式数字后加 `--fractional`，将音视频的标称周期乘以 1001/1000，使约 59.94 Hz 的视频与 60 Hz 屏幕在约 16.7 秒内遍历不同相位，建议录制至少 20 秒。同组客户端应使用同一模式和相同时间基准。RTCP 反馈立即转发。

| 模式 | 转发方式 |
| --- | --- |
| 0 | 匀速，检查正常播放 |
| 1 | 每三帧的第二帧视频推迟 13.5 ms |
| 2 | 每 50 ms 一次发送三帧视频 |
| 3 | 从第 4 秒起每隔 5 秒暂缓视频 100 ms 后补发，音频继续 |
| 4 | 同模式 3，音视频一起暂缓和补发 |
| 5 | 从第 3 秒起每隔 2 秒暂缓音视频，依次循环 80、100、120 ms 后补发 |
| 6 | 按指定视频帧序号和总间隔模拟不规则的音视频停顿 |

模式 6 的参数为以逗号分隔的 `帧序号:间隔毫秒`。每个序号指向停顿前最后一个按时发送的视频帧，从 0 开始。其后的音视频包会等到指定间隔结束后一起释放。可指定 1–32 段，按时间排序，互不重叠，每段 50–250 ms，最迟在 120 秒时结束。`--fractional` 只改变基础帧周期，不改变指定的毫秒数。

以下两组参数取自小米平板 4K 会话前六次和后六次视频交付停顿，分开回放。每组把首个停顿平移到约第 3 秒，保留组内间距，起点取最近的视频帧，时长四舍五入到毫秒。每次选一条替换上面的转发命令，建议录制 54 秒和 61 秒。模拟的是到包节奏，编号素材仍为 1080p，不包含真实 Wi-Fi 传输和 4K 解码成本。

```powershell
adb -s $serial shell /data/local/tmp/hu-hp-pacer 6 --fractional '180:118,600:116,1441:110,1741:103,2581:116,3001:107' | Tee-Object android/.qa/hp-clock.log
adb -s $serial shell /data/local/tmp/hu-hp-pacer 6 --fractional '180:106,720:116,1501:92,1921:119,2221:107,3422:102' | Tee-Object android/.qa/hp-clock.log
```

看到 `ready` 后在 15 秒内连接，等画面稳定并全屏显示。用另一终端设置相同的 `$serial`，只录制这段合成画面，完成后断开客户端。

```powershell
adb -s $serial shell screenrecord --size 480x320 --time-limit 14 /data/local/tmp/hu-hp.mp4
adb -s $serial pull /data/local/tmp/hu-hp.mp4 android/.qa/hp-numbered.mp4
```

进程须返回成功，模拟端确认已加密、单分区、编号有效且无重新协商。仅保留同一轮的 `M` 记录，不能将多个会话拼接。完成后清除此轮添加的两个转发和临时文件。

```powershell
$log = Get-Content android/.qa/hp-clock.log
if ($log[-1] -notmatch '^complete 0 ') { throw '转发未完整结束' }
$log | Where-Object { $_ -like 'M *' } | Set-Content android/.qa/hp.arrived -Encoding ascii
python -B android/tests/motion_markers.py android/.qa/hp-numbered.mp4 --arrivals android/.qa/hp.arrived
adb -s $serial reverse --remove tcp:15910
adb -s $serial reverse --remove tcp:15911
adb -s $serial shell rm -f /data/local/tmp/hu-hp-pacer /data/local/tmp/hu-hp.mp4
```

每行 `M 帧序号 时间戳 0` 记录模拟器发完该帧最后一个 UDP 包时的 `CLOCK_BOOTTIME` 纳秒值。分析器与同台模拟器的录屏 V2 时间轨匹配，`arrivals` 只统计首次观察到新编号的时间差，首帧和重复帧不计入延迟样本。顶层 `over50ms` 统计可见内容变化间隔，和单帧延迟超过 50 ms 的次数含义不同。转发器预填的 150 ms、主机网络传输、Mac 捕获、键鼠输入和面板扫描均不在测量范围内。若录屏漏采，也可能出现缺号。

针对停流模式，`arrivals.resumes` 列出两个已确认发生变化的编号之间，每个超过 90 ms 的送包间隔。没有匹配项时省略该字段。超过 90 ms 可区别于三帧成组的约 50 ms 间隔。首帧可能在录制前已停留一段时间，故不作为起点。

- `sourceGapMs` 为停流前后两帧最后一个 UDP 包的转发间隔。`visibleGapMs` 是停流前后两个可见编号首次观察的间隔，重复帧不会重置起点。若一个可见间隔里包含多次停流，它们共享同一个可见间隔，不能加总。
- `afterResumeMs` 从恢复转发第一帧的最后一个包起算，直到首次观察到这帧或更新的编号。`skippedBefore` 和 `skippedAfter` 分别统计停流前后未观察到的编号数。前一帧缓存越久，测到的可见停顿可能越短，不能直接据此判断补发速度。

`arrivals.recovery` 与 `resumes` 一一对应，从恢复送包起最多观察 500 ms。如果先到下一次停流的前一帧或录制结束，就在此截断。未观察到的指标返回 `null`，汇总时同时报告有效数和总数。一次暂缓 80 ms 也可能产生超过 90 ms 的包间隔，其中包含帧本身的周期。

- `firstMs` 为窗口内首次观察到恢复后新编号的时间。`behindAt100Ms` 取第 100 ms 时可见编号距最新已转发编号的帧数。`meanBehind2to8` 对恢复后的第 2 到第 8 个新画面求平均。
- `within3Ms` 取连续两个新画面都落后不超过 3 帧时，第一个画面的时间。`within2Ms` 的阈值为 2 帧。两者测量积压消退速度，不能据此推算端到端输入延迟。

## 标准桌面编号负载

要测录屏中实际可辨认的内容变化，按[标准会话的准备步骤](LOOPBACK.md#标准会话和-ssh)使用离线模拟端。启动时选定 30、59 或 60 Hz，切换负载需重新启动模拟端。省略 `--motion-numbered` 保留原来的变色矩形。

```powershell
python -B android/tests/mac_fixture.py --motion-fps 60 --motion-numbered --report android/.qa/numbered-sender.json
```

模拟端在 960×600 桌面中央每次发送一个 256×192 RAW 矩形，明文更新仍为 196624 字节。上方横带以 7 位编码计划发送时隙的编号，按 0 至 127 循环。下方横带逐位取反，两端有固定校验位。若发送受阻，模拟端会跳过过期时隙。对照发送报告中同一时段的 `motionSlots`、`motionSent` 和 `motionSeconds` 增量。

仅录制合成桌面。等编号出现后开始，在退出会话前停止。保持横屏、桌面宽度铺满且垂直居中，避免缩放、裁切和浮层遮挡。可用 480×320 的单视频轨 MP4。对照时保持录屏分辨率、码率、时长和刷新率一致。录屏本身会增加负载。

分析器用本地 `ffprobe` 和 `ffmpeg` 读取指定文件，向标准输出写一份 JSON。将示例文件名换成已保存的录屏，帧率参数与模拟端一致。

```powershell
python -B android/tests/motion_markers.py android/.qa/numbered.mp4 --motion-fps 60
python -B -m unittest discover -b -s android/tests -p test_motion_markers.py
```

- `encoded` 为录屏帧数。相邻编号变化一次计一个 `steps`，相同计一个 `repeat`。跨过 127 的次数记为 `wraps`。首帧只作基准。用 `steps` 除以首末帧显示时间戳跨度得到 `measuredHz`，多轮按总变化次数除以总时长汇总。
- `missing` 为相邻编号之间未观察到的时隙数，`expectedHz` 按编号累计前进量估算时隙速率。发送端跳过时隙、客户端未显示某次更新或录屏漏采都会造成缺号。仅凭录像无法区分原因，也无法证明物理屏幕显示了每次更新。
- `minChanges1s` 是完整的滑动一秒内最少观察到的内容更新次数，区间左开右闭。重复画面不计，录屏不足一秒时为空。长时间平均帧率接近时，用它检查是否有连续卡顿。只有在持续变化的编号负载下才适合横向比较。
- `over50ms`、`maxMs` 统计内容变化间隔，`captureOver50ms`、`maxCaptureMs` 统计录屏相邻帧间隔，均按严格超过 50 ms 计数。`trailingHoldMs` 记录末次变化后到录像结束前最后一帧的停留时间。
- 校验位或上下互补不符时，以 `invalid` 报告无法辨识的帧数。时间戳缺失或不递增、解码帧数不符、编号跳幅或采集间隔达到半个编号周期等情况均返回 `valid=false` 和非零退出码。不要用无效样本计算帧率。

### 发送到首次观察的时间

可选用 59 Hz 负载配合 60 Hz 录屏，让发送和采集的相位在测试中变化。启动模拟端时指定一个新文件，断开后写出本轮实际发送记录，最多 7200 条。

```powershell
python -B android/tests/mac_fixture.py --once --motion-fps 59 --motion-numbered --motion-timing android/.qa/source.json
```

用同一轮的发送对象与三次校时结果组成一个本地 JSON 数组 `[source, probes]`，时间均以纳秒计。

- `source` 是上述文件中的整个对象。`fps` 是发送频率，`startNs` 是主机起始时间，`tape` 每行是 `[未回绕的时隙号, 发送前时间, 发送后时间]`。
- `probes` 依次包含录屏前、中、后三条 `[主机与模拟器的时钟差, 模拟器采样时间, 往返耗时]`。时钟差按主机 `time.perf_counter_ns()` 往返中点减模拟器 `CLOCK_BOOTTIME` 计算。

每个校时点通过同一条 `adb shell -T` 管道往返 23 次。模拟器内的小程序每读到一个字节就调用 `clock_gettime(CLOCK_BOOTTIME, &ts)`，把 `ts.tv_sec * 1000000000LL + ts.tv_nsec` 作为十进制整数单独写一行并立即刷新。主机分别在写入并刷新前、读完整行后记录时间。取往返最快的 5 次，将时钟差中位数、模拟器采样时间平均值和这 5 次中最大的往返耗时写成该点的三元组，各项取整。首尾采样紧邻录屏开始和结束，中间采样在录屏时长的一半处并行执行。写报告和拉取视频均放到末次校时之后。直接用文件修改时间倒推发送时刻会把发送阻塞和写盘耗时混入结果。

```powershell
python -B android/tests/motion_markers.py android/.qa/numbered.mp4 --motion-fps 59 --timing android/.qa/cal.json
```

分析器核对 Android `screenrecord` 的 V2 时间轨（`0:2`）与视频帧数、顺序和相对 PTS，按前中、中后两段线性插值校时。要求 PTS 最大偏差小于 1 ms，探针往返均小于 4 ms，首尾时钟差变化小于 2.5 ms，中点偏离首尾连线小于 1.5 ms。每帧须能唯一匹配此前不足 1 秒内的同号发送，跨 127 时继续核对完整时隙号。任一核对失败或没有编号变化则整轮无效。

`timing.changes` 只统计首帧之后每次编号变化的首次观察，排除重复帧。`timing.medianMs`、`timing.p95Ms` 与 `timing.over50ms` 分别为从实际发送前到录屏观察的中位数、P95 与严格超过 50 ms 的次数。顶层 `over50ms` 仍统计内容变化间隔。录屏采集与校时都会引入误差，结果仅用于同条件比较，无法据此推算物理屏幕或输入延迟。

### 核对方向键到画面更新

在专用断网模拟器中用下面的负载代替连续帧编号。画面中央的两个色带按前述方式编码，数值改为本次会话累计按下次数对 128 取余。模拟端收到按键后，等到下一次正常更新才绘制新值，保持原有发帧节奏。报告只需计数和相对时间，无需保存按键内容。

```powershell
python -B android/tests/mac_fixture.py --once --motion-fps 60 --motion-key-echo --report android/.qa/key-echo.json
```

- 仅选用合成桌面。等连接稳定，核对 `authenticated`、`encrypted`、`motionKeyEcho` 为真且按下计数为零。开始录屏后再发送方向键。用已经打开的 ADB shell 逐次执行 `cmd input keyboard keyevent KEYCODE_DPAD_LEFT`，每次间隔约 400 至 500 ms，单轮少于 128 次。
- 以宿主机把指令交给现有 ADB 通道前的时间为起点。用上一节的三次校时换算录屏时间，按 `read_number` 识别编号，逐次取新编号在 `capture_times` 时间轴中首次出现的时刻。录屏须从 0 开始，逐次递增，无漏号。检查按下、释放与回显次数一致，结束时没有按住的按键。
- 结果包含命令下发、模拟输入、协议往返、等待下一次桌面更新和录屏采样。无法据此推算实体键盘或真实 Wi-Fi 的延迟。这里的内容变化间隔取决于按键频率，不能与连续编号视频的卡顿次数相比。不要传入 `--motion-timing` 或使用按计划时隙对齐的分析。

## 单独检查视频回执

Gradle 单测覆盖回执顺序、批量上限、并发和页面重载隔离。Node 媒体测试另覆盖旧版回执、跨端交错到达的跳帧通知和实际提交确认。

```powershell
./android/gradlew.bat --offline -p android -PhuNative=false :app:testDebugUnitTest --tests 'top.qyvega.hu.media.*'
node --test android/tests/media.test.mjs
```

第一条回执立即排入界面线程，处理时每批最多传 8 条，屏幕回调采样保持独立。在同一分辨率和分区数下，按 `renderer` 分组比较提交率、提交 P95、屏幕回调间隔、系统实际呈现和音频欠载。首播、换流和持续播放分开记录。

## 解读追帧与拒收

单路 H.264 在已有完整画面、积压达到 5 帧且最早一帧已等待至少 80 毫秒时才开始常规追帧。积压 5 到 7 帧时跳过一帧显示，8 到 11 帧时跳过两帧。积压达到 12 帧或 200 毫秒时保留直接追到最新完整画面的路径。极端积压的紧急保护保持原样。每个压缩帧仍进入解码器，`referenceOnly` 统计保留参考关系但不再显示的帧。四分区画面只有在替代画面完整时才允许丢弃过期显示工作。

另有一种积压发生在解码之后。同批原生回调内，当前画面从提交解码算起已等待至少 100 ms，紧跟的确认又代表同一会话更新的完整画面时，Android 可仅放弃当前旧帧的显示。只在单分区、布局与可见性已确认、未压满三条提交且没有其他等待画面的情况下启用。按展开的画面序号比较，不能拿解码顺序判新旧。遇到格式变化、布局、遗漏、控制回执或批次结束即停止前瞻。旧帧只回收一次，最后一帧仍需真实呈现回执。`supersededOutputs` 也包含常规追帧清退的画面，不能独立证明这条路径触发。

接收线程在 WebSocket 写入受阻时继续暂存两个通道的数据。队列容量固定，满后等待可用空间，不覆盖旧包。持续过载仍可能耗尽系统的套接字缓冲区。用下面的测试检查停读恢复和直接取消两条路径。

```powershell
cargo test --release --locked --offline --manifest-path android/relay/Cargo.toml --features legacy media::schedule_tests
```

应用里的「媒体拒收」取自高性能会话报告的接收校验失败计数。原生批次只在附有有效载荷时更新这个值，尾部全被拒收时可能滞后。完整回环测试另外轮询本机中继并记录 `maxRejected`，同时校验反馈、重协商和组帧停顿。真机排查时建议一起记录输出回调、提交和 SurfaceFlinger 的呈现间隔，按相同刷新率和窗口时长对照。

回环报告中的 `audioRejected`、`videoRejected` 分别统计接收端拒收，合计为 `rejected`。`rejectedOtherPort` 是拒收时来源端口与当前协商端口不同的子集，不能重复计入总数，也不能据此判断拒收原因。地址和端口不写入报告。`configurations`、`relayCommits` 统计媒体配置及确认次数。带 `Delta` 后缀的计数是同一采样窗口内的差分。`videoBatchesDelta` 和 `singleVideoBatchesDelta` 分别统计发往 WebView 的视频消息数及其中单包消息数。应用、反向反馈和系统 UDP 缓冲区的三个错误计数要分开判断。

模拟端的 `rejectedAudioFeedback` 和 `rejectedVideoFeedback` 按到达通道区分被拒绝的反馈。若新协商已完成但新流的音视频包都还未发出，该时段的反馈拒收还会计入 `rejectedBeforeRestartMedia`。它是 `rejectedFeedback` 的子集，只能说明发生时间。此时仍保留原始失败判定，不重试未通过验证的反馈包。停流恢复时客户端停止为旧流发送反馈，新流激活时仍能立即确认已缓存的首帧。正常调整分辨率继续使用当前流，直到交接完成。

### 定位周期性停顿

在测试会话中显式请求 `POST media-stats?kernel=1` 后，Android 和 Linux 本机中继尝试为当前会话读取 UDP 内核软件接收时间。默认不请求，结束会话后失效。只记录间隔和计数，不保存载荷。读取统计有延迟，应使用采样时间减去 `relayAgeMs` 后再算同一窗口内的增量。

以下无线链路实测仅供项目实验室使用。`hp_link.py` 只接受已授权并通过机型和无线 ADB 地址核对的项目测试机。`link_wifi_trial.py` 还需要另行安装与目标包同签名的 `LinkWifiCheck` 测试组件。`mac_timing.py` 需要单独的 Mac 测试授权和未公开的 SSH 适配器。日常连接和已有报告的离线分析均不依赖这些组件。

- 音频与视频分开统计。`ReceiveGaps` 统计应用相邻取包超过 50 ms，`ReceiveGapsTimed` 只算能取得有效内核间隔的部分，`ReceiveGapsAtKernel` 还要求对应的内核到包间隔超过 50 ms。`KernelUnavailable` 或 `KernelInvalid` 增加时，缺少时间戳的部分不能归因。内核时间戳也不等于无线电收到帧的时间。
- `link_wifi_trial.py --isolated` 在独立前台诊断包里运行，省略 `--isolated` 时目标为预览包。用当前 `hp_link.c` 编译的测试探针在有线电脑和已授权的设备间测量。A 为不请求低延迟，B 为持有请求，`--order abba` 与 `--order baab` 可互换。`--load` 增加模拟画面流量，`--duplex` 额外发送反向探测包。上行从电脑用户态读取，电脑调度可能影响结果。持有请求不保证无线芯片已切换工作模式。
- 双向测试各自记录每个发送调用前后的时间。`duplex_timing` 用调用前和对端读取后的时刻约束时钟偏移。两个偏移边界上都要重叠至少一半较短间隔。全程配对包含切换期，分段统计会裁去段首尾各 1 秒。旧格式只有发送返回时刻，`legacy-send-return-estimate` 只是估计。不要混用新旧两端。
- 双向采样结束后，在设备支持时保留低延迟激活状态和相邻 `scan_time_ms` 增量。可选的 `radio[].scanByTypeMs` 按类别汇总各无线电的扫描增量（`roam`、`background`、`nan`、`pno`、`hotspot2`），缺失或回退的类别省略，不与总量相加。用 `link_correlation.compare_scans(report)` 对照相对时间。按 `uncertaintyMs` 排除时钟误差会改变归属的恢复点。统计中 `complete` 只计同一连续观测窗口内有完整覆盖且无歧义的区间，`allRecoveries` 含边缘区间内可确定的恢复点，`wholeGaps` 还要求停顿起止都在同一区间。计数器缺失或回退记为未知。采样粒度约 3 秒，不能据此得出扫描的发起者、精确时间或具体因果关系。
- 仅在已获授权的 Mac 测试中另采集 `mac_timing.py` 数据。用 `link_correlation.analyze` 离线比较两路独立探测包在同一设备上的间隔和补发时刻。Mac 接口计数包含所有流量，无法证明某个视频包的具体发送时刻。两路发送正常而接收一起延后时，应优先排查共同的无线链路、设备无线模块和驱动。

### 在同一台平板上比较两款客户端

先生成相同的合成素材。在已配对的平板与同一局域网内的有线 Windows 电脑上测试。把命令中的两个变量设为本机有线网卡 IPv4 和已授权平板的无线 ADB 序列号。

```powershell
python -B android/tests/media-fixtures.py --uhd
python -B android/tests/hp_lan.py --allow-lan --pc $ethernetIPv4 --tablet $serial --size 3840x2160 --seconds 90 --report android/.qa/hu-lan.json
```

- 看到 `ready` 后 60 秒内，用独立的临时连接访问有线电脑的 TCP 15910。测试账号为 `fixture`，密码为 `fixture-pass`。选择高性能虚拟屏和 H.264。在客户端支持时选仅观看，关闭剪贴板、记住密码及自动重连。严禁填写真实账号。测试结束后删除临时配置及对应的测试主机记录。服务每次生成新的临时身份，重新测试时留意客户端对旧身份的校验。
- 对直接请求虚拟屏的客户端（实测 Mirra 0.24），在同一命令中增加 `--preselected` 并换一个报告文件名。这个选项只改变会话初始化的消息顺序和能力协商。两种路径都会验证模拟账号并完成加密确认。视频、音频和发包调度相同。
- 服务只接收选定平板的一次连接，忽略键鼠和剪贴板消息。若客户端重新发起媒体协商，本轮会标为失败，单独记录。音频和视频端口的首个空 UDP 包用于建立返回路径，单独统计。服务端 `rejectedFeedback` 表示回执验证未通过，应用内「会话诊断 → 媒体拒收」才是客户端计数。
- 使用 `dumpsys SurfaceFlinger --list` 确定本次活动的视频 SurfaceView 图层，运行 `python -B android/tests/surface_rate.py $serial $layer --seconds 60 --long-gaps`，其中 `$layer` 为精确图层名。长帧时间从本次首个呈现时间戳起算，间距取相邻长帧起点之差。取稳定播放段，与有线电脑发帧间隔、独立网络探测和系统无线电统计对照。检查时间戳历史连续、有效时长、系统刷新率及低延迟锁实际生效情况。单独记录超过 50 和 90 毫秒的间隔。无线电开销是累计值，每个采样窗口可能包含多次活动，不能直接等同于停顿时长或指认某个应用。

### 直出画面的提交节奏

Android 14 以上的单分区 H.264 直出在首帧确认可见后启用 `SurfacePacer`。输入接近屏幕刷新率时，用最近的提交时间估算下一张画面的到达时刻，按偏差的八分之一修正。通过 MediaCodec 的呈现时间戳给系统一个提前量，目标为预计输入时间后 10 ms，解码已用的时间会扣除。首帧、跳帧过大、积压和刷新率切换时不用这个预测。短时间连续到达的画面会参考显示刷新时刻，避免同一刷新只看到最后一帧。短时成组的判断依据是压缩帧进入解码器的时间。仅解码回调集中到达时不用较深的等待队列。

- 在约 60 Hz 的平稳视频里，缓冲区实际交给系统的时间也会影响能否看见连续两帧。按解码输入到提交的耗时估算下一帧就绪时间。估计值距刷新点不足 4 ms 时，可将过早的放行安排在这个刷新点后约 3 ms，避免相邻两帧挤在同一次刷新里。若估计值小幅回摆，保留先前的显示顺序。目标时刻已过就不再为这个目标等待。缺少最近的刷新样本、较高刷新率、成组输入或输入不连续时不采用这一策略。
- 单帧和分组分别限制压缩输入、提交命令到放行的等待。平稳帧从输入算最多 22 ms，从提交命令算最多 12 ms，取较早的截止时间。解码耗时已计入前者。新突发只能提前原定的唤醒，不能延长等待。第三个待确认提交到来时先放行最早的一帧。计时器和刷新通知都在同一解码线程上处理，若线程被系统暂停，实际间隔仍可能超过预算。
- 高刷新率屏幕按当前显示周期缩短下一次放行目标。切换刷新率时保留已经提交的画面，撤销旧定时任务，按新的显示周期重新判断。分区合成、首帧、换屏遮蔽和暂停状态不排入这条队列。暂停会清空原有计时，按序确认并保留最新画面。
- 单分区 SurfaceView 遇到 80 ms 至不足 200 ms 的提交空档，且恢复后的三帧在不足 23 ms 内集中提交时，在 120 ms 内暂时取消额外的匀帧等待。单独一次晚到不会触发。画面位置稳定且已有回执时，Android 还可在 30 ms 内的连续补帧中让部分未显示的中间帧仅作解码参考。客户端保留首尾画面和真实回执，输入或画面布局变化会终止这组回收。
- `referenceOnly` 保留作参考的总帧数。`burstReferenceOnly` 只统计在同一采样窗口内实际收到回执的这类补帧。Android 自动画质从压力判断中剔除后者，仍会考虑普通追帧、积压和丢包。两者都不会被计为媒体拒收。
- 基准报告里的 `submitToCommitP95Ms` 包含应用内排队，`surface` 是系统图层呈现，`arrivals` 用录屏核对内容。三者不能相加。

## 独立检查音频时钟

使用 Kotlin/JVM 和 JDK 17 即可运行，不需要 Android 设备。以下命令只编译生产用的 PCM 时钟与测试文件。

```powershell
$jar = Join-Path ([IO.Path]::GetTempPath()) ("hu-pcm-" + [guid]::NewGuid() + ".jar")
try {
    kotlinc android/app/src/main/java/top/qyvega/hu/media/PcmClock.kt android/tests/media-clock.kt -include-runtime -d $jar
    if ($LASTEXITCODE -ne 0) { throw "Kotlin compile failed" }
    java -jar $jar
    if ($LASTEXITCODE -ne 0) { throw "PCM check failed" }
} finally {
    if (Test-Path -LiteralPath $jar) { Remove-Item -LiteralPath $jar }
}
```

测试检查首播时 170 毫秒突发队列是否只保留最新的 100 毫秒、短暂抖动时是否原样返回 PCM、换流后是否清空前一段数据。模拟 170 秒播放并两次增加 110 毫秒积压，检查队列回落耗时和总输出采样数。

另一组模拟让音轨每毫秒消耗 48 帧，暂扣 70 至 110 毫秒的数据包后集中送达，并单独加入一次 140 毫秒的长停顿，检查欠载次数、队列分布与保护余量恢复。双声道信号与单采样脉冲用于检查追赶和回填两个方向的频率、波形连续性与左右声道相位。处理时间来自运行测试的 JVM，单核负载按持续追赶时的调用频率估算，不能代替平板实测。

## 读报告

每种分辨率依次跑单流 BT.709、单流 Display P3、四分区 Display P3，目标每秒 60 次完整更新。四区共用同一解码参考链，每秒 240 个编码单元。画面左侧按红、黄、绿、蓝顺序标记四区，底部分区会裁掉编码补齐的行。每项等待首帧并至少预热 1.7 秒，再计时约 5.5 秒。

| 字段 | 含义 |
| --- | --- |
| `inputHz`、`commitHz` | 稳态每秒输入的桌面帧数、确认提交的画面数。静态或局部更新时这两个值可以不同。 |
| `renderCallbackHz`、`textureUpdateHz` | 分别对应 MediaCodec 输出回调、TextureView 更新回调。系统会合并或推迟回调，屏幕实显帧率需另外测量。 |
| `steady.cadence` | 原生回调间隔分布，单位为毫秒。`jitterP95Ms` 是相对 60 Hz 理想周期的绝对偏差第 95 百分位。 |
| `steady.skippedCaptures` | 相邻完整提交之间跳过的源画面数，排除仍然排队的尾部。 |
| `steady.droppedUnits`、`referenceOnlyUnits` | 解码器输入丢弃量与仍参与参考帧解码、略去显示的编码单元数。 |
| `steady.submitToCommitP95Ms` | 从该帧最早的编码单元进入 JS 解码器，到原生画面提交回执抵达 JS。 |
| `steady.pipelineP95Ms` | 包括首区输出、各区到齐跨度、JS 调度和提交往返。`nativeStage` 记录解码输出到通知，`nativePresentQueue` 包括等待纹理就绪的时间。原生分区阶段取每帧最慢分区，各阶段可能重叠，百分位不能相加。 |
| `steady.audio` | 同段音频队列、软件线程积压、欠载、丢样和解码统计。独立于启动与换流期间的累计计数。 |
| `audio.playback.startupTrimMs` | 首播或重新启动音轨前，裁掉的过期预热音频累计时长。 |
| `audio.playback.clockAdjustedMs` | 播放期间通过双声道同步波形重叠消除的积压累计时长。两个时长在 `steady.audio` 中均为采样区间增量。 |
| `audio.playback.targetMs` | 软件与设备合计的保护目标。初始 100 毫秒，入口长停顿时保护至 120 毫秒，实际欠载后最多 130 毫秒，稳定后分步降低。 |
| `audio.playback.correcting` | 最近一次报告是否正在追赶或回填。额外排队至少 20 毫秒持续约 1.25 秒才追赶，回落到目标以上约 10 毫秒时停止。总量持续低于目标时，轻微拉长声音补足余量。`clockAdjustedMs` 只累计追赶缩短的时间。 |

先确认每组没有 `failure`，再比较速度、排队和延迟。查看 `hardware`、`lowLatency`、`renderer` 和 `color` 可确定实际采用的输出路径。此基准不含 Mac 捕获、网络和面板扫描延迟。并发静音测试能验证音频流水线与积压，音画口型同步和色彩准确度仍需独立验证。
