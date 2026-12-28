# Android 原生迁移与对照记录

## 参照物

以 0dfb136（v0.3.5）的干净归档为 A 组。Android 11+，正式包、预览包和调试包原有的配置和密钥分区保持独立。这里使用归档源码构建的 x86_64 调试 APK 进行 instrumentation，不代替正式 APK、ARM 真机、真实 Mac 或实际无线网验收。

2026-12-28 对照环境为 Android Emulator 36.5.11，Android 15 Google APIs x86_64，2160 × 1440，260 dpi，60 Hz，SwiftShader，禁用 Vulkan、快照和主机音频，开启飞行模式，关闭 Wi-Fi。使用单独的空白模拟器。ADB reverse 仅暴露合成的回环服务。

| 参照测试 | 结果 | 证明范围 |
| --- | --- | --- |
| Gradle testDebugUnitTest | 215 通过 | Kotlin 主机单元测试 |
| tablet.py --disposable-emulator emulator-5588 | 30 通过，0 跳过，117.0 s | 模拟器、登录回环、触控及输入、剪贴板、文件、窗口、隧道、媒体 |
| HP 1920 × 1080 单流 | 5.321 s 内 309 次提交，58.0 Hz，输出回调 58.2 Hz，回调 P95 38.044 ms，提交解码到合成确认 P95 84.4 ms | 对照套件内一次窗口，不能当作光子延迟或稳定性证明 |
| 同窗口音频 | 534 帧，100.3 Hz，欠载 0，累计丢弃 3840 样本，采样时队列 258 ms | 模拟 AudioTrack，未验证实际扬声器和音画同步 |

## 基线架构与迁移顺序

1. MainActivity、RemoteSession、SessionDock、Exchange 与输入适配器已是 Kotlin。现有 Viewer 将连接指令、触控和键盘事件序列化为脚本。AndroidMedia 经 WebMessage 接收编码片段，MediaCodec、SurfaceView、TextureView、GL 多带合成与 AudioTrack 在平台层执行。原屏主要由浏览器画布合成，仅部分小块 RAW 更新使用 RawSurface。
2. relay 原有 Target 负责 NSD、首选和备用地址、SSH 隧道、TCP 失败后的一次性降级和主机身份绑定。HTTP、WebSocket、页面来源鉴权及媒体 IPC 仅服务旧版。复用目标选择和信任目录，直接在 Rust 会话与 Kotlin 间传输有界事件。密码禁止写入 URL、日志和报告。
3. 先隔离旧版依赖、验证旧包仍可构建。再以原屏真实像素、输入、剪贴板与文件回环为关卡。其后覆盖标准虚拟屏、HP 协商与媒体、重连接和系统事件。保留旧构建以便逐项复测。
4. mac_fixture.py 校验 32 位真彩 RGBX 和 BGRX 两种协商结果，按各自色序发送相同的逻辑颜色。test_pixel_order.py 对四象限、全部 128 个编号帧及全部单块和网格动画样本逐字节核对，避免为迁就某个客户端改变颜色或画面复杂度。

## 证据边界

对照包和原生包都要检查会话协商、屏幕实际采样、快捷键按下与释放、输入顺序、复制竞争、文件内容、重连、资源释放和设备实际呈现。脚本计数、模拟器刷新、设备层时间及真实端到端延迟分开报告。真机不可用时保留缺口，不用模拟器通过结果填充。

## 阶段一，原屏和标准虚拟屏

* 用 Gradle 属性 `-PhuNative=true` 选择独立 classpath、资源、JNI 与 `top.qyvega.hu.nativeqa.debug` 测试包。普通构建仍为对照版。分包避免测试覆盖日用数据。两者共用 Profile、Vault、首选项和身份验证目录规则，尚未在正式安装上做覆盖升级。
* 服务器、浏览器、页面与脚本桥仅编入 legacy。原生包直接调用共享 Rust 会话，使用带代次的句柄。Java 不接收整屏像素，GL 线程直接从原生缓冲区上传损坏区域。键鼠使用有类型的 JNI 方法，键序列批量传递。按票据读取文档流，接收复用原有下载、路径检查和确认机制。
* 构建步骤为 `./android/build-relay.ps1 -Offline -Native -Abi x86_64`、`./android/gradlew.bat -p android --offline -PhuNative=true :app:noticeInputs`、`python -B android/tools/notices.py --native --check`、`./android/gradlew.bat -p android --offline -PhuNative=true :app:testDebugUnitTest :app:assembleDebug :app:assembleDebugAndroidTest`。输出在 `android/app/build/native/outputs/apk`。通用包构建省略 `-Abi x86_64`，用 `--native --apk <apk>` 检查三架构 JNI、依赖许可和资源白名单。
* 本轮 Rust JNI 宿主单元测试 6 通过。Gradle 原生 209 通过，旧版 215 通过。差异来自旧版 WebView 事件序列化测试和新版直接调用测试按引擎分开，Android 实际设备输入动作及结果断言共用。许可清单分别核对 Kotlin、Gradle 和 Rust 运行时依赖，保留协议和图像解码移植的来源声明。
* 同一专用 AVD，独立执行加密原屏、标准虚拟屏、只读切换、图片与 Finder 文件多块传送、画中画、沉浸及 IME、发现界面、硬件按键、鼠标与触板、十种复制与失焦交错用例。回归发现进入手势练习时误向会话发出按钮，新增输入停用与练习双重检查后重新通过。
* 此阶段高性能协商尚未接入，默认高性能配置触发的 SSH 自动回退测试失败。后续阶段必须重测。没有据此通过整体验收。

## 阶段二，高性能通道与系统能力

共享核心负责 HP 协商、媒体套接字、SRTP、排序、视频分带、重试、桌面所有权及呈现许可。每个连接代次的 Android 呈现线程通过有界队列接收数据，收到 MediaCodec 可写缓冲后直接从 Rust 写入压缩数据。丢弃、仅供参考的输出和提交分别有不同的确认，帧缓存仍由平台持有。可用时采用单流 SurfaceView，其他情况复用 TextureView 或分带 GL 合成。切换视频代次时，只有获准揭示且确有画面之后才转移光标和输入。音频由 MediaCodec 解 AAC-ELD，继续使用原来的 AudioTrack、音频焦点和自适应缓冲。

在模拟器上按 `python -B android/tests/tablet.py --disposable-emulator emulator-5588 --native --report android/.qa/native-suite.json` 运行完整套件。相同主机脚本去掉 `--native` 测旧版。两边分别检查实际安装的包和 runner，拒绝非模拟器、Wi-Fi 开启或非飞行模式。先运行 `python -B android/tests/media-fixtures.py --tablet`，4K 另运行 `python -B android/tests/media-fixtures.py --uhd`，编译测试 APK 后安装到专用模拟器。

| 2026-12-28 首轮证据 | 结果与限制 |
| --- | --- |
| Native 完整模拟器套件 | 30 通过，0 跳过，87.4 s。原 SSH 回退故障已复测通过。 |
| 测试差异 | 21 项使用相同 Android 断言或共同测试类。四项旧 WebSocket 中继测试换成 JNI 连线、失效与身份边界、IPv6、取消及一次性 SSH 回退。四项 RawSurface 测试换成实际加密会话与 GLES 的边缘更新、上下文丢失、虚拟屏缩放和断线重连。媒体离线测试使用同一套三种 AVC 样本与静音 AAC-ELD，另行测试真实解码通道。 |
| 1080p HP 单流首次独立窗口 | 5296 ms，60.0 次提交/s，回调间隔 P95 27.412 ms，提交至确认 P95 44.983 ms，音频 100.4 帧/s，欠载 0。仅此一轮，未作为吞吐保证。 |
| 1080p 四带 | 初轮新旧分别为 23.5 和 11.6 次提交/s，均走 GL 合成。首轮原生在停止时记录过一次旧代次缓冲失效，已改为安全关闭，待复跑。 |
| 4K 单流 | 初轮新旧均未通过。多次重协商后持续收到过期包，原生出现媒体通道中断，旧版拒包计数不为零。 |
| 高要求连续性 | 双周期各两窗口加 SurfaceFlinger 与 VM UDP 采样，首次 A 和 B 分别出现 195 及 112 次虚拟机接收缓冲错误。两侧均触发重协商，B 另出现一次控制反馈拒绝。初版 B 缺少组装停顿指标，已补实际事件计数。保留失败记录。 |

SurfaceView 回调、SurfaceFlinger 的层呈现、首包到提交和实际端到端延迟分别计量。仅 SurfaceFlinger 可反映本测试中所取图层的送显；主机模拟器的帧时序、AudioTrack 和模拟 GPU 仍无法覆盖 ARM 算力、无线网络、真实屏幕或扬声器。一次性手工回环不替代完整多轮对照。

## 阶段三，AAC 兼容解码与可复现预览包

