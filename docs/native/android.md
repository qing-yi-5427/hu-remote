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
