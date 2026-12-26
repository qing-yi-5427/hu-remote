# Android 回环验收

在仓库根目录用 PowerShell 执行。所有服务只绑定 127.0.0.1。标准会话和高性能会话都用临时 RSA 密钥和模拟账户，文件传输仅在内存中进行。测试无需 Mac，也不应填入任何真实账号。连接真实 Mac 前需另行征得用户同意。

## Windows 主机

准备 Node 24、Python 3.11+ 与 cryptography、支持 libx264 的 ffmpeg，以及已缓存 android/relay/Cargo.lock 依赖的 Rust 工具链。Python 解释器可通过 HU_PYTHON 指定。留出本机 UDP 5900 和 5901 给高性能测试，避免同时启动多个同类测试。

```
python -B android/tests/media-fixtures.py --tablet
node --test android/tests/mac-fixture.test.mjs
cargo test --offline --locked --manifest-path android/relay/Cargo.toml --release -- --include-ignored --nocapture
```

标准测试走共享和虚拟两种会话，校验四个色块、主机身份变更、错误密码、输入、文本和图片剪贴板、Finder 选取及文件往返。高性能测试由 Rust 启动私有中继和 Node 查看器，Python 响应加密登录与媒体协商。Node 使用实际共享查看器组帧，再用 FFmpeg 检查 H.264 可解码性和各分带色标，并用随包的 AAC-ELD 解码器检查立体声静音帧。此流程没有显示设备，不能度量屏幕刷新率。

默认验证 1920×1080。每个分辨率各跑单流与四分带，四分带会验证首次单流提议未被接受后重新协商的过程。

```
$env:HU_HP_SIZE = '2728x1818'
cargo test --offline --locked --manifest-path android/relay/Cargo.toml --release -- --ignored --exact tests::high_performance_loopback --nocapture
$env:HU_HP_SIZE = '3408x2272'
cargo test --offline --locked --manifest-path android/relay/Cargo.toml --release -- --ignored --exact tests::high_performance_loopback --nocapture
Remove-Item Env:HU_HP_SIZE
```

## Android 调试包

仅使用指定的测试环境。以下示例假设已安装同次构建的 debug 和 debugAndroidTest APK。将设备选择器换成自己的模拟器序列号。

```
$device = 'emulator-5554'
$runner = 'top.qyvega.hu.debug.test/androidx.test.runner.AndroidJUnitRunner'
adb -s $device reverse --list
adb -s $device shell am instrument -w -e class top.qyvega.hu.RelayAndroidTest $runner
```

RelayAndroidTest 自建本机 TCP 和 UDP 端点，无需端口映射。它会校验私有来源、主机身份和双向传输，并在 127.0.0.1 与 ::1 上分别验证 1920 个加密媒体报文。HuRelayQA 的 p95Us 是每组 24 个 1200 字节载荷从发出到全部返回查看器侧的耗时 P95，包含测试进程开销。

### 高性能会话

在另一个终端启动模拟 Mac。通过 --size 选择 1920x1080、2728x1818 或 3408x2272，通过 --stripes 选择 1 或 4。不指定分带数时接受查看器的首个有效提议。更换档位时重启此命令。

```
python -B android/tests/hp_fixture.py --size 2728x1818 --stripes 4 --report android/.qa/hp-fixture.json
```

仅当对应端口未被其他任务占用时创建反向映射。15910 承载 ARD 控制通道。15911 用于将加密报文送到 Android 本机 UDP 5900、5901，并送回经过认证的 RTCP 报告。手机端的数据接收、SRTP 校验、组帧和播放均经过应用自己的处理流程。

```
adb -s $device reverse tcp:15910 tcp:15910
adb -s $device reverse tcp:15911 tcp:15911
adb -s $device shell am instrument -w -e huHpFixture true -e class top.qyvega.hu.HpLoopbackAndroidTest $runner
adb -s $device shell run-as top.qyvega.hu.debug cat files/hp-loopback.json
```

若系统阻止 instrumentation 拉起界面，也可以在空闲的调试包内写入一次性标记并启动主界面。此入口仅在 debug 包可用。它会关闭调试包的剪贴板同步，并重置信任的本机测试端点。等界面完成约 10 至 14 秒的测试并回到首页至少 2.2 秒后读取同一份报告。

```
adb -s $device shell "run-as top.qyvega.hu.debug sh -c 'mkdir -p files && echo hp > files/qa-mode'"
adb -s $device shell am start -S -n top.qyvega.hu.debug/top.qyvega.hu.MainActivity
adb -s $device shell run-as top.qyvega.hu.debug cat files/hp-loopback.json
```

同进程连续开启、断开三次时，在上面的 instrumentation 命令添加 `-e huHpCycles 3`，或将一次性标记 `echo hp` 改成 `echo hp3`。模拟端保持运行，不添加 `--once`。每次在 WebView 回调返回后断开，继续等待至少 2200 ms，再开始下一次。全部完成后才生成成功报告。若进程在关闭期间崩溃，报告不会生成。