* 系统 AAC-ELD 仍为首选。按已声明的 ELD 能力和硬件支持排序，初始化失败或回调报告异常时切换下一个可用解码器。设备均不可用时由 Rust 按当前会话代次动态加载同一 ABI 下的 `libhuaac.so`。音频仍在独立线程处理，经同一个 PCM 时钟送入 AudioTrack，保留丢失帧补静音、静音状态和音频焦点策略。
* 独立的 C 适配器与 FFmpeg 9.0 使用 LGPL 2.1 或后续版本。上游归档与 Windows 相同，启用 AAC 解码，关闭程序、网络、GPL 与 nonfree 组件。库可替换，不把 FFmpeg 链接进会话库。APK 离线许可页收录重建说明、适配器说明、上游声明及 LGPL。交付 APK 时须附同次构建的完整源码包。
* 在 Android 15 x86_64 模拟器上使用 `--native --media-only --media-cycles 1 --force-software-audio --measure-udp` 运行同一加密 HP 回环。脚本核对实际使用的后端。首次 FFmpeg 窗口 5302 ms、99 音频帧/s、0 欠载、0 音频队列丢帧、0 音频错误，资源释放核对通过。合成静音数据可验证播放时钟和链路，无法评价主观音质或实机声画同步。
* R8 去掉了未使用的 AndroidX LinkifyCompat 地址识别分支，该分支引用 WebView。保留 JNI 入口、回调和动态装载的 SSH 算法类。调试测试额外保留 Kotlin 与 Lifecycle 运行时，避免测试 APK 在独立类加载器中找不到类。检查器逐个扫描最终 DEX 文件和资源，校验会话符号、独立 AAC ABI、三平台 ELF、APK 内的 16 KiB 对齐、源码包内容及运行时许可。
* 首次预览包在专用 AVD 成功冷启动，未覆盖正式版。ARM 两个 ABI 已编译且经静态检查，尚未在真机运行。

### 预览包重建

使用 JDK 17、Android SDK 35、NDK r28 或更新版本、Rust stable 与 cargo-ndk。安装 `aarch64-linux-android`、`armv7-linux-androideabi`、`x86_64-linux-android` 三个 target。AAC 构建要求 Python 3.12+、Git for Windows、MSVC x64 Build Tools 与 Windows SDK。测试使用带 libx264 的 ffmpeg、Python cryptography 与 paramiko。脚本仅构建使用本机调试证书的独立预览版，不安装、不发布。

```powershell
./android/build-native.ps1 -IncludeTests
# 已有全部工具缓存和经校验的 MSYS Make 归档时可离线重建
./android/build-native.ps1 -Offline -MakePackage <make-4.4.1-3-x86_64.pkg.tar.zst> -IncludeTests
# 本地 AAC 输入未变化时复用刚构建的三套动态库，仍会检查配套源码
./android/build-native.ps1 -Offline -ReuseAac -IncludeTests
```

预览版包名为 `top.qyvega.hu.nativeqa.preview`，输出 `android/app/build/native/outputs/apk/preview/app-preview.apk` 和 `android/app/build/native/outputs/hu-android-aac-source.zip`。仅需复核则运行 `python -B android/tools/verify_native.py <apk> <zip>`。Gradle 单独构建时须先准备 JNI 与 AAC 库，再检查离线许可。运行完整回归用调试版的两个 APK，路径分别为 `apk/debug/app-debug.apk` 与 `apk/androidTest/debug/app-debug-androidTest.apk`。测试专用的强制兼容解码仅在调试版生效。

R8 调试构建复测于本轮通过 30 项模拟器测试，0 跳过，93.0 s。系统 MediaCodec 音频窗口 5334 ms，音频 100.1 帧/s，视频提交 59.9 次/s，AudioTrack 欠载 0，首包至呈现提交的 P50/P95/P99 为 30.935/49.930/52.255 ms。该指标包含组包、解码和排队，不含显示器实际扫描。启动预热中记录 57 个仅用于参考的解码单元，稳定窗口内该计数增量为 0。Kotlin 单元测试 211 通过，Rust JNI 9 通过。

## 阶段四，标准桌面显示开关与交替采样

原版的“标准桌面原生显示”设置仍按设备保存。开启时标准桌面直接使用独立 GLSurfaceView，关闭时通过 TextureView 在主窗口中合成。两条路径共享 Rust 损坏矩形上传、分块、缩放和相同的 GPU 着色程序。增加关闭开关后检查实际像素、点击回显、相邻区域和缩放恢复的用例。含新增用例的整套模拟器回归 31 通过，0 跳过，93.0 s。

原屏对照脚本要求已安装 v0.3.5 与原生两套调试版及对应测试包。用 `python -B android/tests/native_compare.py --disposable-emulator emulator-5588 --output android/.qa/standard.json --seconds 12 --pairs 1` 交替采样，另加 `--grid` 使用九区轮换。默认 4 对，每轮 120 秒。脚本启动仅限回环的临时动态服务，核对安装包哈希、活动图层和网络隔离，自动撤销本次的端口映射。仪器预热与配对样本分开，配对阶段按原应用默认显示路径运行。

| 原屏 960×600，60 Hz 动态源 | 层呈现 Hz | 帧间隔 P50/P95/P99 ms | 主进程 CPU，1 核为 100% | 采样后主进程 PSS KiB |
| --- | --- | --- | --- | --- |
| 中央更新 12 s，旧窗口 | 56.64 | 15.782 / 28.964 / 35.649 | 92.25% | 96703 |
| 中央更新 12 s，原生独立层 | 59.61 | 16.612 / 23.361 / 28.277 | 64.43% | 53364 |
| 九区轮换首对 20 s，旧窗口 | 57.19 | 16.677 / 25.027 / 34.314 | 95.02% | 96696 |
| 九区轮换首对 20 s，原生独立层 | 59.45 | 16.556 / 22.729 / 28.360 | 62.46% | 53517 |

以上均为早期诊断样本。宿主机 CPU 峰值 67.77% 至 76.27%，超过原有 40% 上限，无有效验收对。九区第二对在旧端开始时发生图层运动未覆盖整个窗口，脚本报错并保留不完整标记。P50 取实际中位数。CPU 由应用主进程的时钟计数计算，PSS 使用 Android App Summary，仅反映本进程，未包含旧版分离的 WebView 渲染进程、系统媒体服务或独立 GPU 显存。测量时间相邻的回调不等同于端到端测量。

## 阶段五，自动分辨率、压力调度与观测

* 复用共享 DisplayRequest 对齐和上限。仅原有的 `window@auto` 模式在前台、已获屏幕权限、布局稳定且未进入画中画时自动评估。沿用持续 3 个有效异常区间和 8 秒的降档冷却，以及持续 30 个健康区间和 30 秒的恢复等待。拒绝重复、过期及空闲样本。保留 Retina 首步逻辑尺寸。自定义、固定 4K 和本轮 HP 对照均未经过自动调节。
* 单独记录组装、参考解码、迟到、替换、追帧和实际提交。重载下所有编码单元仍按 DON 进入同一硬解器。仅当较新完整画面已覆盖此前更新时允许将过期输出仅作后续参考。短时突发恢复只处理同一可见 SurfaceView 位置下的连续、尚未完成的两帧，按确认结果计数。新的统计字段区分从首包到提交、交给平台至解码和组包至交接。统计单位为压缩单元，四带时每个画面最多含四个单元。
* Android 线程只对自身尝试申请系统显示优先级。失败时保留系统调度，调试记录会显示是否成功。没有修改任何全局优先级、缓冲上限或宿主机图形设置。
* 调试端可用 `--measure-process` 在完整仪器化进程生命周期低频采集主进程 CPU、PSS 和宿主机总 CPU、可选 GPU 活动与显存用量。进程 CPU 单位为单核百分比。每项注明有效样本数、中位数、最大值。无法可靠取得的计数不填零。测量本身有开销，资源采集与纯时序对照分别运行。

### 同一虚拟机的不同渲染后端

首次 AVD 为 4 vCPU、SwiftShader。更新优先级后的一次 4K 连接通过功能回环，仍有 1536 个 VM UDP 接收缓冲错误、55 次欠载，层呈现 28.13 Hz，帧间隔 P50/P95/P99 为 25.285/60.042/400.796 ms。该样本不能作为可用性能证明。

第二批在同一个专用 AVD 冷启动后，双方均改为 6 vCPU、宿主机 GLES 转译、禁用模拟 Vulkan。显示模式 2160×1440、260 dpi、60 Hz。严格门槛沿用原脚本示例 `--media-only --media-cycles 1 --measure-surface --measure-udp --require-continuity --min-commit-hz 58 --min-surface-hz 55 --max-surface-over50ms 0`。4K 另加 `--media-size 3840x2160 --media-stripes 1`，采用相同的压缩流，记录 SurfaceFlinger 层时间。持续性门槛要求全程无 VM UDP 接收缓冲溢出、重协商、组装停顿和拒包。音频欠载另外记录。

| 固定 4K，顺序 BAAB | 提交/s | 实际层 Hz | 层帧间隔 P50/P95/P99 ms | 超过 50 ms 次数 | VM UDP 错误 | 欠载 | 严格门槛 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| B 原生 | 54.1 | 46.49 | 18.243 / 38.832 / 58.157 | 7 | 0 | 37 | 未过 |
| A 基线 | 51.6 | 44.56 | 18.595 / 37.671 / 57.118 | 3 | 0 | 60 | 未过 |
| A 基线 | 50.7 | 44.54 | 18.081 / 48.635 / 56.478 | 9 | 1094 | 101 | 未过 |
| B 原生 | 61.0 | 57.63 | 16.773 / 24.799 / 37.122 | 0 | 0 | 0 | 本窗口通过 |

