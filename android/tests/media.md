# Android 离线媒体基准

该测试通过应用内 WebView 播放本地生成的 H.264 图案与静音 AAC-ELD 数据，运行实际的解码、分区调度、画面提交和音轨代码。测试页和码流只加入 debug 包。全链路传输另由 `HpLoopbackAndroidTest` 验证。

## 在仓库根目录运行

安装 Node.js 22.15 以上版本、Python 3.11 以上版本和带 libx264 的 FFmpeg。以下 PowerShell 命令假定 Android、Rust 及构建依赖已在本机准备好。

```powershell
node --test android/tests/media.test.mjs
python -B android/tests/media-fixtures.py --tablet
./android/build-relay.ps1 -Offline
./android/gradlew.bat --offline -p android :app:assembleDebug :app:assembleDebugAndroidTest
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