报告没有 error 字段且 streaming、encrypted、virtual、nativeSrtp、audioRunning 均为真时，表示会话和媒体检查通过。预热后至少采样 5 秒，要求期间持续收到视频、音频和反馈。通过只说明媒体链路可用，实际流畅度需看下表。多次测试还要核对 cycles 数组长度与 requestedCycles 一致，各次 settledMs 至少为 2200。对照主机的 requestedStripes、videoFeedback、audioFeedback 和 rejectedFeedback 核查双方协商与反馈。主机只记录计数和测试状态。

| 指标 | 口径 |
| --- | --- |
| picturesHz / decodedHz | 每秒组装或解码的 H.264 单元数。四分带需除以 4 估算整屏帧率 |
| commitsHz | 查看器每秒提交的整屏画面数 |
| updatesHz | 可用时为原生输出回调或纹理更新频率，否则为查看器绘制刷新频率 |
| audioFramesHz | 每秒解码的 10 ms 音频帧，目标约 100 |
| surfaceP95Ms | 原生输出阶段的统计值，不包含远端采集和真实链路 |
| inputP95Ms | 连续整帧的首个视频单元到达 JS 解码入口的间隔 P95 |
| submitToCommitP95Ms | 首个视频单元进入 JS 解码入口到收到原生绘制完成确认的 P95 |
| audioQueueMs / audioWorkerMs | 采样时音轨和工作线程合计排队时长，以及其中工作线程排队时长 |
| audioUnderruns / audioDroppedSamples | 音轨欠载次数和丢弃的音频采样数 |
| peakBatchUs / peakFlushUs | 中继处理一次连续收包的最长时间，以及其中 WebSocket 刷新的最长时间，单位为微秒 |

以上测试包含本机转发开销，无法代表真实 Wi-Fi 下的延迟、触控到显示的响应时间或与第三方客户端的同机对比。

### 标准会话和 SSH

同样在另一终端分别启动服务。SSH 模拟端只接受测试用的端口转发，不执行命令或访问真实目的地。Paramiko 可使用本机已缓存的 uv 环境。

```
python -B android/tests/mac_fixture.py --report android/.qa/mac-fixture.json
uv run --offline --with paramiko python -B android/tests/ssh_fixture.py --report android/.qa/ssh-fixture.json
```

```
adb -s $device reverse tcp:15900 tcp:15900
adb -s $device shell am instrument -w -e huMacFixture true -e huMode share -e class top.qyvega.hu.ViewerAndroidTest#encryptedDesktop $runner
adb -s $device shell am instrument -w -e huMacFixture true -e huMode virtual -e class top.qyvega.hu.ViewerAndroidTest#encryptedDesktop $runner
adb -s $device reverse tcp:15922 tcp:15922
adb -s $device shell am instrument -w -e huSshFixture true -e class top.qyvega.hu.TunnelAndroidTest $runner
```

SSH 用例验证首次信任、主机密钥变化、密码、加密 RSA 与 OpenSSH Ed25519 私钥，以及重复转发。下方命令另外检查文本和 PNG 剪贴板及多块二进制文件往返，仅用于允许覆盖剪贴板的一次性模拟器。

```
adb -s $device shell am instrument -w -e huMacFixture true -e huSyntheticClipboard true -e class top.qyvega.hu.ExchangeAndroidTest $runner
```

## 平板和手机的整套回归

### 一条命令运行

建议使用已启动的 2160×1440、260 dpi 一次性平板模拟器。开启飞行模式并单独关闭 Wi-Fi，保持模拟器屏幕已解锁。请勿在带有个人数据的模拟器上运行，测试会改写测试应用的偏好和模拟器剪贴板。请使用自己的模拟器序列号。

```powershell
./build.ps1 Android -Offline -AndroidVariant Debug -TabletMedia
adb -s emulator-5574 install -t -r android/app/build/outputs/apk/debug/app-debug.apk
adb -s emulator-5574 install -t -r android/app/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk
python -B android/tests/tablet.py --disposable-emulator emulator-5574 --repeat-media
```

脚本要求 Android 模拟器标志、离线状态和测试 APK。它启动三个只监听回环地址的临时服务，拒绝覆盖现有端口映射，并在退出时清理自己的反向映射和服务。当前 Python 需有 cryptography。SSH 可使用当前 Python 的 Paramiko 或 uv 的离线缓存。

首次全屏时，Android 的退出手势教学可能抢走窗口焦点。脚本只在前台属于测试应用、系统提示窗口和教学按钮都匹配时关闭这条提示。整套测试需要实际弹出软键盘，脚本在一次性模拟器上临时允许连接实体键盘时显示屏幕键盘，并在测试结束或抛出异常时恢复原值。单独使用 `--media-only` 不会修改此设置。应用的剪贴板焦点保护始终开启。整套测试应显示 20 项通过，跳过也会报错。`--repeat-media` 追加一次连续三轮连接测试。

使用 `--media-only` 可以单独跑三轮连续重连。脚本分别打印每轮的视频提交率、显示回调率和音频欠载。用例通过只表示加密会话、视频、音频和反馈都能持续工作。请单独查看输出的性能数字。