另运行带 `--measure-process --media-windows 2` 的 4K 资源诊断。旧版在主机 CPU/GPU 中位 63.81%/75.5% 时断链。原生在主机 36.82%/17.0% 时两个窗口层呈现 59.65/57.48 Hz，窗口内无超过 50 ms 的间隔，释放时累计 4 次欠载。两次主进程 PSS 中位分别 101425/84446 KiB，主进程 CPU 中位 224.90%/118.38%，整机显存中位 7577.5/6213.5 MiB。测试窗口完整性及外部负载均不相当，不能据此计算性能提升幅度。设备对 Graphics PSS 均报告零，不能推算各进程显存。实际对照需保留原始故障轮次和繁忙主机标记。

### 重协商与连续运行复测

* HP 连接、视频解码器和音频解码器分别报告自己的代号。主动中断媒体 4500 ms 后仍为同一连接，第二次协商后重新通过虚拟屏授权和稳定窗口检查。该轮功能通过，提交 56.3 次/s、实际层 47.73 Hz、7 个间隔超过 50 ms，未通过性能门槛。
* 原生在固定 1080p 的两个连续窗口提交 59.8/60.0 次/s，实际层 54.54/54.73 Hz，均低于 55 Hz。旧版提交 60.1/59.8 次/s，实际层 55.61/56.38 Hz，第一窗口出现一次超过 50 ms 的间隔。双方均通过功能检查，性能检查均未通过。相同两轮主进程 CPU 中位为原生 97.882%、旧版 104.156%，PSS 为 59692/98642 KiB，宿主 CPU 中位为 24.268%/23.774%，GPU 为 9%/7.5%。旧版一次资源读取失败，资源数据不完整。
* 新版强制四带 1080p 在模拟器的解码待处理峰值达到 129 个单元，三次协商，未建立稳定窗口。已保护等待实际提交的追帧目标，避免连续突发替换导致饥饿。仍不能用单带成绩代表四带。另一次固定 4K 新版出现 297 个 VM UDP 错误和一次组装停顿，引起重协商，本轮同样未过。
* 新版连续 12 窗口的 1080p 试验完成 10 窗口后失败，记录 149 个 VM UDP 错误、1 次组装停顿、2 次协商。主机 CPU 峰值 90.157%，进程 PSS 中位 61414、峰值 66530 KiB。长稳仍待复测。
* 同一 AVD 上原屏 960×600 中央更新 14 秒的两组交替测量，原生实际层 60.00/59.99 Hz、P99 帧间隔 20.019/21.471 ms，旧版 59.14/59.57 Hz、P99 为 25.276/20.767 ms。每对均有主机负载失衡或源抖动，零组可用于正式验收。

未以降低分辨率、丢弃解码单元、缩短既定窗口或放宽门槛修正这些失败。实际面板扫描、端到端延迟、硬解能力、耳听音画同步、真机网络及不同物理显示模式仍需另测。

### 高刷新率回归方法

原屏双版本脚本增加 `--fps 90`、`--fps 120` 和 `--fps 144`。默认仍为 60。每次更新固定发送 256×192 无损像素块，源端延迟超过一个半帧预算、发送阻塞超过半帧、漏槽、计数器复位和 SurfaceFlinger 实际刷新率与目标相差超过 0.6 Hz 都会留下标记或中断。保留原有的负载、超时及图层切换检查。只在宿主图形输出支持时以相应的 `-vsync-rate` 启动专用模拟器，并以实测层数据确认。源端只改变发送频率，不修改被测程序的分辨率、采样时间或画面策略。

## 阶段六，独立的离屏解码检查

构建时在原生脚本加 `-IncludeProbe`，或在原生 JNI、兼容解码库和 `media-fixtures.py --tablet`、`media-fixtures.py --uhd` 的合成样本就绪后单独执行 `android/gradlew.bat -p android --offline --no-daemon -PhuNative=true -PhuProbe=true :app:assembleDebug`。诊断 APK 在 `android/app/build/probe/outputs/apk/debug/app-debug.apk`，包名 `top.qyvega.hu.nativeqa.probe.debug`。它使用独立清单，无 Activity、接收器、后台服务、内容提供器及请求权限，程序只允许自测入口。

`python -B android/tests/probe.py --disposable-emulator emulator-5588 --report android/.qa/offscreen-avd.json` 可在专用 AVD 运行。实体设备改用 `--idle-model 型号`，要求只有一台授权真机、机型一致、主用户、息屏且已锁定，电量不低于 30%，热状态低于 MODERATE。脚本拒绝覆盖已有安装和保留数据。运行前用 aapt2 检查权限和组件，安装后核对哈希。自测发现真机亮屏或解锁时退出。清理前再次核对设备和本次诊断 APK。若设备中断或已被使用，报告保留清理状态。

视频使用与应用相同的硬件优先 MediaCodec 和分带 GLES 合成器，每轮提交 5.1 秒的无丢包的合成压缩序列，最多允许 3 个未确认画面。消费者使用不可见 SurfaceTexture。定时窗口之外读取每个条带的一个固定颜色标记，检查红、黄、绿、蓝次序以及关闭时资源释放。音频经生产解码器送到内存，检查每包 480 采样的双声道 PCM16 和一次丢包补偿，无 AudioTrack 或音频焦点。独立检查平台加载两个动态库及调用 Rust 虚拟屏尺寸解析。该方法不检查面板扫描、可见帧率、键鼠、网络串流或实际声音。

### 第一轮真机离屏结果

已授权的 M367FC 平板，API 37、arm64-v8a、屏幕 3408×2272。全程锁屏，未申请唤醒锁，测量期间移动系统可能暂停调度。视频各档 MediaCodec 均报告硬件加速及低延迟类型可用，所有颜色检查、JNI 路径和释放核对通过。未注册任何触控或音频输出。首版诊断 APK 的 SHA-256 为 `f451671abc71bac20e1929c2a42f2d623e7545cf2a34e10297b3a75be82c0b17`，测试后核对并卸载。

| 合成 H.264 画面 | 活跃时间内提交/s | 提交间隔 P50/P95/P99 ms | 交给解码器到提交 P50/P95/P99 ms |
| --- | --- | --- | --- |
| 1920×1080 单带 | 60.00 | 1.781 / 182.562 / 212.589 | 4.364 / 184.046 / 202.121 |
| 1920×1080 P3 | 60.00 | 13.310 / 21.527 / 197.105 | 6.010 / 169.177 / 194.620 |
| 1920×1080 四带 | 59.99 | 5.273 / 20.349 / 217.226 | 12.376 / 184.117 / 211.760 |
| 3408×2272 单带 | 60.00 | 5.355 / 19.401 / 217.943 | 14.253 / 189.741 / 211.233 |
| 3408×2272 四带 | 57.84 | 6.601 / 20.882 / 215.161 | 16.432 / 194.192 / 227.157 |
| 3840×2160 单带 | 57.82 | 5.688 / 18.586 / 209.430 | 15.122 / 186.350 / 202.371 |
| 3840×2160 四带 | 56.99 | 6.919 / 19.865 / 214.379 | 17.608 / 212.738 / 226.518 |

数据使用 System.nanoTime。设备锁屏休眠使活跃时间和实际耗时不同。长间隔后紧邻多个短间隔，且 P99 超过 197 ms，这组结果只说明硬件路径功能，无法证明实时流畅度。相同 APK 在 AVD 完成所有 8 项；实体机首次 AAC-ELD 仅解出 39 帧，首次人为丢包后未完成补偿，报告 1 次错误、4 帧丢弃。保留本轮失败。

### 真机 AAC 输入失败与恢复

仅消除合成时间戳的二次跳跃仍不够。第二轮在单个缺包的 150 帧中已完成补偿，随后在输入阶段停止，实际解出 51 帧，3 帧被丢弃。另两轮持续无缺包和 5 处缺包均完整解码，说明失败并非只由特定缺包触发。记录到的是厂商输入路径抛出异常，现有数据不能单独证明具体驱动原因。

现在把压缩音频保存在有上限且按会话代号隔离的 Rust 队列中，交给平台时直接拷入可写输入缓冲。下一次填充顺带确认上一次已生成 PCM 的最后一个序号。若输入异常，恢复同一解码器一次，失败后切换其他平台解码器或可替换的原生兼容库。未确认的尾部按原顺序重交。静音补偿仅在 PCM 输出阶段执行。解码器持续使用连续输入时间戳。

新诊断包分别在真机与 AVD 运行 `--cases audio audio-clean audio-bursts audio-restart`。两端各 4 项通过，所有 150 帧样本均得到 150 个正常 PCM 帧，额外补偿分别 1、0、58、1 帧。第四项在输入第 40 个单元时主动触发异常，确认恰好一次恢复，PCM 数量准确，零丢弃、零终止错误。真机这 4 项实际经过 7.178、8.311、7.056、3.808 秒。除注入故障外本轮未自然重现平台异常，后续仍需运行中抽测。每轮均确认移除了本次临时诊断包。

## 阶段七，仅供专用 AVD 的只读联测

使用 `android/build-native.ps1 -Offline -ReuseAac -IncludeTests -IncludeProbe -IncludeObserver` 可一起构建。AGP 在切换源集时可能清理前一组同名任务的输出，脚本先保存两件独立工具到 `android/app/build/native/outputs/`，分别为 `hu-offline-probe-debug.apk` 和 `hu-lan-observer-debug.apk`，随后重建常规调试、回归和预览包。只有前者是上一阶段的无权限真机诊断程序。

在无网络、无快照、独占的 HuNativeQA 模拟器安装匹配的原生调试包和 `hu-lan-observer-debug.apk`，按顺序演练。Python 检查 AVD 名称、网络隔离、独占映射、运行状态、APK 散列和仪器包名。第二行的成功含义是按预期拒绝错误的主机身份，禁止用任何其他失败替代。

```powershell
python -B android/tests/lan_observe.py --disposable-emulator emulator-5588 --fixture --mode original --report android/.qa/rehearse-original.json
python -B android/tests/lan_observe.py --disposable-emulator emulator-5588 --fixture --mode original --mismatch-pin --report android/.qa/rehearse-mismatch.json
python -B android/tests/lan_observe.py --disposable-emulator emulator-5588 --fixture --mode h264 --report android/.qa/rehearse-video.json
```

真实测试仅用于已获授权、Windows 正常客户端已固定身份的指定内网 Mac。将 `--fixture` 换成 `--host $hostName --account $accountPath`，使用仓库外的 UTF-8 双行账号文件。仪器仅接收短期票号、测试模式、尺寸、时长。登录数据经独占的 adb run-as 标准输入，写入已验证类型和归属的私有 FIFO，不进入参数、日志、界面、配置文件或报告。公钥指纹仅用于临时的受信记录，身份变化必须中止认证。只读模式不提供输入、剪贴板、声音外放、文件传输或截图。临时映射、FIFO 和临时受信记录在结束或异常时核对清理。

媒体桥只允许指定网络地址，固定音频和视频源端口后拒绝变化，拒绝第三方数据包。通过受限的转发将未解密数据送到设备本地 127.0.0.2，应用仍在 127.0.0.1 接收端完成 SRTP 鉴别、解码和提交。该途径包括 adb 开销，不用来估算真实无线链路性能。

实测演练原屏为 960×600，5 秒只读回环，首帧 491 ms。H.264 1920×1080、3840×2160 两个 5 秒窗口均通过，提交累计 318、317，零媒体拒包，分别一次协商，视频反馈 427、434。两轮均未产生按键、指针、手势或剪贴板事件。初次错误身份演练阻止了登录，但归类为通用错误；共享认证层修正后复测返回专用身份错误，零画面、未认证。所有演练均清理完毕。以上数据只代表隔离回环演练。

### 专用 AVD 与局域网 Mac 联测

主代理通过已固定主机身份的只读路径运行以下五轮。应用在无独立 Wi-Fi 的 x86_64 模拟器内执行，局域网 Mac 为真实服务器。测试结束后均核对映射和临时登录目录已清理。网络转发错误计数均为零。下表的首帧是客户端发起测试至首次授权画面的时间，捕获包到提交的分位数来自运行结束前的客户端统计窗口。无实机面板扫描、输入或音频外放，不能代替真机端到端性能比较。

| 会话 | 认证 / 首帧 ms | 观察窗口 | 结果 |
| --- | --- | --- | --- |
| 原屏 3840×2160 | 900 / 1863 | 10.096 秒 | 1 个显示器，107 次新画面上传 |
| H.264 单带 1920×1080 | 667 / 2535 | 14.095 秒 | 送解 826，解出 821，提交 595，声音解出 1408 帧 |
| H.264 单带 3840×2160 | 719 / 1850 | 15.080 秒 | 送解 878，解出 871，提交 606，声音解出 1511 帧 |
| 标准虚拟屏 | 无 / 无 | 未开始 | 登录阶段返回 5，未确认原因 |
| HEVC 四带 1920×1080 | 1143 / 无 | 未开始 | 送解 56 个分带，解出 0 个，1 次解码错误，返回 6 |

两轮 H.264 都有加密及原生 SRTP 标志，解码器报告硬件加速且未报告低延迟模式。会话中无重议、组帧停滞、拒包或解码错误。1080p 与 4K 分别记录到仅作参考解码的单元 216、255 个，追赶 214、244 次。收到首包至提交的 P50/P95/P99 为 70.704/139.161/148.080 ms 和 113.632/136.437/184.012 ms，解码 P95 为 131.201、133.229 ms，图层回调间隔 P95 为 57.659、62.958 ms。两者均有明显积压，尾延迟与持续呈现未验收。HEVC 失败时模拟器选用了 c2.goldfish.hevc.decoder，成功启动后 MediaCodec 报错 14。后续按色度格式分别检查。

### 120 Hz 原屏补测

第一次仅设置模拟器启动参数 `-vsync-rate 120`。Android 内报告 120 Hz，宿主模拟器仍报告 60 Hz。12 秒原生窗口源端漏 55 个槽，帧率 53.21，间隔 P50/P95/P99 为 16.706/31.283/74.578 ms。旧版窗口源端漏 7 个槽，帧率 58.86，间隔 16.451/22.548/33.307 ms。宿主峰值 CPU 分别为 100% 和 65.92%，没有合格对照。

再次启动同一隔离 AVD，将 AVD 配置中的 `hw.lcd.vsync` 和启动参数都设置为 120，确认模拟器宿主与 SurfaceFlinger 均为 120 Hz，后者的周期为 8333333 ns。12 秒的 BA 顺序中源端均约 120 帧/秒，漏槽 0，宿主峰值 CPU 分别为 30.48% 和 34.71%。原生图层 60.00 帧/秒，间隔 16.65/17.79/18.39 ms，主进程 CPU 37.92%，PSS 56489 KiB。旧版窗口 59.84 帧/秒，间隔 16.66/18.28/19.46 ms，主进程 CPU 83.40%，PSS 96044 KiB。旧版窗口不含其他 WebView 进程。此为单组合格相对比较，两个客户端的可见输出仍只有目标刷新率的一半。

## 阶段八，区分 HEVC Main 与 Mac 的 4:4:4

本项目 Windows 的 NVDEC 路径对成功的 HEVC 输入硬性检查 8 位 4:4:4。仅检查 Android 是否列出 video/hevc 会漏掉色度限制。用 FFmpeg 的 libx265 生成同尺寸、同种子、四带一条参考链的 4:2:0 和 4:4:4 测试视频。生成工具不进入 APK。AVD 同一硬件名称下，1080p 4:2:0 解出 1224 个分带，提交 59.988 帧/秒，1080p 与 4K 的 4:4:4 在 5.1 秒内均送入 3 个完整画面后无输出。M367FC 锁屏试验中，1080p 两种色度均在输入阶段报告 6，4K 4:4:4 报告 10。该试验只证明上述环境的厂商路径未通过，无法断定所有机型的支持范围。测试后均卸载本次独立诊断包。

现在用常规解码器的 MIME、硬件、低延迟、尺寸及全色度输出声明筛选 MediaCodec。支持 H.264 硬解时，自动模式保持旧 Android 的 H.264 优先策略。只有 HEVC 可硬解而 H.264 只能软件解码时优先 HEVC，且由核心允许切到已验证可用的 H.264。强制 HEVC 必须保持同一编码。缺少所选解码器直接在联网前返回专用错误，菜单仍可调整偏好。只读联测工具支持 `--mode auto`，报告实际协商载荷 123 或 100，显式选择与实际不符直接判失败。

对缺少全色度平台解码器的设备，在可独立替换的 libhuaac.so 中一并构建 FFmpeg 的 HEVC 解码器。库名和伴随件名保留以保持交付脚本兼容。仅启用原生 AAC 和 HEVC 解码器，附带修改后的 C 适配层、许可证、完整上游源码和构建输入。FFmpeg 输出必须符合 8 位全色度、逐行、受限的宽高和每个平面的可读跨度。Rust 直接把三个未降采样平面上传到独立纹理，GLES 按帧内色彩标签处理范围、矩阵、传递函数及显示色域，再使用现有分带调度和授权显示检查。Java 不承接未压缩画面。HEVC 兼容路径在统计页标注为 FFmpeg，硬件标志为假。

离屏诊断增加每带第一条色带的颜色和相邻单像素红、蓝线检查，避免只验证解码返回成功。使用 `media-fixtures.py --hevc` 和 `probe.py --disposable-emulator emulator-5588 --cases hevc444 hevc-uhd --report android/.qa/hevc.json` 可复测；`hardware444`、`hardware444-uhd` 强制检查平台解码器，`hevc420` 为 4:2:0 对照。音频诊断现在要求完整 150 个样本。库的第一轮 x86_64 未启用手写汇编，1080p 5.1 秒提交 306 帧，提交间隔 P50/P95/P99 为 16.582/18.940/19.712 ms；4K 提交 223 帧，间隔为 22.347/25.041/26.921 ms，实际 43.725 帧/秒。两档均在排空后与送入数相符，颜色和单像素色度检查通过。4K 吞吐未通过。此时实体机已离线，兼容路径真机复测仍开放。

### 启用 x86_64 汇编并保留源码重建能力