如果整套回归中 `HpLoopbackAndroidTest` 失败，先按上文命令读取本轮调试包的 `files/hp-loopback.json`，重测会覆盖它。检查 `rejected`、`relayErrors`、`audioErrors` 以及各项进展条件。应用的 `rejected` 是接收方向的会话累计值，夹具的 `rejectedFeedback` 是反向反馈统计，两者分开看。需要检查重新协商时，手动运行带 `--report` 的高性能模拟端，核对同一轮的 `offers`、`requestedStripes` 和输出路径。播放中途若重建了解码器，部分计数会重置，跨越重建点的差分速率不适合作为稳定帧率。

### 分步运行

使用一次性模拟器。确保三个模拟服务已启动、四条 TCP 映射均已建立、高性能端使用 1920×1080，且调试包包含离线媒体。此命令会改写测试应用偏好和模拟器剪贴板。不能用于装有个人数据的设备。

```powershell
adb -s $device shell am instrument -w -e huMacFixture true -e huSyntheticClipboard true -e huSshFixture true -e huUi true -e huMedia true -e huHpFixture true -e huWindow true -e huDiscoveryUi true -e huPip true $runner
```

检查测试结果中的失败和跳过项。按需改用 1080×2400、2400×1080 和 440 dpi 的手机窗口，重复下面的用例。竖屏会检查远程桌面上下两端的色标，横屏剩余空间不足时会验证紧凑快捷键入口。

```powershell
adb -s $device shell am instrument -w -e huMacFixture true -e huWindow true -e class top.qyvega.hu.ViewerAndroidTest#immersiveSessionAndSoftwareKeyboard $runner
```

## 标准桌面持续刷新

结束普通测试端后，以动态模式重新启动。不要同时运行其他使用标准测试端的用例。

```powershell
python -B android/tests/mac_fixture.py --motion-fps 60 --report android/.qa/motion.json
```

用保留的 15900 映射，在一次性模拟器的预览包中连接 `127.0.0.1:15900`。只填模拟用户 `fixture` 和模拟密码 `fixture-pass`，选择「原屏」。每次启动新的模拟端都有独立的临时主机密钥，请使用独立的测试配置。观察四个色块中央是否有渐变动画。预热 5 秒以上，收起工具栏，不要触碰窗口。

```powershell
adb -s $device shell dumpsys SurfaceFlinger --list | Select-String 'top.qyvega.hu.preview/top.qyvega.hu.MainActivity#'
# 从实际输出复制当前主窗口的图层名，包含末尾的编号。
$layer = 'top.qyvega.hu.preview/top.qyvega.hu.MainActivity#123'
python -B android/tests/surface_rate.py $device $layer --seconds 120 --buckets
```

正式包的主窗口图层名为 `top.qyvega.hu/top.qyvega.hu.MainActivity#编号`。用 `adb -s $device shell dumpsys SurfaceFlinger --list` 查找实际编号。标准桌面采用 WebView，v0.3.0 会话诊断里的视频提交和输出回调只统计高性能视频，原屏模式下显示的 0 不能用来判断刷新速度。

模拟端的 960×600 桌面每次修改中央 256×192 的 RAW 矩形。发送计数每秒落盘一次。分别在测试前后读取同一会话的数据，以 `motionSent` 增量除以 `motionSeconds` 增量计算发送速率，并与 `motionSlots` 增量比较。发送受阻会跳过过期帧。不要用显示端的采样秒数代替发送端计数的时间跨度。

脚本对指定图层的呈现时间戳去重，计算帧率、帧间隔中位数、P95、P99、最长间隔和超过 50 ms 的间隔数。如果相邻采样没有重叠、图层改变或画面停止，会报错。结果包含该图层的所有提交，无法证明每帧内容唯一，也不能测量真实网络上的端到端延迟。

- `refreshPeriodNs` 是 SurfaceFlinger 报告的刷新周期 T。`ge1_5T`、`ge2_5T`、`ge3_5T` 分别统计间隔达到 1.5、2.5、3.5 个刷新周期的次数，三项有重叠。缺少周期或采样期间最大与最小周期相差超过 1% 时，这组指标返回 `null`。
- `--buckets` 按每个间隔的结束时间分到 10 秒窗口。最后一个窗口可能不足 10 秒，比较持续表现时请看完整窗口。
- 在仓库根目录运行 `python -B -m unittest android.tests.test_surface_rate` 即可离线验证计算和时间边界。

## 收尾

用 Ctrl+C 停止仍运行的模拟端，逐个移除本次新增的映射。保留需要的报告后清理本次生成的调试数据。合成媒体在 android/app/build/generated/mediaFixtures 中，Gradle 的 :app:clean 会同时清除生成的 JNI 库，下次打包前需重新运行 android/build-relay.ps1。

```
adb -s $device reverse --remove tcp:15900
adb -s $device reverse --remove tcp:15910
adb -s $device reverse --remove tcp:15911
adb -s $device reverse --remove tcp:15922
```