Windows 端 Android 编译现在复用已校验的 NASM 3.02 便携归档。在本地临时目录解包，实际编译必须得到 `HAVE_X86ASM 1`。离线构建可向 `android/build-native.ps1` 同时传入 `-MakePackage`、`-NasmPackage`。后者可指定 `android/.qa/nasm-3.02-win64.zip`，仅 x86_64 编译使用。源码伴随件纳入 `native_build.py`，验证工具会逐个核对源归档、适配层、编译脚本及声明。三种 ABI 的预览 APK 已通过 DEX、资产、离线声明、源包和 16 KiB 对齐检查。

同一 x86_64 模拟器、同一四带 8 位 4:4:4 合成源的第二轮离屏测试结果如下。两次均在 5.1 秒左右结束供帧，排空后提交数等于送入数，每带颜色和单像素色度检查均通过。没有测量硬件显示扫描或局域网延迟。单次前后对照没有排除整机负载波动。

| 分辨率 | 观测窗口提交 / 排空后提交 | 提交频率 | 间隔 P50 / P95 / P99 ms | 送解至提交 P50 / P95 / P99 ms |
| --- | --- | --- | --- | --- |
| 1920×1080 | 306 / 306 | 59.976 Hz | 16.571 / 19.364 / 21.956 | 8.572 / 11.079 / 23.697 |
| 3840×2160 | 250 / 253 | 49.009 Hz | 19.682 / 22.999 / 26.773 | 58.341 / 68.405 / 81.629 |

4K 合成吞吐从上一轮 43.725 Hz 提高至 49.009 Hz，尚未达到 60 Hz。

## 阶段九，上传内存与取消

已知文件长度时，Android 在原有 I/O 线程打开内容提供方，借助 JNI 的一个 128 KiB 数组向共享核心的 `SessionControl::upload_reader` 提供数据。预读队列上限为四个 32 KiB 块。会话线程不等待文档读取，进度、完成和失败仍通过原有消息上报。提供方必须给出恰好声明的字节数并到达 EOF。用户取消或连接代次变更后，I/O 端在最长约 100 ms 的轮询周期内发现取消并退出，Android 尝试关闭输入流。实际关闭时长取决于内容提供方。未知长度的文件、图片和下载继续使用有上限的缓冲，最大值分别为 128 MiB、8 MiB 和 128 MiB。

`NativeTransferAndroidTest` 在专用模拟器中让真实 JNI 通道连接合成加密服务端。1 MiB 加 37 字节的测试文件每次最多返回 16,381 字节，上传后按同一路径下载，逐字节一致。比声明长度多或少一个字节、提供方抛出 IOException 时均返回失败并收到错误事件，之后仍能在同一会话发起下一项。提供方阻塞时取消可在两秒内返回且没有错误的上传成功事件。另用本地 TCP 监听器验证指定 HEVC 但没有可用解码器时返回 7，登录数据被清空，无连接到达。

### 对话框刚打开时的返回键

之前一次测试在打开更多菜单后立即按返回键，偶发提前断开会话。主窗口在对话框已显示但尚未获得输入焦点的时段仍可收到返回键。此时改为交给栈顶对话框执行原有取消规则。新回归在同一 UI 回调中完成显示和按键，随后等待菜单销毁、焦点恢复并核对会话仍连接。现有两步退出测试保留，`python -B android/tests/tablet.py --disposable-emulator emulator-5588 --native --report android/.qa/native-q27.json` 完成 34 项，全部通过，无跳过，耗时 84.1 秒。该组覆盖新上传和返回键用例，真实设备与真实 Mac 尚未覆盖这些边界。

### 120 Hz 直接图层

原屏直出在当前屏幕模式大于 60.6 Hz 时请求按该模式的刷新率呈现，API 35 另为桌面视图标记高刷新率类别。保持脏区触发渲染。部分更新避免 JNI 中第二次同步查询图形错误，纹理分配及每次绘制仍保留检查。

保持同一 120 Hz AVD，运行 `native_compare.py --disposable-emulator emulator-5588 --pairs 1 --seconds 12 --fps 120 --output android/.qa/std120-q27.json`。原生图层为 119.52 帧/秒，间隔 P50/P95/P99 为 8.378/10.816/11.618 ms，漏源槽 0，主进程 CPU 103.45%，PSS 57603 KiB。旧窗口为 59.92 帧/秒，间隔 16.607/18.682/19.632 ms，漏源槽 20，主进程 CPU 118.23%，PSS 96098 KiB。两者超过 50 ms 的图层间隔均为零。主机峰值 CPU 分别达到 46.83% 和 45.95%，均越过原定 40% 门槛，旧窗口另有源端抖动。这组数字显示直接图层实际可达到接近 120 Hz，不能用于判定性能优劣或通过验收。

## 阶段十，四带 HEVC 加密回环和同窗口图层采样

`lan_observe.py` 的合成服务现在支持按 DON 传送的 HEVC 单元和类型 49 分片，保留每个分带的完整 4:4:4 数据。合成回环只在宿主回环地址绑定临时 UDP 端口。真实 LAN 测试仍需要独占主机 UDP 5900 和 5901。先依照阶段七构建和安装匹配的独立包，复核原屏与指纹错误两条路径，再执行以下命令。每个报告文件必须是新文件。

```powershell
python -B android/tests/media-fixtures.py --hevc
python -B android/tests/lan_observe.py --disposable-emulator emulator-5588 --fixture --mode auto --size 1920x1080 --seconds 15 --measure-surface --measure-process --report android/.qa/rehearse-auto.json
python -B android/tests/lan_observe.py --disposable-emulator emulator-5588 --fixture --mode hevc --size 1920x1080 --seconds 15 --measure-surface --measure-process --report android/.qa/rehearse-hevc.json
```

已授权的联测替换参数和身份约束与阶段七完全相同。可将尺寸改为 `3840x2160`，时长范围 5 到 45 秒。显式选择要求载荷匹配，HEVC 为 100，H.264 为 123，自动模式按实际选择上报。`--measure-process` 每约 1.5 秒读取应用主进程 CPU、PSS、宿主 CPU、宿主 GPU 与显存总用量，范围包括仪器启动和退出。`--measure-surface` 仅用于高性能模式，按应用首次可见到窗口结束的单调时间与唯一的 SurfaceFlinger 图层匹配，保留呈现间隔和覆盖范围，不在报告中记录图层名称、进程号、原始时间戳或像素。对 TextureView 仅能观察应用窗口。跨层、采样断档和覆盖不足均标无效。`passed` 只表示只读会话和清理检查通过，需单独查看 `surface.valid`、`resources.partial`、队列积压、丢弃和尾延迟。不能以累计提交次数替代呈现帧率。

### 120 Hz AVD 上的演练记录

原屏、身份不符、自动 AVC 和指定 HEVC 均在加密回环上实际走通。早期一轮在打开 Android FIFO 读端前，写端可按读写方式独立打开并退出，仪器等到超时，实际接受 TCP 次数为零。写端改为只追加写并等待读端，验证打开的描述符仍为 FIFO 后才传送测试数据。之后身份不符两次、原屏和 HEVC 复试均通过。所有演练清除临时目录和独占映射。Python 模拟与回环单测 209 项通过，不能代替应用仪器测试。

冷启动同一专用 AVD 后，以 60 帧/秒的 1080p 合成源分别运行两个 12 秒窗口。显示统计只纳入相应窗口，提交计数为当前解码器启动后的总计，含窗口前的首帧。两者均走加密会话，媒体拒包、组帧停顿、解码错误、音频队列丢弃和重议次数均为零。未向服务端产生按键、指针、手势或剪贴板内容。

| 模式 | 累计提交 | 可见图层 | 实际 Hz | 图层间隔 P50 / P95 / P99 ms | 超过 50 ms | 首包到提交 P50 / P95 / P99 ms | 主进程 CPU 中位 / PSS 中位 KiB |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 自动 H.264 单带，硬件标志真 | 729 | SurfaceView | 56.11 | 16.902 / 32.443 / 34.812 | 2 | 33.857 / 51.464 / 53.675 | 85.67% / 51325 |
| HEVC 四带，FFmpeg 4:4:4 | 734 | TextureView 窗口 | 29.29 | 33.365 / 66.292 / 68.170 | 27 | 23.424 / 41.586 / 45.561 | 138.52% / 65164 |

两轮分别采到宿主 CPU 峰值 42.54% 和 55.92%，GPU 峰值 16% 和 23%，显存总占用峰值 4596 和 4099 MiB。宿主负载较高、编码及合成工作量不同，不能视为新旧 A/B。可见窗口未稳定达到目标，尤其 HEVC 提交与可见呈现相差较大，必须继续检查图层节奏。

其他失败也保留。4K HEVC 合成回环中，服务端累计发出 224 帧，收端收到 36243 个视频包，四次协商，未完成采样。一次长开 AVD 的 1080p 自动 AVC 演练中，5 秒仅提交 17 帧，音频队列丢弃 195 帧，宿主 CPU 峰值达 96.73%。其余几次短窗口也出现积压。一次冷启动后缓解，尚不能判明是宿主争用、模拟器退化或应用资源泄漏。4K HEVC 持续解码、应用重复连接与长时稳定性均无通过结论。

## 阶段十一，按块下载与未知长度上传

`SessionControl::download_writer` 可将已验证的数据叉送入临时文件，Android 现在按连接代次、操作批次和核心的 `DownloadToken` 三重匹配后取回句柄。零字节文件有独立的完成事件。临时路径在应用私有缓存下随机产生，不使用远端路径片段。Rust 独占新建文件并在写入前立即移除路径，已有文件会使操作失败。下载成功后，在 Android 内容写入线程复核临时文件实际长度并回到开头。复用单个 JNI 字节数组和一个 128 KiB Rust 缓冲写入原有受控保存流程。传输失败、取消、断线和进程退出都会关闭匿名文件的句柄。未知长度上传在同一类临时文件中核对实际总数，按同一 128 MiB 上限使用分块上传。图片准备结束后再次核对剪贴板代次。已知长度上传和普通图片不增加磁盘中转。

共享下载器的预写队列上限为 16 MiB，临时文件和最终目标在保存期间仍各占一份磁盘空间。原有文件名、路径、批次和字节检查不变。Windows 主机上执行 `cargo test --offline --locked --manifest-path android/relay/Cargo.toml --no-default-features` 通过 20 项。追加 `cargo clippy --offline --locked --manifest-path android/relay/Cargo.toml --no-default-features --tests --no-deps -- -D warnings` 无警告。主机测试检查原有文件保护、零长度、跨块读取、短文件、输出失败、废弃批次和仅可取回一次。应用仪器用例已加入相应的已知与未知长度加密往返，下一轮 Android 构建后验证。

## 阶段十二，局域网 Mac 至 120 Hz Android 模拟器

本轮是实机 Mac 发送、Windows 主机转发、专用离线模拟器接收的只读观察。局域网数据经过主机及 ADB 隧道，保留应用原本的认证、加密和 SRTP 验证。测试没有真实 Android 设备、输入、麦克风、外放、剪贴板或文件交换。采样期间没有屏幕录制。两种编码采用不同的解码和显示路径，桌面内容来自实时会话。此矩阵用于观察版本内的稳定性和瓶颈，不作新旧性能 A/B。

[逐轮脱敏 CSV](../../android/tests/results/avd-lan-q28.csv) 固定保存 13 轮、两份 APK 的完整 SHA-256 和每份原报告的 SHA-256。APK 摘要前缀分别是 `9c76dce5` 与 `1a00069b`。相同顺序获取带图层及进程采样的只读报告后可复算。输出路径必须为新文件。报告只保留预先列出的状态、数值和哈希。空白表示无法取得该值。

```powershell
$runs = 6..18 | ForEach-Object { ".work/avd-live-$_.json" }
python -B android/tests/lan_summary.py --first 6 --output android/.qa/lan-q28.csv @runs
python -B -m unittest android.tests.test_lan_summary
```

6 至 9 按 1080p 和 4K 各测 HEVC、自动，10 至 13 反序。14 至 17 用同一顺序把可见窗口延长到 45 秒。18 单独重测第 16 轮的配置。自动模式均选择 H.264 单带，MediaCodec 报告硬件标志真且无低延迟标志。主机模拟器的启动日志出现 CUDA H.264 解码器和 GPU 纹理初始化成功的记录。这仅证实该环境具备初始化路径，不能逐帧推断硬件利用率。指定 HEVC 均走 FFmpeg 软件解码、四带 4:4:4 和 OpenGL ES 合成。

| 轮次 | 模式 | 请求秒 | 首显 ms | 解码单元 | 应用提交 | 图层呈现 | 图层 Hz | 图层间隔 P50 / P95 / P99 ms | 超过 50 ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| 6 | HEVC 1080p | 15 | 2777 | 1154 | 920 | 384 | 25.51 | 33.735 / 68.227 / 101.494 | 62 |
| 7 | 自动 1080p | 15 | 2749 | 879 | 636 | 305 | 20.50 | 49.774 / 115.909 / 133.445 | 129 |
| 8 | HEVC 4K | 15 | 3013 | 2169 | 872 | 523 | 34.90 | 18.511 / 51.789 / 77.753 | 70 |
| 9 | 自动 4K | 15 | 1938 | 869 | 616 | 293 | 19.67 | 49.789 / 117.513 / 143.555 | 136 |
| 10 | 自动 4K | 15 | 2804 | 868 | 605 | 305 | 20.30 | 49.863 / 114.781 / 134.308 | 140 |
| 11 | HEVC 4K | 15 | 1872 | 2243 | 837 | 510 | 33.94 | 18.243 / 52.096 / 84.202 | 65 |
| 12 | 自动 1080p | 15 | 1695 | 874 | 637 | 315 | 21.26 | 49.537 / 116.852 / 133.543 | 137 |
| 13 | HEVC 1080p | 15 | 1641 | 1271 | 924 | 392 | 26.07 | 34.049 / 67.967 / 101.877 | 41 |
| 14 | HEVC 1080p | 45 | 1684 | 3256 | 2723 | 1202 | 26.69 | 33.426 / 67.580 / 101.147 | 165 |
| 15 | 自动 1080p | 45 | 1946 | 2605 | 1892 | 925 | 20.52 | 49.768 / 115.834 / 136.926 | 409 |
| 16 | HEVC 4K，中断 | 45 | 1807 | 3554 | 1401 | — | — | — | — |
| 17 | 自动 4K | 45 | 3608 | 2589 | 1848 | 911 | 20.30 | 49.752 / 117.240 / 140.804 | 409 |
| 18 | HEVC 4K，重测 | 45 | 1825 | 6303 | 2641 | 1268 | 28.16 | 33.852 / 67.058 / 85.328 | 163 |

时间与计数的边界如下。

* 首显从建立测试路由前开始，包括测试 Activity 启动、连接、认证和放置确认。解码和提交记本代累计值，含可见窗口开始前的帧。四带允许稀疏更新，未变化的分带继续显示此前的完整纹理。一个解码单元不能直接等同于一次画面提交。
* H.264 匹配唯一的 SurfaceView BLAST 图层。HEVC 的 TextureView 只能匹配该 Activity 主窗口。计数读取 `dumpsys SurfaceFlinger --latency` 第二列，去除无效值和重复时间，要求同一图层、轮询间历史重叠且窗口两端累计缺口不超过 500 ms。12 次有效采样所有刷新周期均为 8,333,333 ns。Hz 取呈现间隔数除以首尾时间差。图层间隔包含可能的静态画面，主窗口还可能含 UI 刷新。没有抓取像素，无法据此区分独立画面或证明物理面板扫描、Mac 采集到呈现的总延迟。
* `drops` 合并参考解码、迟到分带、被取代的输出及首次关键帧前丢弃。13 轮关键帧前丢弃均为零。第 6 轮 8 次中 5 次仅作参考，另 3 次来自迟到或取代。第 16 轮 384 次中 352 次仅作参考。旧观察器没有拆分另外两种原因。自动模式 6 轮的丢弃均来自仅作参考的解码。这些计数属于媒体单元，不能换算为源帧丢失率。
* 解码和首包到提交的分位数来自最后一次统计时最近 120 个相应样本。前者含提交到解码反馈的排队，软件 HEVC 还含纹理上传。后者至应用提交回执为止。图层间隔按完整有效窗口统计。主进程 CPU 用单核为 100% 计量，PSS 与宿主资源采样范围含仪器启停。GPU、显存是全宿主总值。Graphics PSS 为零，无法从中分摊应用显存。

| 轮次 | 参考解码 / drops | 解码 P95 ms | 首包到提交 P50 / P95 / P99 ms | 应用 CPU 中位 % / PSS 中位 KiB | 宿主 CPU / GPU 峰值 % | 宿主显存峰值 MiB |
| --- | ---: | ---: | --- | --- | --- | ---: |
| 14 | 4 / 4 | 8.927 | 12.546 / 50.211 / 54.492 | 59.917 / 94984 | 33.544 / 11 | 3227 |
| 15 | 704 / 704 | 140.744 | 80.684 / 145.143 / 177.913 | 76.218 / 53225 | 47.843 / 12 | 3743 |
| 16，中断 | 352 / 384 | 70.269 | 50.249 / 87.776 / 100.419 | 150.121 / 221053 | 47.356 / 29 | 3491 |
| 17 | 732 / 732 | 151.705 | 117.331 / 189.065 / 196.997 | 80.401 / 78111 | 35.746 / 18 | 4233 |
| 18 | 272 / 298 | 39.211 | 38.400 / 73.489 / 75.711 | 144.635 / 221507 | 62.779 / 21 | 3477 |

第 16 轮运行共 27,852 ms，首显后约 25 秒中断。最后状态 `stage=sample`、`sessionCode=-1`、`streaming=false`、`sampleVisible=false`，解码输入与输出均 3554，音频 2530。进程采样 1 次读取失败，未取得完整图层窗口，故保留空值。采样时的会话线程仍在运行。可能路径包括显示授权被收回、会话恢复引发画面隐藏，或其他监测失败。现有聚合不足以区分。第 18 轮完整跑满 45 秒，不能抵消第 16 轮的中断。

13 次均清除测试用临时目录和反向映射。收到的媒体统计中网络丢失、拒包、组帧停顿、解码错误、音频错误、音频补偿及音频队列丢弃均为零。合计解码 32,647 个音频单元，输出使用静默接收器，没有验证播放时钟或音画同步。12 次会话完整结束。自动 AVC 的 45 秒窗口中，提交数约为图层呈现的两倍，解码排队和可见间隔尾部仍高。HEVC 的窗口合成同样存在大量超过 50 ms 的间隔。后续分别验证有界的呈现提示、TextureView 刷新率请求和 CPU 解码与上传重叠。稳定性、真实设备和性能验收均开放。

### 高性能模式同条件对照工具

`android/tests/hp_compare.py` 对同一个专用离线 `HuNativeQA` 设备交替执行 A 与 B。A 使用从 `0dfb136` 原始源码构建的未修改调试 APK 和配套测试包，B 使用当前独立调试 APK 及测试包。该对照不能代表商店签名的正式包。程序逐轮复核已安装 APK 与指定的本地文件 SHA-256、媒体源摘要、发送器摘要、模拟器 API、ABI、尺寸、密度及 WebView 版本。前后均要求测试映射为空。每次测量都进入新进程，完成资源、UDP、源端抖动和应用窗口检查后记录结果。使用 `--legacy` 指定冻结基线的 `android/app/build/outputs/apk` 路径，`--native` 默认使用当前构建输出。只支持已安装的专用测试应用。

```powershell
python -B android/tests/hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --size 1920x1080 --output android/.qa/hp-ab-hd.json
python -B android/tests/hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --size 3840x2160 --output android/.qa/hp-ab-uhd.json
```

旧测试工具将虚拟桌面请求写死为 `1920x1080@1`。两端发出相同的请求，合成服务按参数应答并传送 1080p 或 4K 媒体。每一个测量窗口都复核解码栅格尺寸、单带、MediaCodec、SurfaceView 实际图层和 AudioTrack。此处 4K 验证传输和播放，真 Mac 的 4K 虚拟桌面协商另测。保留每窗口提交至少 58 Hz、图层至少 55 Hz、无超过 50 ms 的间隔、无重议或 UDP 接收缓冲错误的条件。额外排除音频欠载、非预期图层、资源记录不全、源端音视频发送间隔峰值达到 25 ms、宿主 CPU 峰值超过 40% 或一对试验宿主 CPU 中位相差超过 5 个百分点等情况。任一窗口未满足条件时，保留两侧原始计数并禁止输出该对的差值。程序退出码为非零。对照成立仍须独立复核每项指标和长期稳定性。

## 阶段十三，分离 CPU 解码与纹理上传

HEVC 兼容解码器增加按需启用的有界工作线程。内联路径继续作为发布前的默认值。并行路径把共享核心中的压缩字节移交给同一 Rust 进程内的有序工作线程。FFmpeg 的 `av_frame_move_ref` 保持平面引用，直到拥有 EGL 上下文的线程完成三个纹理上传或按共享队列指令退休该输出。已解码像素不会交给 Java。最多悬挂两份输入，另受 GPU 可用槽数限制。关闭或重配会终止输入并回收输出。原 v1 外部替换库没有新增可选符号时仍可使用内联路径。默认路径选择、分辨率、色度和认证前显示限制保持不变。

三 ABI 联合重建后，`app-preview.apk`、调试 APK 和独立离屏诊断 APK 的 SHA-256 前缀分别为 `368a3cc830b9cebd`、`4f32aad8087484d2`、`ae9992a0d679299a`。只读测试 APK 为 `78e880fe88deda5b`，FFmpeg 源包为 `ec38adeb86c92da1`。本轮曾在诊断包打好后重新链接 JNI，检查发现其三个 ABI 里的 Rust 库均过期。重建后再测试，并将逐项核对六个 .so 的摘要、拒绝缺失和额外文件加入 `android/build-native.ps1` 与 `probe.py`。主调试包和预览包也要通过同一组构建输入核对。

该构建的 Kotlin 单元测试通过 213 项，Rust 中继单元测试通过 20 项，原生模拟器集成套件通过 35 项、跳过 0 项，耗时 106.6 秒。新增的解码生命周期测试在 12 轮启动中分别覆盖未消费输出、仍由调用者持有的帧、两个输入名额已满、错误纹理、竞争式打开、重复关闭及再次内联打开。集成检查也走过分块文件、已知和未知长度、取消和过期令牌。测试素材为本地生成，测试 APK 与诊断 APK 独立安装。

### 明确验证 Display P3

既有 4K HEVC 样本的 CICP 是 2、2、1 和有限范围，验证色度与几何，无法证明 Display P3。新建 640×384、四带 8 位无损 4:4:4 的样本。编码前设置 YUV 范围和色标，并显式设置 x265 VUI。生成脚本用 ffprobe 核对码流，另用 FFmpeg 回读前四个单元，确保中心 YUV 样点精确为 140、125、100。此轮样本 SHA-256 为 `58472e7a2b36d43ea742dfaedcef3393c6682e5cb05b7c0baeef725bba69274f`。第一版生成器曾在源端隐式变换颜色，校验立即拒绝该样本。

```powershell
python -B android/tests/media-fixtures.py --hevc-p3
./android/build-native.ps1 -Offline -ReuseAac -IncludeTests -IncludeProbe -IncludeObserver
python -B android/tests/tablet.py --native --disposable-emulator emulator-5588 --report android/.qa/integration.json
python -B android/tests/probe.py --disposable-emulator emulator-5588 --cases inline444-p3 parallel444-p3 --report android/.qa/p3.json
```

测试前需按前文步骤安装本次主调试 APK 和配套测试 APK。`-ReuseAac` 仅用于已构建本次解码适配器及其可替换源包的工作区。首次构建应省略此参数。

专用 x86_64 API 35 模拟器的两次离屏测试各送入 306 个画面，提交 306，离屏纹理取得 305。解码 1224 个单元，每个单元均核对 CICP 12、13、1 和有限范围。四带各自的色标、相邻单像素红蓝线、中心 Display P3 转至 sRGB 后的 RGB 69、162、137 各通道误差不超过 3 均通过。解码和释放错误皆为零，独立 APK 复核摘要后已移除。

| 路径 | 提交 Hz | 送入至提交 P50 / P95 / P99 ms | 提交间隔 P50 / P95 / P99 ms |
| --- | ---: | --- | --- |
| 内联 | 59.976 | 2.756 / 4.435 / 14.274 | 16.602 / 18.626 / 22.660 |
| 并行 | 59.988 | 2.788 / 3.687 / 15.422 | 16.617 / 18.712 / 20.176 |

该轮只验证离屏功能。小尺寸、单次、无物理显示器的结果不支持默认开启并行路径，仍需测试 4K、多次交替、重配、交互延迟、真实终端和广色域屏幕。

### 只读连续性与故障归因

只读观察器从上轮 4K 提前退出中增加了首个失败原因和发生时间，保存中断至采样开始的间隔、视频控制状态、隐藏次数和原因、调度器停止次数、转发错误、线程退出、解码器启停和释放错误。所有记录为固定数字或布尔值，不保存来自会话的任意文本。第 16 轮原数据无法回填这些原因，用新版导出工具重新计算 6 至 18 轮仍与冻结 CSV 逐字节一致。

| 字段 | 值的含义 |
| --- | --- |
| `failureCode` | 0 无首错，1 画面隐藏，2 音频中断，3 原屏 GLES，4 高性能意外回到原屏，5 会话结束，6 转发失败，7 意外取得写权限，8 首次显示超时 |
| `holdReason` | 0 未暂停，1 已提交画面被控制层拒绝，2 位置确认被拒绝，3 会话要求暂停 |
| `videoStarts` / `videoEnds` | 成功的高性能样本必须两者相等且大于零 |
| `mediaThreads` / `releaseErrors` | 成功退出要求残留媒体线程和资源释放错误均为零 |

仅在只读调试 APK 使用 `--variant baseline`、`cadence`、`parallel` 或 `combined` 切换实验。首项保持当前行为。`cadence` 针对单带输出，输入事件后 500 ms 内禁止新增的呈现时间提示，其他时间上限为 8.33 ms。分带输出改为同时请求活动窗口刷新率。`parallel` 只在显式 HEVC 且确实选中软件解码时记录为有效。`combined` 同时启用两者。报告要求实验配置与运行路径完全相符。只读工具本身不产生输入，交互延迟须另测。

## 阶段十四，启动授权、显示器和剪贴板

原版 Android 在 `android/viewer/bootstrap.js` 建立宿主通信，`Viewer.kt` 固定会话类型、编解码器、加密与重连选项。`vendor/viewer/ard.html` 的虚拟屏要求、显式 HEVC 限制和唯一主屏自动选择也适用。新实现把协议终态与网络断开分开，任何显示、输入、剪贴板许可仍由当前连接的 Rust 会话决定。重试不会改写保存的设备配置。

| 条件 | 对应的 Android 行为 |
| --- | --- |
| 加密虚拟屏仍在准备，初次等待 Message 1 达 5 秒 | 符合共享核心的等待条件时再等 5 秒。仍超时，仅在用户允许、此前无重试且尚未开始串流时，等待至少 6 秒再用原参数连接一次 |
| 显式 HEVC 4:4:4 | 上述启动超时可重试一次，普通失败停止。禁止切换到 H.264 或普通 RFB |
| 已获虚拟登录授权的 H.264 或自动模式 | 核心允许时可在同一加密连接恢复普通虚拟屏。高性能协商失败或开始串流后不足 60 秒即断线时，后续重连可重新申请普通虚拟屏并提示用户 |
| 只有高性能虚拟画面已确认，未获独立虚拟登录授权 | 纯网络断开仍可按原高性能配置重连，不能据此申请普通虚拟屏。明确拒绝虚拟显示时终止 |
| 主机身份、认证、远端主动结束 | 保留原有分类和终止行为，不计作启动等待超时 |
| 显示列表变动 | 首次多屏且主屏唯一时自动选择，按共享核心的帧缓冲坐标排序，界面最多 32 项。菜单选择带上当时看到的屏幕 ID 及会话代号，单屏不显示切换菜单 |
| 剪贴板回复归属不明 | 已失效请求的回复丢弃，按未决票据、焦点、读权限和原截止时间再核验，最多延迟 160 ms 补查一次，保持回复顺序。不会重发 Finder 快捷键 |

在同一台离线测试模拟器上可单独跑以下测试。六组高性能启动条件由真实加密 TCP 回环模拟。第七项通过 Kotlin 菜单切屏，用实际图层像素和服务端收到的选择序列交叉检查。序列为主屏 31、左屏 50、换号后的 150、右屏 142、拔掉左屏后回到主屏 231 和全部显示器。原来右屏是第二个副屏，新列表只有一个副屏，依照 v0.3.5 的排序规则回到唯一主屏。点击旧菜单的第二行不可误切到新位置的 242。完整原生套件也运行这些用例。

```powershell
python -B android/tests/native_startup.py --disposable-emulator emulator-5588 --report android/.qa/startup.json
python -B android/tests/tablet.py --disposable-emulator emulator-5588 --native --report android/.qa/full.json
```

### 音画同步的证据边界

`--sender-reports` 让合成源每秒为各路发送经过 SRTCP 认证的发送者报告。音频时钟 48 kHz、视频时钟 24 kHz，共用一个测试时基，AAC-ELD 内容为静音。默认对照输入保持原有时间戳和流量。双方都必须收到可信报告并成功映射媒体单元，才算通过时钟关联检查。

只有直接输出到 SurfaceView 的单带调试会话，在双方报告有效后才附加采样。MediaCodec 的帧呈现时间与 AudioTrack 的 AudioTimestamp 对齐。通过设备已接受的 PCM 帧位置追溯到同一批原始音频，最多回推 10 ms，不计补静音、拼接变速、超出环形缓冲、过期或乱序时间戳。采样不跨协商代号，重开音轨时清空待匹配项。两端观测时间相隔超过 200 ms 不配对，同一个输出在同一序列内最多使用一次。

* `avPairs` 是实际配对总数。`avSignedP50Ms` 为有符号偏差中位数，正值表示视频相对更晚。`avP50Ms`、`avP95Ms`、`avP99Ms` 为最近最多 600 对的绝对偏差。
* `avHead*` 使用读取播放头时的本地时间估算，单独列出。`--require-output-timestamps` 不接受播放头估算替代 AudioTimestamp。没有样本时不输出分位数。
* 这些都是 Android 输出接口的时间证据，无法测量物理屏幕扫描、扬声器发声或 Mac 采集的绝对端到端延迟。只读联测的离屏音频接收器没有 AudioTrack。四带拼接未取得逐帧有效显示时间，不能从 EGL 提交推断音画同步。

```powershell
python -B android/tests/tablet.py --disposable-emulator emulator-5588 --native --media-only --media-cycles 1 --media-windows 2 --sender-reports --require-output-timestamps --report android/.qa/output-clocks.json
```

### 离线交替对照

`hp_compare.py` 用冻结的旧 APK 和当前原生 APK 对比同一 H.264 输入。`variant_compare.py` 在同一对原生应用和观察器 APK 上切换两种渲染配置，限专用离线 AVD 和合成输入。第二项会校验素材及 APK 摘要、分辨率、分带数、实际渲染路径、资源计数和逐轮图层采样。保留每次采样和不通过的原因。缺项、超出负载限制、源发送抖动或不满足图层门槛的配对不计算效果差值。只读采样无法验收实际键鼠响应或物理刷新。

`planes` 是 HEVC 兼容解码的附加实验，保留各带的原始 4:4:4 平面纹理。需要覆盖整帧、稀疏更新、尺寸变化、显示暂停、色彩和内存验证。现有预览默认不启用分散呈现、解码并行和保留平面纹理。

```powershell
python -B android/tests/hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --size 1920x1080 --output android/.qa/hp-pair.json
python -B android/tests/variant_compare.py --disposable-emulator emulator-5588 --refresh 120 --mode auto --b cadence --seconds 12 --output android/.qa/avc-cadence
python -B android/tests/variant_compare.py --disposable-emulator emulator-5588 --refresh 120 --mode hevc --a combined --b planes --seconds 12 --output android/.qa/hevc-planes
```

本阶段在 Windows 4K 长测期间仅运行了低负载的报告判定和输入格式单元测试。新增 Android 代码、真实 JNI 关联、图层输出和设备套件待后续独立窗口验证。

### 复现旧版和隔离升级

仅在还没有旧版对照目录的工作树运行第一段。需要能找到 `0dfb136` 提交的 Git 仓库。使用 Android SDK 35、NDK 28 以上、JDK 17、Rust Android 目标、cargo-ndk、Python 3.11 以上和带 x264 的 FFmpeg。离线参数要求事先准备 Gradle 和 Cargo 缓存。命令从仓库根目录的独立 PowerShell 7.4 会话运行，只构建测试应用，不读取发行签名参数。

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$env:Path = $env:Path.Replace([string][char]34, '')
$env:HU_SIGN_FILE = $null
if ((Test-Path android/.qa/baseline) -or (Test-Path android/.qa/old-android.zip)) { throw 'Keep the existing baseline' }
New-Item -Type Directory -Path android/.qa -Force | Out-Null
git archive --format=zip -o android/.qa/old-android.zip 0dfb1360cb3dd5ba250bfcfbf1b7697fd36c419d -- android crates/ard-core crates/ard-resolve crates/macdesk-studio/src/srtp.rs tools/native_build.py vendor/viewer build.ps1 Cargo.toml
[IO.Compression.ZipFile]::ExtractToDirectory("$PWD/android/.qa/old-android.zip", "$PWD/android/.qa/baseline")
Remove-Item -LiteralPath android/.qa/old-android.zip
Push-Location android/.qa/baseline/android
try {
    ./build-relay.ps1 -Abi x86_64 -Offline
    python -B tests/media-fixtures.py --tablet
    ./gradlew.bat --offline --no-daemon --console=plain :app:assembleDebug :app:assembleDebugAndroidTest
} finally { Pop-Location }
```

常规 A/B 需要在专用空白 AVD 安装两组各自的调试包和测试包。旧组为归档目录的 `app/build/outputs/apk`，原生组为 `android/app/build/native/outputs/apk`。使用 `hp_summary.py` 按采样顺序输出 CSV，每一行保留一次图层观测。资源用量取自整轮进程采样，多个窗口共用同一组值。脚本重算每个配对，拒绝手动改写的通过状态。

在同一台 AVD 上，另用 `native_upgrade.py` 为两个版本构建相同的独立测试包名。安装前确认该包和测试包均不存在，录入四组虚构资料、偏好、合成登录内容及测试信任记录，随后原地升级并复查。身份与旧记录冲突时要在提交登录前终止，对端恢复后应能再次显示。脚本仅清理自身安装且摘要匹配的包。该用例未覆盖实际发行签名、商店升级或用户设备的 Keystore。

```powershell
python -B android/tests/hp_summary.py --output android/.qa/hp-pair.csv android/.qa/hp-pair.json
python -B android/tests/native_upgrade.py --build-only
python -B android/tests/native_upgrade.py --disposable-emulator emulator-5588 --report android/.qa/upgrade.json
python -B android/tests/large_exchange.py --disposable-emulator emulator-5588 --report android/.qa/large.json
```

最后一个命令独立验证 128 MiB 上限。Kotlin 非定位输入流有意分拆读取，超过限制一个字节时不得读取。合成对端按顺序核对每个上传块，再逐块生成回传内容。应用将完整的匿名临时文件导出至摘要接收器，复核长度、SHA-256、一次性领取和路径清理。报告中的 RSS 和历史驻留峰值来自测试进程的 `/proc/self/status`，PSS 和原生已分配字节来自 Android Debug。各阶段数值包含 instrumentation、本地文件系统及会话负荷，不能代表云端文档服务、磁盘满、用户授权或落盘持久性。

### 画中画与虚拟屏尺寸

对照 `ardSetMini` 和 `ardFollowResize` 后补入画中画过渡处理。进入小窗或转入后台时取消跟随请求，在小窗内重连沿用先前的远程尺寸。退出时等待窗口稳定 250 ms，先保留远端当前模式，后续手动调整再恢复跟随。HP 模式以共享 `DisplayRequest.changed_from` 判定，普通尺寸沿用 24 点阈值，原像素匹配时保留每次有效像素变化。固定尺寸不参加。该状态机覆盖的是窗口尺寸协商，实体机画中画动画、来回切换和厂商分屏还需独立检查。
