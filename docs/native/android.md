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

原生 JNI 的连接线程直接复用 [Rust 双栈连接逻辑](windows.md#地址与身份选择)。仍优先本次 NSD 结果，保留 IPv6 接口、备用地址的画质规则与 SSH 触发条件。以 `cargo tree --locked --target aarch64-linux-android -e normal --no-default-features` 去重核对，q42 到本次的运行时依赖图从 84 项减至 81 项，不再依赖 Tokio。旧版保留 118 项。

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
| 显式 HEVC 4:4:4 | 启动超时可重试一次，已确认画面后的传输中断可按原格式重连。禁止切换到 H.264 或普通 RFB |
| 已获虚拟登录授权的 H.264 或自动模式 | 第一次播放中断后先保持高性能。首帧前中断、收到媒体故障或重试后不足 60 秒再次中断，依设置和授权决定是否改用普通虚拟屏，见[两端恢复规则](windows.md#播放中断后的首次高性能重连) |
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

仅在还没有旧版对照目录的工作树运行第一段。需要能找到 `7818605`（v0.3.6）的 Git 仓库。此前按 `0dfb136` 录制的对照数据仍属 v0.3.5。使用 Android SDK 35、NDK 28 以上、JDK 17、Rust Android 目标、cargo-ndk、Python 3.11 以上和带 x264 的 FFmpeg。离线参数要求事先准备 Gradle 和 Cargo 缓存。命令从仓库根目录的独立 PowerShell 7.4 会话运行，只构建测试应用，不读取发行签名参数。

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$env:Path = $env:Path.Replace([string][char]34, '')
$env:HU_SIGN_FILE = $null
if ((Test-Path android/.qa/baseline) -or (Test-Path android/.qa/old-android.zip)) { throw 'Keep the existing baseline' }
New-Item -Type Directory -Path android/.qa -Force | Out-Null
git archive --format=zip -o android/.qa/old-android.zip 78186050ba9ba6073c9d7f92a2ed0d505c7b11d0 -- android crates/ard-core crates/ard-resolve crates/macdesk-studio/src/srtp.rs tools/native_build.py vendor/viewer build.ps1 Cargo.toml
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

## 阶段十五，冻结 APK 的交替实验

2026-12-28 18:12–18:26 UTC。使用上述 q30 版和 0dfb136 归档调试版。Android 15 x86_64 专用模拟器，六个虚拟 CPU，3584 MiB 内存，2160×1440，系统周期 8333333 ns，宿主 NVIDIA，飞行模式，无快照、主机音频和外部网络。每批按 B、A、A、B 交替。每轮核对 APK 摘要，旧版 WebView 版本和源文件摘要在同批保持一致。未连接手机或 Mac。当前不能给出通过性能验收或提升百分比的结论。

### 原生与归档调试包

[逐窗口数据](../../android/tests/results/avd-hp-q30.csv) 共 12 轮、24 行，空白表示该窗口未取得样本。A 为旧版，B 为原生。使用相同加密 H.264 单流、AAC-ELD 静音及 Android 端口桥，向合成对端发同样的 1080p 桌面请求，对端按批次返回 1080p 或 4K 数据。每轮在新进程内取两个约 5.3 秒的稳定窗口。三批六对均未通过完整对照条件。进程 CPU 以一个逻辑核为 100%，未包含旧版额外 WebView 进程。GPU、显存和主机 CPU 是整机数值，不能归因到某一应用。

| 批次 | 两侧实际情况 | 失败或限制 |
| --- | --- | --- |
| 1，1080p | A 图层 6.92–9.82 Hz，B 提交 3.7 和 4.4 Hz，均发生音频欠载 | AVD 自开机约 7111 秒。B 两轮都只取得第一窗，首轮图层有效覆盖不足。宿主 CPU 峰值 42.35–54.15%。没有持续活动会话的证据，不能把开机时长当作串流时长。 |
| 2，1080p | 保留应用及数据，冷启动同一 AVD。A 图层 51.99–55.38 Hz，B 图层 54.43–59.06 Hz。四轮功能均通过 | A 两轮均出现超过 50 ms 的间隔。B 第一轮通过全部单轮门槛，图层 P50/P95/P99 分别为 16.76/26.11/34.29 和 16.73/23.76/32.78 ms。末轮第二窗 54.43 Hz，低于 55 Hz。冷启后状态明显变化，原因尚未定论。 |
| 3，4K | A 图层 53.23–55.67 Hz，B 图层 53.63–59.47 Hz。前两轮功能失败，后两轮通过 | 模拟器全机 UDP 接收缓冲溢出累计增量依次为 55、31、241、0，前三轮均重协商。B 末轮拒包及解码错误均为 0，第二窗图层 53.63 Hz。四轮宿主峰值均超过 40%。 |

`/proc/sys/net/core/rmem_max` 为 262144 字节。本次没有修改系统参数。仅凭全机 UDP 计数不能定位到某个进程。后续可以分别保留原始突发和显式分组两份报告。分组是为了隔离 ADB 桥、客体 UDP 和接收处理能力，默认输入不变。指定 8000 时，大帧按顺序分组，首组最多提前 8 ms，末包保留原有目标时刻，发送过程中继续处理音频与反馈。所有编码数据和原有门槛保持不变，报告独立标注条件，严禁混合比较。

```powershell
python -B android/tests/hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --size 3840x2160 --output android/.qa/uhd-original.json
python -B android/tests/hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --size 3840x2160 --video-burst-us 8000 --output android/.qa/uhd-paced.json
python -B android/tests/hp_summary.py --output android/.qa/uhd-windows.csv android/.qa/uhd-original.json android/.qa/uhd-paced.json
```

### 同一原生 APK 的渲染实验

[逐轮数据](../../android/tests/results/avd-render-q30.csv) 共 28 轮。用观察器重放相同合成数据，采样请求 12 秒，音频流仅在后台接收。16 轮完成观察，9 轮在采样时中断，3 轮在连接前的管道阶段失败。14 对均未通过对照条件。完整原始报告可用 `python -B android/tests/variant_summary.py --output android/.qa/render.csv android/.qa/avc-cadence android/.qa/hevc-planes` 按批次重算。此表内的成对区间只用于定位问题。

| 批次 | A 与 B | 观察结果 |
| --- | --- | --- |
| 1 | 1080p 自动 AVC，默认与分散呈现 | A 图层 55.24、57.29 Hz，B 图层 51.47、52.65 Hz。B 只触发 9、5 次分散呈现。未发现启用依据。 |
| 2 | 1080p HEVC 4:4:4，串行与并行 | A 图层 31.54、35.92 Hz，B 图层 52.67、51.43 Hz。各轮均低于 55 Hz 且宿主峰值超过 40%。 |
| 3 | 4K HEVC 4:4:4，串行与并行 | 四轮均在采样中断。第一轮发生 4 次解码错误，最后错误 5 对应待解码积压保护。另三轮观察到会话结束或隐藏，不能推定原因相同。 |
| 4 和 7 | 1080p HEVC，并行与并行加分散呈现 | 第一批最后一轮管道超时。修正管道后复跑四轮均进入媒体且完成采样，图层 38.97–53.23 Hz。 |
| 5 和 6 | 4K 自动 AVC，默认与分散呈现 | 第五批两次管道超时、两次隐藏。第六批均进入媒体，仍有三次隐藏，完成的一次为 38.48 Hz，宿主负载超限。第六批后段发生 Git 自动打包，不用于性能判断。 |

观察器此前通过 Windows 的 `adb shell -T` 标准输入传送定长二进制块。独立的 160 字节合成输入在 0x1A 处被截成 26 或 15 字节，CRLF 模式变成 80 字节。现改用单行 ASCII 经标准输入传送，Android 端仅在核实为临时 FIFO 的描述符上解码。三组字节的设备端摘要均匹配。三组包含问题字节的错误身份演练均在登录前拒绝并完成清理。没有把数据写到命令行或普通文件。

### HEVC 四带离屏诊断

同一 q30 诊断包，合成 8 位 4:4:4，约 5.1 秒后停止送帧，再核对全部排空。均为软件解码。四带标记均通过，独立诊断包在测试后移除。此结果只覆盖解码和离屏合成，不含网络、可见图层或音频。4K 两种模式都未持续达到 60 Hz。

| 输入和路径 | 窗口内提交数 / 排空后总数 | 窗口 Hz | 提交间隔 P50/P95/P99，ms | 送入至提交 P50/P95/P99，ms |
| --- | --- | --- | --- | --- |
| 1080p 串行 | 306 / 306 | 59.976 | 16.680 / 19.278 / 20.479 | 8.064 / 12.076 / 43.102 |
| 1080p 并行 | 306 / 306 | 59.988 | 16.683 / 18.257 / 19.048 | 8.162 / 9.958 / 25.799 |
| 4K 串行 | 265 / 268 | 51.950 | 18.525 / 21.159 / 24.867 | 54.521 / 61.468 / 137.318 |
| 4K 并行 | 290 / 293 | 56.862 | 16.988 / 19.759 / 26.484 | 49.865 / 58.228 / 93.933 |

## 阶段十六，原生包升级与高性能模式回归

q31 使用 `9986cc8` 时的 Android 代码，专用 API 35 x86_64 模拟器，桌面 2160×1440、120 Hz、6 个虚拟核。调试 APK 与观察器、预览和离屏探针均单列包名。重新编译三套 ABI，核对 APK 与当次编译的 JNI、独立 LGPL 库、16 KiB 对齐、许可和源码归档。预览 SHA-256 为 `fa05cebeb130f8027cf2ece531010ddeb977594d2bc6ba77a9dd0e4704ac310d`，配套源码归档为 `ec38adeb86c92da1218b4be7912a480cb3bc85416c539d4a27066034ca283fac`。离线执行 236 项 Kotlin 测试、27 项 Rust 测试、262 项 Python 测试，以及主机和 Android x86_64 的 Clippy。测试构建时修复了跟随屏幕缩放值无效时仍沿用上一模式的问题。

### 独立功能验证

[启动、升级、文件和离屏回读结果](../../android/tests/results/avd-validation-q31.json) 保留未通过的颜色判定和原始合成采样值。

- `native_startup.py` 全部 7 项通过。已授权的显式 HEVC 在未收到 Message1 时两次均使用 HP，连接维持 10012、10026 ms，重试间隔 6006 ms。未授权的自动模式等满 10022 ms，只尝试一次。拒绝控制及显式 HEVC 启动失败均没有降为普通桌面。已授权的自动模式在 5006 ms 后使用同一连接恢复普通虚拟屏。H.264 首次网络中断后相隔 6006 ms 重新建立加密连接并请求虚拟登录。显示器切换依次为 31、50、150、142、231、全部。
- `native_upgrade.py` 在同一临时应用 ID 上由 `0dfb136` 原地升级。首次信任、升级后拒绝被替换的身份、恢复原身份后正常登录。配置及合成凭证检查通过。前后两次核对实际安装 APK 摘要，结束时测试包和回环端口均清理完毕。未覆盖正式应用，未读取真实设置。
- `large_exchange.py` 用合成内容提供方和加密连接双向传输各 134217728 字节。上传 2646 ms，下载 1130 ms，保存 76 ms，共校验 4096 块，进程 RSS 高水位增加 5016 KiB。该结果涵盖应用内暂存及保存流程，真实 Mac、外置存储和云文档提供方仍待验证。

### 色彩与 HEVC 条带

相同的四带合成数据使用三种矩阵标签 1、2、6，各测试有限和全范围。标签 2 未指定矩阵，要求保持明确的范围，并报告实际使用的矩阵。每种组合保留四个色块 RGB，脚本按 709 和 601 分别反算，单通道最大允许误差仍为 3。离屏探针不读取实际屏幕。

| 解码与输出 | 符合标签 | 不符合标签或边界 |
| --- | --- | --- |
| 旧 AVC 头部与回调路径 | 2/6 | 始终使用 601 有限范围，模拟器媒体组件报告硬件标志。仅复用旧输入规则，未运行整个旧 APK 的 WebView |
| 当前 AVC 和 HEVC 4:2:0 MediaCodec | 各 2/6 | 均与上述旧路径逐色块相同，709 与全范围样本不符合标签。此结果不能外推至物理设备 |
| HEVC 4:4:4 软件解码，普通纹理及保留平面纹理 | 各 6/6 | 标签 2 使用 709 并保留范围，最大误差 1。色度及四带顺序均通过 |

同一探针分次提交软件解码 HEVC 4:4:4，首组三条为 640×384 Display P3，第二组为 1080p，第三组为 4K。窗口约 5.1 秒，末尾继续排空。提交、离屏纹理取帧、实际显示是三个不同阶段。各模式均有 1224 个有效 P3 带通过标记校验。4K 未达稳定 60 Hz，不据此启用实验选项。

| 探针用例 | 窗口提交 / 排空后总计 | 提交 Hz | 提交间隔 P50/P95/P99，ms | 送入至提交 P50/P95/P99，ms | 纹理取帧 |
| --- | --- | --- | --- | --- | --- |
| inline444-p3 | 306 / 306 | 60 | 16.523/18.807/44.834 | 2.682/8.550/38.319 | 300 |
| parallel444-p3 | 306 / 306 | 60 | 16.518/19.204/41.569 | 2.775/7.078/40.114 | 303 |
| planes444-p3 | 306 / 306 | 59.988 | 16.686/18.307/42.044 | 2.857/8.496/39.068 | 305 |
| inline444 | 306 / 306 | 59.988 | 16.599/18.880/43.483 | 8.015/24.876/41.909 | 302 |
| parallel444 | 306 / 306 | 60 | 16.402/19.396/48.105 | 7.994/30.757/51.160 | 306 |
| planes444 | 306 / 306 | 59.988 | 16.461/18.994/48.093 | 7.842/20.496/40.976 | 306 |
| inline444-uhd | 256 / 259 | 50.196 | 18.679/20.764/48.899 | 54.836/85.975/152.599 | 256 |
| parallel444-uhd | 280 / 283 | 54.901 | 17.058/19.744/48.817 | 50.144/78.796/115.648 | 280 |
| planes444-uhd | 281 / 284 | 55.076 | 17.032/20.112/48.753 | 50.167/77.315/112.465 | 281 |

### 套件复测和实际输出时间

[逐窗口合成数据](../../android/tests/results/avd-output-q31.json) 按采集次序保留原始失败窗口与冷启后的复测。冷启动只重启本次专用模拟器，保留所有应用及数据。模拟器主机运行时长与客户端连续会话时长不能混用。

| 场次 | 功能测试结果 | HP 提交 Hz | 欠载增量 / 音频队列丢弃 | 首包至提交 P50/P95/P99，ms |
| --- | --- | --- | --- | --- |
| 全套首轮 | 41/43 | 2.8 | 159 / 223 | 765.051/1317.765/1330.168 |
| 双时钟首轮 | 失败，仅取得第一窗 | 4.8 | 128 / 172 | 739.418/869.626/905.022 |
| 冷启后全套 | 43/43，无跳过 | 60.0 | 0 / 0 | 29.501/46.030/49.703 |
| 冷启后双时钟第一窗 | 功能及时间戳采集通过 | 59.9 | 0 / 0 | 41.536/58.045/60.658 |
| 冷启后双时钟第二窗 | 功能及时间戳采集通过 | 60.1 | 0 / 0 | 47.317/71.294/74.800 |

冷启后双时钟测试取得 234 对 MediaCodec 和 AudioTimestamp 输出。两个窗口按解码代累积，不能相加。第二窗累计绝对偏差 P50/P95/P99 为 223.874/233.406/234.667 ms，有符号中位数 -223.964 ms，视频早于音频。并行记录的 236 对播放头估算中位数为 -140.821 ms。各窗口末次报告的音频队列分别是 189 和 140 ms。首轮仅取得 14 对，绝对偏差 P50 为 295.519 ms。这些数据表明时间戳收集有效，但没有通过音画同步验收。测试使用静音 AAC-ELD 及模拟器音频输出，不代表真机声卡延迟。

剪贴板首轮在延迟按键后重新获得焦点时，Android 保留了较新的合成内容，向对端回读仍是远端复制结果。单独连续运行两轮时，第二轮的键盘复制没有覆盖最初的合成占位内容。随后对端仅记录合成命令类型和相对时间，旧版与新版各一轮十种场景均通过。两侧第七次复制都在按键之后才收到本地新内容，间隔为 83 和 82 ms。冷启后原生版又连续通过了两轮共二十次检查。此结果不能排除窗口焦点和输入派发之间的时序问题。

[HEVC 纹理交替测试](../../android/tests/results/avd-render-q31.csv) 在同一原生调试包、合成加密 1080p 四带输入和 120 Hz 模拟器上，以保留平面、普通合成、普通合成、保留平面顺序各运行 12 秒。四轮都完成观察，主窗口分别为 39.83、50.69、44.25、54.43 Hz。宿主 CPU 峰值均超过 40%，图层呈现均未满足门槛，无法建立有效配对。保留平面选项继续仅供实验。

## 阶段十七，定位 Android 音频延迟

仅在专用模拟器原生调试包上，用可选启动阈值测量第一段 PCM 到达 AudioTrack 的时间。应用默认仍是 100 ms。可在 Android 12 以上试验 40、60、80 ms 三档，设备缓冲容量请求不变，首次取得音频焦点时仍能保留 100 ms 的音频。常规会话、旧版对照、离屏或多带渲染均不启用较低档。

`audio_compare.py` 在同一对调试 APK 和测试 APK 上交替运行两个档位。A 是 100 ms，B 是试验档位。只接受已经确认应用、合成 H.264 素材和发送脚本摘要的离线模拟器。使用相同 48 kHz 静音 AAC-ELD 和 60 Hz 单带视频，重新启动测试进程，确认设备真正接受了相应起播帧数。除原来的 HP 检查，还要求每窗输出时间戳和配对数继续增长，缺失项、音频启动裁剪、欠载、丢样、补帧或输出组件变化均阻断配对。

* `pcmQueue` 从整块解码完成到全部 480 个双声道采样帧写入 AudioTrack。`pcmDevice` 从全部写入到该块首采样帧的 AudioTimestamp，`pcmTotal` 按同一块的总延迟独立排序，不相加两个分位数。
* 仅计完整 PCM 原始块，回放头估算、补静音、变速拼接和跨代结果不参与。若音轨开始呈现时该块仍未写完，单独记录排除计数，不截断为零。解码时刻使用现有 PCM 消息的私有头，音频载荷不变，不额外穿越 JNI。窗口值累积，分位数取当前音轨最近至多 600 个有效样本。
* 以上三段不包含解码前等待、系统后续处理、真实扬声器或显示器。音画偏差仍以 SR 和两侧输出时间戳的直接配对为准。

```powershell
python -B android/tests/audio_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --start-ms 40 --output android/.qa/audio-40.json
python -B android/tests/tablet.py --disposable-emulator emulator-5588 --native --media-only --media-cycles 1 --media-windows 2 --sender-reports --require-output-timestamps --audio-start-ms 100 --report android/.qa/track-100.json
```

### 延迟复制按键与前台切换

`copy_order.py` 只在专用离线模拟器运行，开始前和结束时分别核对受测应用与测试 APK 的摘要。沿用十种合成剪贴板场景，对端仅记录事件类型、复制命令序号与相对时间。每轮分别检查命令计数、较新的本地内容是否晚于复制键发出、对端读回结果以及最终是否释放按键。冻结版本只运行原场景。

```powershell
python -B android/tests/copy_order.py --disposable-emulator emulator-5588 --legacy --rounds 2 --report android/.qa/copy-a.json
python -B android/tests/copy_order.py --disposable-emulator emulator-5588 --rounds 2 --report android/.qa/copy-b.json
python -B android/tests/copy_order.py --disposable-emulator emulator-5588 --late-key --report android/.qa/copy-delayed.json
python -B android/tests/copy_order.py --disposable-emulator emulator-5588 --late-key --notify --report android/.qa/copy-notified.json
```

`--late-key` 在重新获得焦点后再额外阻塞一次尚未发往 JNI 的复制快捷键，确保超过 1800 ms 回复期限。该期限只授权接收远端内容。新版将等待输入派发的顺序号单独保存，直至同一按键获准派发或被取消，期间不会让更新的本地自动同步越过排队中的复制按键。不会延长远端读取期限，也不在等待中保存新的本地内容。还覆盖了图片粘贴失败、输入焦点丢失或连接替换时积压复制请求的撤销。`--notify` 同步模拟远端剪贴板变更通知，用于检查有通知与无通知两类 Mac 行为。

在同一台 HuNativeQA AVD 上测试。未修复 q32 的一次冷启动在检测初始本地剪贴板时失败。重新安装指纹完全一致的 q32 后成功复现覆盖，命令 7 前 1144 ms 已发送本地新内容，随后读回了旧内容。修复后的 q33 先发送命令 7，再于 81 ms 后发送更新并验证读回，开启远端通知分支也通过，间隔 82 ms。对照使用相同的测试 APK。另跑原有十种场景时，0dfb136 全部通过，q33 有一轮在第一次本地剪贴板监听前失败，重试通过。保留初始剪贴板通知与本地写入竞态的调查项。原场景测试与独立安装包的 Gradle 构建并行，只比较功能及事件顺序。

[记录的 7 次完整及中断事件序列](../../android/tests/results/avd-copy-q33.json) 包含两版 APK 和测试包的摘要，可用 `copy_order.audit` 复核。调试版构建通过 Kotlin 246 项、Python 271 项。这些结果未覆盖真机厂商剪贴板或真实 Mac。

### 应用按键到对端与画面回读，q33

`native_input.py` 在 HuNativeQA 的临时升级包内分别安装 A（冻结的 0dfb136 应用源码）和 B（4d58382 原生代码），复用同一份 Android 测试。两者均以 API 35、2160×1440 的专用模拟器及 960×600 加密合成对端运行。每次开始前核对 JNI 摘要和测试包角色，每次结束清除临时包与回环映射。第一次预检查发现临时升级包缺失，在安装和计时前已拒绝，重新生成两侧临时包后再执行全序列。

```powershell
python -B android/tests/native_upgrade.py --build-only
python -B android/tests/native_input.py --disposable-emulator emulator-5588 --pairs 2 --mode ack --report android/.qa/key-ack.json
python -B android/tests/native_input.py --disposable-emulator emulator-5588 --pairs 2 --mode window --report android/.qa/key-window.json
```

从主线程开始派发 F8 按下与抬起时计，合成对端严格核对两条 ARD 消息、键码和顺序，再用另一条 ADB 回环 TCP 连接返回序号。静态场景预热 8 次后采集 128 次。动态场景对端以 60 Hz 为目标，将收到的按键序号编码成七位色块、保护位和逐位反色条带。只回读当前测试 Activity 的窗口，直到读取了完整匹配的图像。预热 4 次后采集 32 次。按最近秩法计算分位数，单轮动态 P99 等于该轮最大值。

[8 轮原始微秒样本及进程指标](../../android/tests/results/avd-key-q33.json) 已包含每次窗口回读所需的尝试次数。下表各项均按 P50 / P95 / P99 给出，单位为毫秒。PSS 为主进程采样中位数，单位为 KiB。

| 顺序 | 静态回执 | 动态回执 | 动态窗口回读 | 主进程 CPU 中位数，静 / 动 | PSS，静 / 动 |
| --- | --- | --- | --- | --- | --- |
| B1 | 1.473 / 1.965 / 4.115 | 3.334 / 8.148 / 9.901 | 72.116 / 105.462 / 114.478 | 4.7% / 82.0% | 55080 / 55644 |
| A1 | 2.969 / 3.881 / 4.688 | 6.187 / 11.228 / 11.346 | 105.441 / 144.120 / 146.630 | 10.6% / 126.2% | 95933 / 96585 |
| A2 | 3.182 / 4.054 / 4.200 | 5.748 / 11.023 / 15.378 | 102.853 / 157.499 / 157.778 | 9.7% / 125.6% | 96130 / 96041 |
| B2 | 1.464 / 4.661 / 6.529 | 3.052 / 4.717 / 5.595 | 73.437 / 108.948 / 110.409 | 3.8% / 81.0% | 55042 / 54995.5 |

所有 688 组按键均成对送达，结束时没有按键滞留，144 个动态序号均成功匹配，含预热。两组 B 的动态窗口耗时均下降，静态 B2 的 P95、P99 均高于 A2。宿主 CPU 峰值 39.089%–49.170%，其中 7 轮超过 40%。CPU 以单核 100% 计，旧端的 WebView 独立进程未汇入主进程。回读含测试线程、ADB、Android 合成与截图成本。物理键盘、真机屏幕扫描输出、真实 Mac 处理延迟及静态长尾仍需独立验证。

### 4K 突发与音频门限回环，q33

在同一台专用模拟器和两套固定测试包上先完成按键试验，随后测试 4K 的默认时序、8 ms 分组时序和 1080p 的音频起播门限。三组都用 BAAB 顺序。**没有通过全部门槛的配对**。继续沿用 v0.3.5 的回环输入与 100 ms 起播默认值，保留源码对照、失败窗口和未收到的窗口位置。

[4K 逐窗口数据](../../android/tests/results/avd-hp-q33.csv) 中 A 是冻结版，B 是 q33。两组均为客户端请求 1920×1080、合成对端实际返回 3840×2160 的单带 H.264。模拟器标称刷新率 120 Hz，目标视频 60 Hz。每种时序的四轮结果依次如下。

| 合成发送端 | 可观测窗口数 | 客端 UDP 接收缓冲区溢出增量 | 首次请求后追加的 offer 数量 | 源端最大帧发送间隔，ms |
| --- | --- | --- | --- | --- |
| 默认 | 2 / 1 / 2 / 2 | 28 / 599 / 868 / 185 | 2 / 3 / 1 / 3 | 17.990 / 20.192 / 18.619 / 18.190 |
| 8 ms 分组 | 1 / 1 / 0 / 1 | 82 / 9018 / 7921 / 991 | 2 / 2 / 3 / 1 | 52.808 / 54.436 / 67.355 / 313.489 |

默认组七个已采样窗口的 SurfaceFlinger 帧率按时间顺序为 56.27、54.55、42.48、39.32、27.08、53.98 和 55.33 Hz。分组发送的四轮全部触发发送抖动检查，不能用于预测真实 Mac 分包的表现。宿主 CPU 峰值在 42.925% 至 53.019% 之间，全数超过 40%。UDP 计数来自整个模拟器。未调整系统缓冲区或调度选项。

[音频起播试验](../../android/tests/results/avd-audio-q33.csv) 的 A、B 都是同一个原生调试包，A 使用 100 ms，B 使用 40 ms。四轮首窗均确认了请求的 AudioTrack 启播帧数 1920、4800、4800、1920。运行中目标都扩至 130 ms。四轮均发生 PCM 队列丢弃和音轨欠载，视频第一个窗口仅有 4.4–5.5 次提交每秒，未获取第二个窗口。两个窗口缺少可靠的系统图层读数，余下两个只有 3.60 与 3.63 Hz。前两轮客端 UDP 缓冲区有溢出，后两轮没有溢出也仍然失败。该批次无法判断两个起播档位的优劣。

```powershell
python -B android/tests/hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --size 3840x2160 --output android/.qa/hp-stock.json
python -B android/tests/hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --size 3840x2160 --video-burst-us 8000 --output android/.qa/hp-grouped.json
python -B android/tests/hp_summary.py --output android/.qa/hp-windows.csv android/.qa/hp-stock.json android/.qa/hp-grouped.json
python -B android/tests/audio_summary.py --output android/.qa/audio-windows.csv android/.qa/audio-40.json
```

音频导出脚本对照原始记录复核顺序、档位、每窗的时钟与性能判定、配对判定及输入摘要格式。有符号音画偏差保留负值。缺测窗口不补零，旧端和试验指标不混合。附加三项导出测试后，Python 274 项通过。

## 阶段十八，输入、剪贴板与认证回归，q34

本轮候选代码为 `7ad5ae8`，含 `77a0d53` 的认证提示及 `d99afec` 的共享媒体计数器。沿用本分支原生预览包标识与调试签名，不覆盖正式安装。命令与此前的离线三 ABI 打包相同。包内的 JNI、DEX、资源、16 KiB 对齐、离线第三方声明及 FFmpeg 源码伴随包均已验证。

| 产物 | 字节数 | SHA-256 |
| --- | ---: | --- |
| `app-preview.apk` | 18112946 | `3C0B1DEA0A1E326FCCA9BB1715532AEEF52A943DD2011A8B9225973D9D704BF5` |
| `hu-android-aac-source.zip` | 12060700 | `EC38ADEB86C92DA1218B4BE7912A480CB3BC85416C539D4A27066034CA283FAC` |

[构建摘要、窗口统计与剪贴板顺序](../../android/tests/results/avd-validation-q34.json) 包含另四件诊断包的指纹。Kotlin 246 项、Rust Android 接口 27 项、Python 274 项均通过。主机和 x86_64 NDK 的 Clippy 检查通过。专用模拟器冷启动后以调试包运行 43 项，148.1 秒全部通过，无跳过。1080p 合成单带窗口时长 5298 ms，60.0 次提交每秒，解码错误、音轨欠载和 PCM 队列丢弃均为零。首包至提交的 P50/P95/P99 为 29.627/46.525/47.522 ms。仅覆盖该功能套件短窗口，4K、高刷新率、真机和长稳门槛仍开放。

* 连接阶段先显示正在连接，在共享客户端完成认证请求写入之后才按账户认证或请求批准分别更新进度。JNI 测试检查成功路径先收到提交再收到认证完成。静默对端关闭时，两种事件都不应出现。访客批准的完整交互需要单独验收。
* 在系统已写入本地剪贴板、应用监听器仍未运行时，主线程可能先收到上一条自动读取回复。现在通过系统时间戳与本次连接的本地标记复核。图片要在异步读写完成后再次检查。手动接收仍走显式操作。专门的 `--queued-reply` 钩子会在写入后、监听回调前立即投递一条旧回复，并检查新内容仍在。
* 叠加上一阶段的复制键超时和 Mac 通知，连续两轮共 20 个场景全部通过。第 7、17 次复制均发生于本地更新上传之前，间隔 82、83 ms，随后读回正确。q32、q33 首次监听的失败记录继续保留，合成重放只能验证已知的覆盖路径，无法追溯此前每次失败的唯一成因。

```powershell
python -B android/tests/tablet.py --native --disposable-emulator emulator-5588 --report android/.qa/q34-full-suite.json
python -B android/tests/copy_order.py --disposable-emulator emulator-5588 --late-key --notify --queued-reply --rounds 2 --report android/.qa/q34-copy.json
```

### 冷启后的音频起播交替诊断

[16 个输出窗口](../../android/tests/results/avd-audio-q34.csv) 均在同一台 AVD、q34 原生调试包与同一合成发送端运行，使用 1080p 单带 AVC 和静音 AAC-ELD。视频组件在 Android 中被标为硬件，AAC 解码为 MediaCodec 软件组件。每轮两个窗口，下表取第二窗的累计统计，负号表示视频输出早于对应音频。所有 PCM 样本均未被时间戳检查排除。

| 组 / 顺序 | 起播 / 最后目标，ms | PCM 写入至 AudioTimestamp 中位数，ms | PCM 从解码到输出 P50/P95/P99，ms | 音画配对数 | 带符号中位数，ms | 该轮关键检查 |
| --- | --- | ---: | --- | ---: | ---: | --- |
| 1 / B1 | 40 / 110 | 157.015 | 163.448 / 191.835 / 195.120 | 232 | -143.643 | 1 次欠载，帧率及宿主 CPU 未达标 |
| 1 / A1 | 100 / 100 | 154.187 | 154.444 / 183.565 / 187.271 | 203 | -139.887 | 启动裁剪 20 ms |
| 1 / A2 | 100 / 100 | 169.392 | 197.655 / 213.043 / 216.446 | 235 | -171.757 | 第二窗 54.14 Hz |
| 1 / B2 | 40 / 130 | 164.448 | 178.622 / 209.619 / 213.561 | 223 | -164.177 | 3 次欠载 |
| 2 / B1 | 60 / 60 | 132.599 | 132.739 / 144.723 / 147.001 | 232 | -102.109 | 单轮检查通过 |
| 2 / A1 | 100 / 100 | 148.226 | 148.806 / 175.463 / 179.716 | 209 | -137.300 | 10 次资源采样缺 1 次应用读数 |
| 2 / A2 | 100 / 100 | 151.997 | 152.531 / 180.026 / 184.346 | 210 | -133.150 | 第一窗 52.81 Hz |
| 2 / B2 | 60 / 60 | 95.724 | 96.195 / 124.699 / 127.319 | 225 | -82.101 | 单轮检查通过 |

40 ms 的两个样本均出现欠载并提高了缓冲目标。60 ms 的两个样本均通过单轮可测性与连续性检查，配对的 100 ms 控制组分别有资源缺测、系统图层帧率过低问题。没有完整合格的配对。单轮检查不包含音画感知阈值。实际输出偏差仍高，尤其应关注写入完成之后的设备排队和输出报告。只有调试版测试会切换起播档位，常规会话继续采用 100 ms。

```powershell
python -B android/tests/audio_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --start-ms 40 --output android/.qa/cold-40.json
python -B android/tests/audio_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --start-ms 60 --output android/.qa/cold-60.json
python -B android/tests/audio_summary.py --output android/.qa/cold-audio.csv android/.qa/cold-40.json android/.qa/cold-60.json
```

### 进程采样缺口

q34 第二组的 A1 原始记录只能确定 10 个采样点中缺了一个应用读数，无法断定发生在启动、退出还是处理中。后续 `process_metrics.py` 在进程统计中增加总尝试次数、失败位置和固定类别。类别包括进程查找、进程统计、进程替换、时钟计数和内存。无需额外 ADB 请求，不保留 PID、错误文本、设备编号或命令。发现进程起始时间改变、时钟反向、总 PSS 缺失时，保留已有数据，标记该轮不完整，阻止参加有效配对。首个正常读数用于建立 CPU 基准，不虚构 CPU 利用率。旧记录无法补出这些诊断字段。

```powershell
python -B -m unittest android.tests.test_process_metrics android.tests.test_native_compare android.tests.test_hp_compare
```

离线 14 项通过，包含缺失读数、时钟异常、同 PID 重启、跨进程采样、脱敏及配对拒绝。实测样本待下一轮补充。

## 阶段十九，访客批准边界

新增独立访客用例 `native_guest.py`，复用 Windows 的 `guest_fixture.Guest`、相同显示名、批准方式和七种结果。测试只在显式指定的离线模拟器中运行，独立映射 15928（应用）和 15929（测试同步），不输入账户或密码。正常套件也集成这一个测试方法。需用本阶段源码重建的原生调试及测试包，q34 的两件旧包仍对应 43 项。

* 测试先扣住服务欢迎消息，检查状态为正在连接且未开放输入。收到请求后等待 Android 验证“等待 Mac 允许”，然后才回复结果。无权限的方案不应提交请求。
* 覆盖允许观察、允许控制、申请控制但本地只读、批准后对端断开、拒绝、仅支持观察时申请控制、等待时取消。检验每次控制状态，访客不能用运行时开关把权限升级。只有控制场景的合成 F8 应送达，对端逐边检查。自动同步关闭，不应有剪贴板、文件、虚拟屏或指针操作。
* 保留请求类型、匿名状态、按键计数及最终判定。主动断开、拒绝、取消均须检查连接关闭与意外重拨。离线顺序与报告测试 41 项通过。设备端结果另行记录。

```powershell
python -B -m unittest android.tests.test_native_guest android.tests.test_tablet
python -B android/tests/native_guest.py --disposable-emulator emulator-5588 --report android/.qa/guest.json
```

### AudioTrack 参数回读与时间差

旧两批音频记录只能确认请求起播时设备接受的采样帧数。新实验继续使用相同的设备缓冲预留和播放策略。只有原生调试包的单带直出、实际 AudioTrack 与有效双时钟同时存在时，才在现有回执时机读取系统配置与播放位置。不记录路由名称、设备标识或音频内容。

* `trackRate`、`trackMode`、`trackCapacityFrames`、`trackBufferFrames` 与 `trackThresholdFrames` 记录播放期间由系统返回的值。模式 0、1、2 分别对应普通、低延迟和省电。配对要求实际采样率、模式、容量和缓冲相同，每轮门限与当轮请求相同，有效读数递增且配置不变。
* `headDelta` 按 48 kHz 把同一次采样的 AudioTimestamp 投影到播放头位置，再减去读取播放头的本地时刻。正值表示系统时间戳估计该位置比播放头晚呈现。两侧帧号按 32 位展开，过期、逆序与未提交的位置单独统计，重复报告不增加覆盖。只对最近 600 个有效样本计算带符号分位数。该估算不参与独立的 PCM 区间、音画配对或播放控制，不能证明扬声器延迟。
* `audio_compare.py` 对新采集强制校验回读值和时间进度。离线 46 项相关 Python 测试通过，重算 q33、q34 的 24 个旧窗口，与原 CSV 逐字节一致。设备回读与 Kotlin 测试留到新包验证。

## 阶段二十，虚拟屏重配和高刷新率

### 继续输入并跟随已接受的窗口尺寸

对照 v0.3.5 的 `ard-patch.js` 的 `sendKey`、`_sendMouse`、`_ardHpResize`、`_ardHpOnResizeDone` 及 `ard.html` 的 `ardFollowResize`。原生实现有两处需要修正。

* HP 虚拟屏已获准显示后，调整分辨率仍允许键盘输入。原生端原先一并关闭输入法。现在仅在等待新坐标系时抑制指针、滚动和缩放，删除粘贴队列里的过期坐标操作，保留已授权的文字与快捷键顺序。跨越窗口变化的点击必须先释放才能再次生效。失焦、断线、切换只读、失去虚拟屏授权仍会清理输入。
* 原生端原先把进入发送队列当成尺寸已获接受。现在有未完成的窗口变化时，按原有的 250 ms 间隔复核共享核心的请求，以实际发送模式比较 24 点阈值。在拖动、重协商及 Mac 第一次仍返回旧画面时重查。只有发送端接受了匹配的自适应请求，才更新级别及冷却时间。固定尺寸、画中画和后台继续保持原有规则。输入法关闭后重新检查此前延后的变化。

`resize_fixture.py` 复用同一个加密协议和 HP 媒体发送端。Android 端记录首次请求、保持左键约 700 ms、改变布局到 1280×720、释放后才允许请求。第一轮扣住答案并检查 F8 的按下和释放，随后返回原来的 1920×1080，第二轮才发送新显示器信息和 1280×720 视频。恢复后中心点击必须落在 (640, 360)。布局再增宽 22 点不得触发额外请求。结尾检查 UDP 端口、解码器及媒体线程释放。数据是合成的，无法据此判断真实 Mac 的处理时间。

```powershell
python -B android/tests/media-fixtures.py --resize
python -B -m unittest android.tests.test_resize_fixture
python -B android/tests/native_resize.py --disposable-emulator emulator-5588 --report android/.qa/resize.json
```

构建 `-IncludeTests` 时重新生成辅助流。1280×720 仅供此项回环使用，既有 1080p、4K 的完整媒体介绍消息与提取前按字节相同。离线验证 5 项通过。新增的 Kotlin、Rust 与模拟器路径待下一轮独立设备窗口复核。

### 区分发送、应用调度和实际呈现

`hp_compare.py` 的 `--source-hz` 选择 60、90、120、144 Hz。`--refresh` 单独指定面板实际刷新率。原始 60 Hz 默认值、画面内容和 90 kHz 时间基保持不变，复用同一组编码单元并改变发送间隔和 RTP 时间戳。提高发送频率会同时提高传输带宽和接收负荷。实测面板低于请求的来源帧率时拒绝对照。

| 来源 Hz | 每个窗口应用提交下限 Hz | 每个窗口 SurfaceFlinger 呈现下限 Hz | 发送端相邻完整帧间隔上限，毫秒 |
| --- | --- | --- | --- |
| 60 | 58 | 55 | <25 |
| 90 | 88 | 85 | <16.667 |
| 120 | 118 | 115 | <12.5 |
| 144 | 142 | 139 | <10.417 |

间隔按准确的 1.5 个来源帧周期比较，表格显示到三位小数。所有窗口均要求超过 50 ms 的长帧为零，继续检查传输连续性、音频、资源观测完整性和主机负载。调试版记录 Surface 请求、实际显示模式和分配给应用的刷新率。SurfaceFlinger 仍单独验证，不能把应用请求等同于显示器呈现。

默认 A 为 v0.3.5，B 为原生版。另有 `--native-panel-trial` 专门使用同一个原生调试包，A 请求原有的 60 Hz，B 在 Android 15 的 View 层及单带 SurfaceView 请求当前高刷新率。仅调整请求，不改媒体接收、解码或节奏控制。导出器核对试验类型、APK 摘要和每个窗口的参数回读，防止将单包实验当成跨版本结果。

```powershell
python -B android/tests/hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --source-hz 90 --pairs 2 --output android/.qa/rate-90.json
python -B android/tests/hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --source-hz 120 --pairs 2 --output android/.qa/rate-120.json
python -B android/tests/hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --source-hz 120 --native-panel-trial --pairs 2 --output android/.qa/panel-120.json
python -B android/tests/hp_summary.py --output android/.qa/rate-summary.csv android/.qa/rate-90.json android/.qa/rate-120.json android/.qa/panel-120.json
```

已使用新导出器重新读取 q30、q33 视频及 q33、q34 音频的共 64 个历史窗口。四份 CSV 各自逐字节一致。尚无新高帧率实机结果，默认策略不变。

#### 回环 UDP 分通道采样

`hp_compare.py --socket-counters` 仅在断网专用模拟器开启诊断。系统全局的 `vmUdpRcvbufErrorsDelta` 仍按原标准检查。另由 1.5 秒间隔的进程采样线程筛选回环 5900 和 5901 端口，核实与当前测试包同属一个 UID，分别记录音频、视频内核累计丢包和接收队列采样峰值（字节）。两类数值都是观测下界，读数为零仍不能证明整个窗口没有丢包。采样覆盖一次进程运行，CSV 逐窗口重复标注，不能按窗口累加。

采样不保存原始行、地址、UID、内核指针或 socket 编号。权限不足、格式不符、仅一条记录、归属不符、少于两次有效采样、运行中编号更换或累计值回退，均阻止该对照组通过。启用后的额外 adb 读取本身可能引入负载。首轮离线测试已覆盖失败路径和脱敏，后续单独复核模拟器支持范围。

#### 批量文件与撤销

v0.3.5 的 Android 选择器及拖放各接收至多 32 项，Finder 选中项及路径接收至多 16 项。原生发送端误用了接收的限制，现已分开两种上限。上传时先在后台读取所有来源元数据，通过活动批次检查后才把临时 URI 放入当前映射。下载写入线程捕获所属批次及名称序列，关闭流后、提交 MediaStore 发布前复核授权。已经交给系统执行的发布不承诺撤回。

`Uploaded`、`TransferError` 没有接收方可用的作业标识，取消后先保留归属到终态到达。新批次可在内容工作线程等旧终态至多两秒，超时明确失败。进度改在进入 JNI 前每 100 ms 至多一条，每项最后一条仍立即交付，切换批次后丢弃旧票据。桌面会话与 UI 不等待提供程序。

`python -B android/tests/native_batch.py --disposable-emulator emulator-5588 --report android/.qa/batch.json` 在断网专用模拟器上用应用私有 FileProvider 生成 32 个唯一测试文件，长度依次为 4096 至 4127 字节。测试从选择器回调后的发送入口开始，绕过系统选择器本身。对端要求同一个加密回环会话收到所有长度，顺序一致，无下载和剪贴板副作用。主套件同步接入，预期 46 项。离线通过审计器正反例，Android 实跑另记。

#### 高性能画面暂挂与冻结

原生播放控制曾和媒体单元共用一个有界队列。满队列、图层创建落后于协商事件、超时重查以及同代旧回执，均可能影响已撤销画面的处理。现在会话线程将最新配置、必须撤销到哪一代、是否仍被暂挂保存在固定大小的状态中。呈现线程每次处理队列前优先读取，队列已满也能收到。媒体可以提前解码，但必须经过对应代的有序激活及共享 `before_present` 才可提交。

* 等待虚拟屏授权时收起旧层和保留层，停止声音、输入和光标，等待同代 `VideoReady` 或新代激活。两秒定时检查只重查元数据，不解除明确暂挂。每次恢复的图层位置回执携带新提交序号，旧的待处理回执无法确认新层。
* 预测链或传输恢复时，仅在共享 `video_frozen(可见代)` 明确许可且 UI 已显示过对应完整画面时保留静帧。停止该代解码器并关闭声音。同代 `Ready` 不能重启冻结代，此后授权变化仍须重新检查。无法确认时优先隐藏。
* 主机 Rust 用例覆盖满队列、迟来的旧代 Ready、暂挂期间超时、撤销后同代恢复、冻结代不可重启及撤销静帧许可。Kotlin 用例覆盖图层创建落后、只撤下保留层、未呈现的层不可冻结以及恢复后提交序号。实测状态随下一构建单独记录。

#### 同一上传入口的归档版交替对照

`android/tests/batch/PickedBatchAndroidTest.kt` 同时编入当前原生主套件和隔离测试包。隔离包的两组分别来自 v0.3.5 归档与当前原生源码，应用标识、签名、x86_64 架构、输入文件和调用方式一致。测试在 32 个文件中逐个比对名称、顺序、长度及全部字节。只统计对端收到第一条上传命令到最后一条完成确认发出之间的时间，不含选择器、初次查询或关闭界面。单组失败保留诊断且该对不计算时间差。

```powershell
python -B android/tests/native_upgrade.py --build-only
python -B android/tests/native_batch.py --disposable-emulator emulator-5588 --compare --pairs 2 --report android/.qa/batch-ab.json
```

普通主套件另覆盖阻塞提供程序尚未返回时撤销、立即上传下一批、核对独立进度及终态票据、下载并逐字节回读。纯内存协议校验已重放正确的 32 项和第 18 项末字节被改动的负例。实际 APK 结果另记。

#### 固定应用与测试包的完整回归

`native_validate.py` 在原有 `tablet.py --native` 全套之前和之后核对专用模拟器、断网状态、测试端口映射、应用及测试 APK 的已安装摘要。另核对本机构建的预览包、FFmpeg 源码伴随包、离屏探针、观察器和 Kotlin JUnit 结果在测试中保持不变。只有调试应用和测试 APK 参与这一轮 UI 运行。建议紧接同一份源码的完整构建，使用新的本地输出路径。

```powershell
./android/build-native.ps1 -Offline -ReuseAac -IncludeTests -IncludeProbe -IncludeObserver
python -B android/tests/native_validate.py --disposable-emulator emulator-5588 --report android/.qa/avd-suite.json --summary android/.qa/avd-validation.json
```

首次构建省略 `-ReuseAac`，并按上文准备专用模拟器与安装两件调试包。验收器不会安装或卸载应用。原有对端校验以外，摘要会复核访客批准、协商超时、显示器选择、窗口重配、32 项上传、音视频资源释放及时间分位数。摘要仅保留固定字段和有界场景名，原始诊断文件留在本地。通过标志仅表示该次功能套件完整结束。

#### 内容权限与后台发布

旧版 `android/viewer/clipboard.js` 在等待确认虚拟屏画面时禁止交换。主线程的会话就绪状态在画面暂时收起或自动重连时可能仍有效，单靠该状态无法保护已经排队的提供程序回调。

原生端在确认呈现后向共享核心申请 `ExchangePermit`，每个连接仅持有一个，JNI 只传回带连接代号的正整数票据。切为只读、丢失虚拟屏权限或关闭连接后，即使恢复控制也不得重用旧票据。普通尺寸调整保留已有许可。Android 另外核对本次内容请求的归属、焦点和文件批次。选择器回调、输入流打开后、后台写入、主线程确认、剪贴板发布及 MediaStore 提交前都会重新检查。已送交系统的发布无法保证撤回。失效的剪贴板读取仍保留原有线序，避免旧包被下一次读取接收。

新增用例包含授权切换期间仍被阻塞的未知长度提供程序、连接序号失配、只读往返、主动撤销后恢复控制，以及高性能窗口尺寸变化期间的权限保持。普通测试包使用合成内容，实测另记。

#### 构建产物签名

`android/build-native.ps1` 在 JNI、资源和许可检查结束后调用 Android SDK 中的 apksigner，验证本轮预览 APK 及所有请求生成的 Android 调试或测试包，核对签名证书一致性。不打开密钥库，不输出证书摘要。可单独运行 `python -B android/tools/apk_signatures.py <APK> [其他 APK ...]`。需要设置 `ANDROID_HOME` 或 `ANDROID_SDK_ROOT`，并使用构建时的 JDK。该核对仅适用于同一套本地调试证书，不能证明与正式发行签名兼容。

## 阶段二十一，Android 原生候选 q35

Android 源码 `2da6cd5`，构建时的共享核心为 `a3db456`。以下在独立分支完成，应用标识与正式版分离。

首次增量构建有 12 项 Kotlin 测试在创建 `OutputTiming` 时抛出 `NoSuchMethodError`。两个既有测试类保留了早期构造方法的调用，新增测试可正常运行。现将面板试验参数改为所有调用方都要明确给出。再次执行同一完整命令，269 项通过，失败、错误、跳过均为零。Android Rust 主机测试 35 项、Python 回归 314 项通过。Rust 主机与 x86_64 Android 目标的 Clippy 均按警告即错误检查。

Build Tools 37 使用 `V2 Signer:` 标注证书摘要，最初的脚本只识别 `Signer #1`。兼容这两种输出并保留证书混用、重复条目、非零退出码的拒绝测试。q34 备份与 q35 新构建分别验证五个 APK 签名。q35 同时通过 JNI、DEX、资源、三架构 16 KiB 对齐、许可和源码伴随包核对。

| 构建输出 | 字节 | SHA-256 |
| --- | ---: | --- |
| `app-preview.apk` | 18177746 | `9E21D25AAE1E71452AE1004F0C216F1C38C76D08ECFBBB7D4FF4BC14B83FA0B4` |
| `hu-android-aac-source.zip` | 12060700 | `EC38ADEB86C92DA1218B4BE7912A480CB3BC85416C539D4A27066034CA283FAC` |

### 断网回环独立验证

使用 API 35、2160×1440、120 Hz 的专用 x86_64 模拟器及 q35 调试包，不涉及真实 Mac、用户安装或移动设备。

* 访客测试 8.0 秒通过。七种情况中只有获准控制的一轮发送了一对 F8，其他六轮均没有按键。界面需实际显示待批准状态，对端才继续。对端不支持批准协议的分支除外。
* 虚拟窗口重配测试 7.2 秒通过。应用请求初始视口 2160×1440，模拟对端首次返回 1920×1080。按住鼠标 729 ms 后释放，两次请求 1280×720。第一轮等到 F8 按下与释放后仍答复 1920×1080，第二轮接受新尺寸。三个阶段分别发出 84、31、52 帧。等待时收到的意外按键、指针、手势均为零。末尾中心单击命中，松开后没有残留按钮。
* 传输及显式 HEVC 负例 2 项共 1.6 秒通过。内容读取在提供程序阻塞期间切换只读再恢复，旧票据被拒绝。另核对用户撤销后可立即连续上传及下载。32 项独立上传测试 3.2 秒通过，131568 字节全部匹配，对端首条上传命令到最后一次确认 506406 微秒。此处是单轮功能结果。

### 追查重配时的在途反馈

首次完整回归的应用侧 46 项用时 177.7 秒，均通过且未跳过。对端另有 3 条重配反馈被拒，因此整轮没有通过。首次只记录了总数，无法追溯归属。保持原时序再跑四轮，前三轮的 6、6、7 条被拒反馈都通过了上一代同一通道验证，且到达时这一代的音视频尚未发出。第四轮在按住拖动期间会话结束，尚未请求尺寸改变，不能归因于反馈切换。

原脚本收到新协商请求就停止旧线程，该线程同时负责收取旧反馈。新应答发出前若已有合法回执在等待读取，下一线程会将它们交给新验证器。现在仅在重配测试中，旧线程完全退出后、新应答发出前，非阻塞读取一次队列。仍按旧代、原通道完整校验，单列 `queuedAudioFeedback` 与 `queuedVideoFeedback`。不等待额外回执。校验失败、答复后继续收到旧代回执均按原规则拒绝整轮。此前的被拒计数不会转为通过，也不会倒算既有数据。这个分界来自合成端的应答时刻，未观测真实 Mac 如何处理在途反馈。

```powershell
python -B android/tests/native_resize.py --disposable-emulator emulator-5588 --legacy-feedback-cutoff --report android/.qa/old-cutoff.json
python -B android/tests/native_resize.py --disposable-emulator emulator-5588 --report android/.qa/before-answer.json
python -B android/tests/resize_summary.py --output android/.qa/resize.csv android/.qa/old-cutoff.json android/.qa/before-answer.json
```

### 同包名升级对照的构建隔离

首次切换到隔离工程时，AGP 移除了普通调试 APK 和对应 AndroidTest 的输出副本。模拟器已安装文件仍与本轮摘要完全一致，按摘要逐一取回核对。随后设置独立的 `--project-cache-dir`，隔离构建任务记录。重新生成两套升级 APK 后，普通构建的六件输出均保持不变。前后两组隔离包摘要不同，单独记录各自的对照。

### q35 联合结果

[首次未通过的记录](../../android/tests/results/avd-first-attempt-q35.json)及[冷启后完整记录](../../android/tests/results/avd-validation-q35.json)均保留。同一套 APK 在第二轮 168.9 秒内通过 46 项和所有对端校验，无失败、无跳过，开始及结束的六件构建产物、已安装应用和测试 APK 摘要一致。窗口重配时应答前核对了 3 条合法旧视频反馈，其余反馈零拒绝。HP 1080p 单带 AVC 的 5294 ms 功能窗口提交 60 Hz，包到提交 P50/P95/P99 为 27.335/43.286/56.777 ms。参考省略、音频队列丢弃、欠载和解码错误均为零。此轮未测物理面板和用户实际输入延迟。

[十次窗口切换记录](../../android/tests/results/avd-resize-q35.csv)包含两次完整回归。旧时序共七次，仅第一次独立通过，四次因回执拒收而失败，两次在拖动中会话结束。检查应答前队列的三次中，一次随主套件通过。另两次应答前分别收到了 3 和 4 条有效旧视频反馈，应答后仍分别拒绝 6 和 7 条，均验证属于上一代且早于新媒体首包。独立的 ADB 媒体和 RFB 通道可能跨越应答边界，尚不能确定这些反馈在客户端的发送时刻。**重配稳定性仍未通过验收**。

[升级和文件对照](../../android/tests/results/avd-upgrade-q35.json)两轮都通过旧包首次登录、原地升级、身份不符中止、恢复后再登录的顺序校验。构建隔离前后，两个应用与原生测试包的 SHA-256 相同，只有归档版测试包的摘要发生变化。两次 BAAB 中每一轮都验证了 32 项的顺序、名称及 131568 字节内容。测试专用安装和端口映射均已回收。

| 对照 | B1 原生 ms | A1 归档 ms | A2 归档 ms | B2 原生 ms | B1−A1 / B2−A2 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| 初次 | 499.302 | 524.855 | 454.209 | 498.872 | −25.553 / +44.663 |
| 隔离 Gradle 记录后 | 534.060 | 547.419 | 493.754 | 544.195 | −13.359 / +50.441 |

两次都是首对快、次对慢。不能由此认定有稳定提速或已通过性能门限。

### 21.1 重配反馈时序

`native_resize.py --trace-handover` 在脚本原有的 RFB 应答写入和反馈处理点读取同一主机单调时钟。不增加等待、套接字读取或反馈宽限期。使用 `resize_summary.py --timing --output out.csv <按执行顺序的四个报告>` 导出固定字段，逐项核对每代旧反馈总数、首末时刻和原有失败判据。

[四次独立跟踪](../../android/tests/results/avd-resize-trace-q35.csv)按检查应答前队列、旧时序、旧时序、检查应答前队列的顺序运行。Android 侧均完成拖动、键盘、重发和新尺寸点击。中间两次通过。第一次在第二次应答后 10.375 ms 处理到一条被拒绝的旧反馈，第四次在第三次应答后 0.351–21.295 ms 处理到三条。两次仍按原判据失败。各次应答写入用时 37–89 µs。这里测得的时刻不代表 Android 发送、数据抵达主机、实际绘制或用户可见时刻。样本不足以推断两类夹具的通过率差异。

### 21.2 实际预览包冷启动

`native_preview.py` 只接受单用户、离线、无端口映射的专用 HuNativeQA x86_64 模拟器。默认检测到已有安装或遗留数据时停止。首次检查确实因旧 QA 预览存在而停止，未更改设备。给出本项目此前在该模拟器安装的原始预览 APK 后，脚本核对两个清单中的精确应用 ID、原生活动及非调试属性，通过 SDK 的 `apksigner` 验证两个 APK 与签名证书一致，再检查已安装文件的 SHA-256 与旧 APK 完全相同。升级只执行 `install -r`，重读新摘要、启动主界面、检查前台焦点和控件后停止应用，保留升级结果。

```powershell
python -B android/tests/native_preview.py --disposable-emulator emulator-5588 --upgrade-from $previousPreviewApk --report android/.qa/my-preview-upgrade.json
```

[本次非调试包报告](../../android/tests/results/avd-preview-q35.json)对应上述 q35 包，系统报告 `COLD`，单次 `TotalTime` 384 ms、`WaitTime` 386 ms。前台主界面发现 75 个节点、19 个带文字的文本视图、11 个启用的可点击控件，未发现 WebView。报告只保存摘要、计数和启动时间。此检查只覆盖独立预览 ID 的安装和主界面，配置与身份延续由上面的专门升级对照另验。

### 21.3 交替测量条件

这一组全部使用同一套 q35 调试安装。共享核心仍是候选构建记录中的版本，后续权限、文件和首帧改动另测。专用 Android 15 x86_64 模拟器启用 6 vCPU、宿主图形、2160×1440、密度 260 和 120 Hz 虚拟屏，未打开扬声器。使用同一个设备、合成视音频和加密连接，每轮强制新进程，每个进程保留两个窗口。种子 1226 的顺序为 BAAB，1227 为 ABBA。下列命令的输出文件必须各用新名称。

```powershell
python -B android/tests/hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --size 1920x1080 --source-hz 60 --seed 1226 --output android/.qa/q35-replay-hp.json
python -B android/tests/audio_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --size 1920x1080 --start-ms 60 --seed 1226 --output android/.qa/q35-replay-audio.json
```

视频试验以 v0.3.5 归档调试包为 A，原生调试包为 B。单包 `--native-panel-trial` 另以原生默认层请求为 A，主动投票高刷新率为 B，避免把层刷新策略差异混入迁移对照。90/120 Hz 模拟发送复用每秒 60 帧的编码样本并调整发送时间及 RTP 时间戳。其结果仅描述消费压力。4K 试验使用 `--size 3840x2160`，其中 BAAB 额外采集 `--socket-counters`，ABBA 关闭这些附加探针。音频是同一原生包使用 100 ms 与 60 ms 起播阈值。不同探针组合分开解释。

[视频 64 个窗口](../../android/tests/results/avd-hp-q35.csv)中采到 61 个，3 个缺失位置留空。[音频 16 个窗口](../../android/tests/results/avd-audio-q35.csv)均有观测值。应用数据、SurfaceFlinger 观测、宿主与进程资源、采样完整性、原始报告摘要和失败标记逐行保留。综合全部门限，两个实验组均为 **0 个合格配对**。下表只列各进程第二个窗口的 SurfaceFlinger 呈现率，单位 Hz，按实际执行顺序列值。应用提交次数和单个较快窗口不作为达标依据。

| 视频批次 | 源 | 对照 | 顺序 | 第二窗口 Hz |
| --- | --- | --- | --- | --- |
| 1 | 1080p60 | 旧版与原生 | BAAB | 57.71 / 53.03 / 55.03 / 56.82 |
| 2 | 1080p90 | 旧版与原生 | BAAB | 55.95 / 52.58 / 52.67 / 55.64 |
| 3 | 1080p120 | 旧版与原生 | BAAB | 23.01 / 15.46 / 21.35 / 缺失 |
| 4 | 1080p120 | 原生层刷新率 | BAAB | 82.29 / 58.85 / 57.91 / 80.94 |
| 5 | 4K60 | 旧版与原生，含套接字计数 | BAAB | 56.94 / 缺失 / 44.53 / 54.02 |
| 6 | 4K60 | 旧版与原生 | ABBA | 56.89 / 57.58 / 58.16 / 56.96 |
| 7 | 1080p60 | 旧版与原生 | ABBA | 54.04 / 55.35 / 54.74 / 51.54 |
| 8 | 1080p90 | 原生层刷新率 | ABBA | 缺失 / 69.27 / 69.43 / 55.06 |

* 依次冷启三次模拟器。首次执行音频 BAAB 和视频 1–3，第二次执行视频 4–5，第三次执行视频 6–7、音频 ABBA、预览启动和视频 8。视频 3 中双方都出现长帧和欠载，最后一次原生进程未取得第二个窗口。视频 7 即使宿主峰值 CPU 低于 40%，原生两个第二窗口的呈现帧间隔 P95/P99 仍为 29.71/34.50 ms、29.64/34.72 ms，未通过。
* 视频 4 中 A 回读 60 Hz、B 回读 120 Hz，全窗口实测呈现率分别为 57.91–59.05、80.94–88.00 Hz。视频 8 中 B 为 69.27–71.72 Hz。两组 B 均未达到对应输入的最低呈现率，且存在宿主繁忙、速率变化、源抖动、资源样本缺失或欠载。保持默认行为。
* 视频 5 中旧版两个进程的模拟器 UDP 接收缓冲错误增量 11、38 与视频套接字的丢弃增量吻合，音频套接字均为 0。原生两个进程三项均为 0。视频 6 不启用套接字探针，旧版两轮模拟器全局增量 179、59，原生两轮为 0。全局值不能定位到单一进程，不能据此推断真实网络的丢包率。
* 两轮音频在 48 kHz 下都读到容量 4800 采样帧，A 起播阈值为 4800、B 为 2880。BAAB 第二窗口的有符号音画偏差中位数为 −190.92 / −128.88 / −130.86 / −121.50 ms，ABBA 为 −132.74 / −89.22 / −164.07 / −133.46 ms。负值表示视频较早。两轮各有一个 B 进程累计出现 2 次和 5 次音频欠载，A 的部分样本有起播裁剪。所有第二窗口音频错误计数为零。维持默认 100 ms，实际扬声器与画面同步需实机复测。

### 21.4 额外功能检查

* [加密 128 MiB 双向](../../android/tests/results/avd-large-q35.json)使用 `large_exchange.py`，逐字节检查 4096 块。单次上传 2036 ms、下载 1238 ms、保存 74 ms，进程 RSS 高水位增量 3712 KiB。
* [媒体恢复记录](../../android/tests/results/avd-reoffer-q35.json)使用 `tablet.py --native --media-only --media-cycles 1 --media-pause-ms 4500 --require-reoffer --measure-udp --measure-surface`。计划停发 4500 ms，客户端在 3038 ms 触发重新协商，提前结束停发。两次协商、恢复后的稳定窗口、连接关闭和资源回收都符合预期。无拒绝反馈、解码错误、音频错误或音频欠载。
* 以上脚本还需 `--disposable-emulator emulator-5588 --report <新报告路径>`。视频和音频原始报告按顺序分别交给 `hp_summary.py` 和 `audio_summary.py`，均使用 `--output <新 CSV 路径>`。新增防误操作和时序校验后 Python 回归为 326 项通过。专用模拟器已关闭，端口映射为空。q35 不含后续共享层提交 `601a9a2`、`ffb87fa`、`ac2f00e`，需另行三架构构建和设备回归。

## 阶段二十二，Android 原生候选 q36

共享核心基线 `83b3c3b64e70b42a90c4c64b5f589d3817452f6c`，应用确认输入提交 `df7e804`，本次构建使用 `62daffa2c96c1d0001d7f1d1812839028999cc0f`。核对两个提交的 `crates/ard-core` 树一致，包含 q35 之后的权限失效、文件传输和首帧确认修复。保持开发签名、`top.qyvega.hu.nativeqa.preview`、0.3.5 和版本码 3005。候选号单独写入交付清单。

### 确认输入

旧版“解锁 Mac”在本机验证通过后经普通按键路径输入。现在点击菜单项、显示确认框之前，原生端向本次账户登录申请 `TypingPermit`。同一个活动会话、连接、桌面、画面代次及可写权限必须从确认时一直匹配到 Rust 获得发送锁。许可只用一次，重新打开会替换先前的许可。仅观看切换后恢复、连接变更、同尺寸换屏、尺寸改回原值和 HP 换代都需要重新确认。此检查只能确定桌面，无法识别 Mac 前台控件，保留用户核对输入焦点的提示及系统身份验证。

输入覆盖层恢复焦点后仍需检测拖动、待决粘贴或修饰键，避免被识别成快捷键。保留 1–63 字节 UTF-8、CRLF 合并、Tab、Latin-1 及非 BMP 字符。JNI 参数和临时原生缓冲在用后清零。现有会话持有的登录对象不额外复制到确认回调。普通 IME、快捷键和重配中的普通 F8 按原路径处理。合成回环直接验证发送边界，不请求用户凭据，不触发设备生物识别，不对真实 Mac 做解锁操作。

### 构建与验包

```powershell
./android/build-native.ps1 -Offline -ReuseAac -MaxWorkers 4 -IncludeTests -IncludeProbe -IncludeObserver
python -B -m unittest discover -s android/tests -p 'test_*.py'
```

首次构建需要按前文准备解码器，省略 `-ReuseAac`。本次复用已验证的可替换库和完整源码包。Rust 主机 36 项、Kotlin 273 项、Python 341 项通过。主机与 Android x86_64 的 Clippy 按警告即错误执行，旧版 Kotlin 兼容路径独立编译通过。三种 ABI、六个库的摘要、JNI 入口、DEX、APK 与 ELF 的 16 KiB 对齐、第三方说明和五个 APK 签名均经构建检查。额外的发行目录校验工具只依赖 Python 标准库，完整 SDK 复核还需要 JDK 和 Android SDK Build Tools。

### 独立交付和回退

`native_preview.py --upgrade-from` 要求设备已装文件摘要与提供的旧 APK 一致。回退模式从之前通过的设备记录提取预览 APK 摘要，检查已安装的当前包、目标签名和应用 ID，并只用 `-r` 原地替换。每一步分别要求系统报告冷启动、预览活动持有焦点、可操作主页且无 WebView。仅当最终的升级记录与两个 APK 完全匹配时，`prepare_delivery.py` 才会生成目录。所有输出为本地开发预览。

```powershell
$old = 'android/.qa/rollback-q35/app-preview.apk'
$avd = 'emulator-5588'
python -B android/tests/native_preview.py --disposable-emulator $avd --upgrade-from $old --report android/.qa/first.json
python -B android/tests/native_preview.py --disposable-emulator $avd --rollback-to $old --reference android/tests/results/avd-validation-q35.json --report android/.qa/back.json
python -B android/tests/native_preview.py --disposable-emulator $avd --upgrade-from $old --report android/.qa/again.json
python -B android/tools/prepare_delivery.py --candidate q36 --core 83b3c3b64e70b42a90c4c64b5f589d3817452f6c --build 62daffa2c96c1d0001d7f1d1812839028999cc0f --previous $old --observed android/.qa/again.json
```

要求已有旧包的专用离线 HuNativeQA 模拟器，输出路径和交付目录须为空缺。需复现构建时，先取得本候选的受版本控制源码、签名环境及前一预览 APK。回退材料保留在本机 `android/.qa/rollback-q35`，不在版本库提交二进制文件或签名凭据。交付包可按[随包说明](android-preview.md)在不依赖仓库和设备的环境中重验。独立校验的信任起点为从交付记录另取得的 `SHA256SUMS` 摘要，不能用同目录文件自证来源。

本机交付目录为 `dist/native/android-q36`。[交付记录](../../android/tests/results/avd-delivery-q36.json)把独立核对的清单摘要、六个 ABI 库摘要与最后一次冷启动记录关联。APK 大小 18,233,330 字节，SHA-256 为 `276acfc3e4ceb9060226914aaf68970ac68d0835003893330acb000163b9ea51`。伴随源码包为 12,060,700 字节，保留动态可替换的 FFmpeg 9.0 AAC-ELD 和 HEVC 解码实现、完整源码及重建说明。

```powershell
python -B dist/native/android-q36/verify/check_delivery.py --expected 35145049c7c031014aee30624e3551ab92f3674b4a310d9658e7641cee648ba8
```

[原地升级、回退、再升级](../../android/tests/results/avd-preview-q36.json)均通过。已安装 SHA-256 依次确认为 q36、q35、q36。三次冷启动的系统 TotalTime 分别为 401、268、255 ms，WaitTime 为 409、273、258 ms。三次都找到 75 个节点、19 个非空标签和 11 个可操作控件。没有卸载或清除数据。此结果只验证同签名开发包和专用模拟器，不代表已完成正式包升级或用户资料迁移。

### 三次同条件功能套件

沿用阶段二十一的 `native_validate.py` 命令，使用 6 个虚拟 CPU 的专用 HuNativeQA，API 35、x86_64、2160 × 1440、密度 260、面板模式 120 Hz，离线并仅接合成对端。调试应用和测试包承担以下场景，签名预览只做上面的独立验证。本轮没有访问真实 Mac 或真机。三轮 APK 和源码摘要逐轮入档。

| 顺序和证据 | 通过 / 总数 | 重配应答前已入队视频反馈 | 应答后拒绝旧反馈 | 1080p 提交 Hz | 首包至提交 P50 / P95 / P99 毫秒 |
| --- | ---: | ---: | ---: | ---: | ---: |
| [q36](../../android/tests/results/avd-failed-q36.json) | 45 / 46 | 0 | 1 | 59.8 | 33.569 / 56.833 / 59.474 |
| [q36a](../../android/tests/results/avd-failed-q36a.json) | 44 / 46 | 1 | 3 | 4.3 | 976.357 / 1247.671 / 1267.305 |
| [q36b 冷启动模拟器](../../android/tests/results/avd-validation-q36b.json) | 46 / 46 | 1 | 0 | 59.8 | 26.240 / 42.059 / 44.455 |

* 首轮测试代码误将重配未完成时的拒绝断言同时放在稳定画面之后。修正后要求稳定画面可申请新许可，保留重配中拒绝和旧许可失效的检查。首轮没有保留具体断言栈，不能直接据此断定唯一原因。首轮的应答后旧反馈另记为失败。提交 `c9d1a3c` 只重建了测试 APK，测试包摘要从 `493920d1…` 变为 `d3ee0b84…`，其余五件交付和测试输入字节未变。打包校验按 `a6a7a01` 将测试源码与实际签名包输入分开核对。
* q36a 的两个失败项涉及 HP 回环和硬件键盘、IME、鼠标与会话作用域。1080p 音频累计欠载 125 次，其中采样窗 96 次，音频队列累计丢弃 143 次。只供参考解码的图片累计 316，采样窗 259。没有视频或音频解码错误，也没有接收拒绝。夹具最大发帧间距为 17.524 ms，应用收到首包至进入解码路径 P95 为 39.118 ms，进入解码路径到返回回执 P95 为 1284.168 ms。后者包含排队、解码、回调和调度，不能归结为单独的硬件耗时。各分位数取样集合不同，不能相加。
* q36b 与 q36a 的六件摘要一致。171.3 秒跑完 46 项，无跳过。1080p 单带 AVC 窗口 5280 ms，解码 60 Hz，音频 100 帧每秒，窗口内无仅参考解码、音频欠载或队列丢弃。三次均由合成对端确认 112 个顺序按键边沿和显示选择 `31 → 50 → 150 → 142 → 231 → 全部`。访客、协商超时及显示器用例均未报告夹具失败。q36b 连续上传 32 项，共 131,568 字节。
* [大文件单独复核](../../android/tests/results/avd-large-q36.json)用 `large_exchange.py` 在加密回环上传及下载各 128 MiB，逐字节检查 4096 块。单次上传、下载、保存为 2409、1237、77 ms，应用 RSS 高水位增加 3684 KiB。真实文档提供方、远端卷及元数据兼容性仍待实机验证。

### 重配仍未稳定

[套件三次完整计数](../../android/tests/results/avd-resize-q36.csv)均以 1920 × 1080 开始，拖动后申请 1280 × 720。第一次申请要等双方见到 F8 按下和抬起才应答原尺寸。第二次申请返回目标尺寸，随后只接收一次中心点击。q36b 拖动保持 730 ms。指针、手势和已确认输入在切换期间受限，普通 F8 有效，22 点的小幅变化不触发下一轮申请。

使用同一测试应用，继续做两组独立四轮试验。判定仍按切换应答后旧反馈即失败。应答前非阻塞读取已经到达的反馈时，逐包按上代的完整规则检查，只有验证通过才计入对应的已排队栏。

| 分组 | 四次应答后旧反馈拒绝数 | 结果 |
| --- | --- | --- |
| [原样时序加双端时间戳](../../android/tests/results/avd-resize-trace-q36.csv) | 5、8、0、1 | 四次均失败。第三轮在拖动期间意外收到新协商，尚未应答第二次，不能记作成功 |
| [额外停发 40 ms](../../android/tests/results/avd-resize-quiet-q36.csv) | 0、3、8、3 | 仅第一轮观测项全部满足，四轮都明确排除在验收之外 |

原样时序第 1、4 轮使用应答前队列检查，第 2、3 轮使用历史边界。第一轮的旧反馈出现在第三次应答后 30.863–30.905 ms，第二轮出现在第二次应答后 10.629–42.209 ms 和第三次应答后 0.277–21.177 ms，第四轮出现在第二次应答后 10.735 ms。单独停发组四次均启用应答前队列检查，只在旧媒体停发与该检查之间额外等待，实际等待 40.040–40.497 ms。

主机列以 `time.monotonic_ns` 测量写完应答到对端测试代码处理反馈的间隔。Android 列以 `SystemClock.elapsedRealtimeNanos` 记录本轮操作开始、首帧、按下、释放、重配待决、F8、同尺寸新代、目标切换及稳定时刻，互动期间不回传这些标记。两端时钟不可直接相减。这里没有观测到客户端收齐应答或发出某个反馈包的精确时刻。

共享层 `hp_control/session/mod.rs` 的 `change_stream` 在普通尺寸变化期间保留上代反馈，恢复协商才停发。对应单测为 `ordinary_resize_preserves_feedback_but_recovery_retires_it`。合成对端写出应答即更换校验代次，Android 的加密控制连接和媒体回环桥分别走 15934 与 15935，跨连接在途反馈可以晚于应答被处理。此解释未能区分在途反馈、客户端迟发或调度阻塞。保留所有失败，未修改核心策略、图像质量或判据。

```powershell
# 原样时间戳的第二、三轮在命令中另加 --legacy-feedback-cutoff
python -B android/tests/native_resize.py --disposable-emulator emulator-5588 --trace-handover --report android/.qa/trace1.json
python -B android/tests/native_resize.py --disposable-emulator emulator-5588 --trace-handover --diagnose-quiet --report android/.qa/quiet1.json
# 每次使用新文件，按时间顺序从各组四个文件导出
$traces = 1..4 | ForEach-Object { "android/.qa/trace$_.json" }
$quiet = 1..4 | ForEach-Object { "android/.qa/quiet$_.json" }
python -B android/tests/resize_summary.py --timing --output android/.qa/trace.csv @traces
python -B android/tests/resize_summary.py --timing --quiet-only --output android/.qa/quiet.csv @quiet
```

### 媒体恢复与模拟器负载

[单端媒体记录](../../android/tests/results/avd-media-q36.json)按执行顺序保留 11 次原始报告的 SHA-256、实际采样窗和失败标记。前 3 次属于上方功能套件。第 4 至 11 次均为 1080p60 单带 H.264、独立合成媒体回环，采用默认图像质量和同一调试应用。停发场景要求重新协商并稳定恢复，未设置提交或呈现速率条件。双窗口场景每窗至少 5 秒，要求提交至少 58 Hz，SurfaceFlinger 至少 55 Hz，间隔超过 50 ms 的次数为零，另要求连续性检查通过。

| 序号 | 条件 | 提交 Hz | SurfaceFlinger Hz | 欠载累计 | 首包至提交 P95 毫秒 | 结果和边界 |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| 4 | 重启前停发 | 8.5 | 6.15 | 107 | 490.154 | 3390 ms 触发重新协商，功能恢复，队列丢弃 104 次 |
| 5 | 重启前双窗 | 9.4 / 5.4 | 覆盖不足 | 312 | 773.453 / 877.780 | 失败，队列丢弃 397 次，资源样本不全 |
| 6 | 冷启动后双窗 | 60.1 / 60.1 | 55.72 / 51.13 | 0 | 41.177 / 58.662 | 第一窗有一次间隔超过 50 ms，第二窗呈现速率未达标 |
| 7 | 停发，首次测时探针 | 60 | 55.66 | 2 | 38.445 | 3047 ms 触发重新协商，稳定窗内无欠载，资源样本失效 |
| 8 | 双窗，首次测时探针 | 60 / 59.9 | 56.72 / 59.11 | 0 | 48.279 / 48.922 | 一轮双窗通过，资源样本失效 |
| 9 | 停发，分开测时 | 59.9 | 56.95 | 1 | 47.417 | 3050 ms 触发重新协商，稳定窗内无欠载，资源样本不全 |
| 10 | 双窗，分开测时 | 60 / 60.1 | 55.26 / 58.06 | 0 | 49.170 / 50.383 | 一轮双窗通过，资源样本完整 |
| 11 | 重复双窗 | 60.3 / 59.9 | 54.51 / 54.73 | 0 | 52.702 / 57.409 | 两窗呈现速率未达标 |

第 5、6、11 次各计划运行两个独立进程，首个进程未满足门槛即停止。原始数据保留 `requestedCycles=2` 与 `complete=false`。第 8、10 次各只计划一个进程。停发试验请求 4500 ms，重新协商打断停发。三次重新协商均成功，首轮音画严重退化仍然保留。表内呈现数据来自 SurfaceFlinger，提交速率来自应用回执，首包至提交不含 Mac 采集、编码、传输至首包以及屏幕扫描，不能作为完整端到端延迟。

第 5、6 次主机 CPU 中位数为 32.325% 和 30.968%，主机 GPU 均为 4%，主机视频解码引擎均为 1%。应用主进程 CPU 中位数为 244.759% 和 97.266%，以单核为 100%，前者缺一次进程样本。进入解码路径至回执 P95 分别为 796.225 / 875.120 ms 与 16.732 / 28.580 ms。第 4 至 11 次均未观察到模拟器 UDP 接收缓冲错误增长。模拟器将视频 MediaCodec 标为硬件、音频 MediaCodec 标为软件。NVIDIA 读数是整机利用率，无法据此确认某一路视频的实际解码设备。主机一次约 5.75 核的 QEMU 观察在冷启动阶段，不能倒推故障阶段。

第 7、8 次尝试用应用身份同时读取进程统计和来宾开机时间，系统拒绝后均记为不完整，不能用于资源对照。现有脚本独立读取专用模拟器的公开时钟，仅保留测量间隔。第 10 次共 9 次读取，来宾间隔 14.300 秒，主机间隔界限为 14.260–14.337 秒。第 11 次共 10 次读取，来宾间隔 15.960 秒，主机界限为 15.924–16.005 秒。这两次不支持持续大幅时钟漂移的推测，未覆盖第 5 次故障时段。当前证据表明问题可随模拟器重启显著变化，尚未确认根因。

```powershell
$common = @('--disposable-emulator', 'emulator-5588', '--native', '--media-only', '--measure-udp', '--measure-surface', '--measure-process', '--measure-host-decoder')
# 第 9 至 11 次另加 --measure-guest-clock
python -B android/tests/tablet.py @common --media-cycles 1 --media-pause-ms 4500 --require-reoffer --report android/.qa/reoffer.json
# 一轮双窗用 --media-cycles 1，重复双窗用 2
python -B android/tests/tablet.py @common --media-cycles 2 --media-windows 2 --media-size 1920x1080 --fresh-process --min-commit-hz 58 --min-surface-hz 55 --max-surface-over50ms 0 --require-continuity --report android/.qa/pressure.json
python -B android/tests/media_summary.py --output android/.qa/media.json android/.qa/reoffer.json android/.qa/pressure.json
```

导出工具逐一复查原报告中的性能约束，不合并两轮计数，不将功能恢复标作性能验收。上述试验均为专用模拟器合成负载，不能替代同版本新旧实现 A/B、真机、真实 Mac、长稳、4K 高刷或音画同步验收。q36 仅交付本机开发预览。专用模拟器已正常关闭，确认无遗留端口映射。

## Android 专用重配时钟实验

q36 的跨连接先后关系仍无法由主机单独判定。本次使用独立调试程序 `top.qyvega.hu.nativeqa.resizeclock.debug` 和匹配测试包，专用 Android x86_64 构建显式开启 `hurelay/resize-clock`。普通构建不启用该特性。媒体、输入、重配和原始反馈验收条件不变。共享核心使用同一来宾进程的单调时钟，按三代合并控制线程与媒体线程的完成事件。计时单位为纳秒，原点在本进程内。

每代保存上代与新代编号、完整读取应答时刻、控制端分发、媒体线程处理提交、实际生效时刻，再按音频、视频分别保存成功发送数、最后一次发送调用开始和返回时刻。每包只在工作线程本地记数，仪器结束才通过 JNI 取一次 36 个整数。未开始的探针、非回环连接或缺代记录不能产生完整样本。测试报告不包含地址、报文、密钥、真实账号或设备标识。

### 已执行的隔离条件

共享核心 `c811c89`，JNI 与 APK 构建 `f77f818`，时序及对账脚本 `1bfcfc9`。专用 HuNativeQA 为 API 35、2160 × 1440、6 个虚拟 CPU、120 Hz，关闭网络和音频。仅启动合成回环，不操作真实设备、Mac 或用户数据。一次仪器调用只运行一条独立的三代测试，新的进程重启计时。主机仍按原时序通过加密 RFB 和媒体回环桥执行重配。未暂停或额外延迟媒体。每轮仍要求原始拖动、F8、同尺寸应答、重试、目标画面和中心点击顺序，任何应答后的旧反馈照常判失败。

[16 次原样观测](../../android/tests/results/avd-resize-clock-c811c89.json)按 ABBA、BAAB、ABBA、BAAB 排列。A 在应答前按原方式非阻塞检查已排队反馈，B 用历史截止点，不做这一步。对每一代、每一路都要求“已成功发送 = 应答前本代累计有效接收增量 + 应答后按旧代校验成功但仍被拒绝的反馈”。有效量包含单独记录的应答前合法排队包。只计算第 1→2 和第 2→3 次切代时已结束的旧流，最后活动流没有下次切代，不能填入对账。完整原报、应用、测试 APK、JNI、媒体输入和脚本均按 SHA-256 留档。16 次的控制与媒体记录全部完整，共 32 次换代，64 个音视频通道计数全部吻合。

| 处理 | 满足原有观测项 | 旧视频成功发送 / 有效 / 拒绝 | 旧音频成功发送 / 有效 / 拒绝 | 应答前排队视频 | 读取到分发 / 处理 / 生效中位数，µs |
| --- | ---: | ---: | ---: | ---: | ---: |
| A | 8 / 8 | 1085 / 1085 / 0 | 8 / 8 / 0 | 5 | 169.5 / 438.75 / 645.05 |
| B | 2 / 8 | 1084 / 1075 / 9 | 8 / 8 / 0 | 0 | 250.85 / 602.85 / 729.95 |

9 条拒绝均为旧视频反馈，发生在 6 次 B 试验的 7 次切代。6 次各拒绝 1 条，旧代最后一次发送返回早于来宾读完新应答 3.9202–11.6300 ms。发送由同一工作线程串行完成，所以这些拒绝可以确认对应的发送都在读取之前结束。主机处理这些反馈时已写完应答 272–390 µs。

另一次集中拒绝 3 条，是第 2 组第 4 次的 1→2。旧视频 93 条中应答前验证 90 条，之后按旧代验证但拒绝 3 条。最后一次 UDP 发送始于来宾读完新应答后 246.5 µs，结束于 893.7 µs。控制线程分发发生在读后 346.1 µs，媒体线程处理提交和实际生效分别在读后 1633.3 和 2034.9 µs。这次存在读后发送，不能把所有旧反馈都归因于读取前在途。没有记录每包内容或唯一编号，无法从最后一次时间推断另外两次的确切区间。主机写完应答后于 312–10772 µs 处理这三包，主机间隔与来宾间隔不可相减。

这批程序为带探针的专用调试版，汇总一律标为 `eligible=false`。计时可定位窗口，不能证明正式包的表现或把 q36 的任何已知失败改判通过。每组安装前拒绝已有专用 ID 或残留数据，结束后仅对摘要匹配的自有测试包及目标包卸载。四组前后复核了 q35 回退材料、q36 六件构建输入与本机交付文件、原有调试和预览安装、离线和显示相关设置，全部一致。模拟器已退出且无遗留映射。Python 回归 348 项通过。

### 复现和保留材料

构建要求保留本机 q35 回退目录、q36 构建与交付文件，并使用相同开发签名。先按前文生成 1080p、720p 单带输入。Gradle 的 `--project-cache-dir`、应用输出、JNI 和 Rust 缓存分别隔离在 `android/.gradle/isolatedResizeClock` 和 `android/app/build/isolatedResizeClock` 内。已保留此轮独立编译缓存和 APK。原脚本的重新构建会写同一诊断目录，保留原件时只重跑测试，后续核心变更要同时另设四处输出目录。

```powershell
# 在无已保留诊断原件的独立构建环境中生成调试程序
python -B android/tests/clock_build.py

# 使用已验证的本地调试程序，新输出目录须不存在
$orders = 'ABBA', 'BAAB', 'ABBA', 'BAAB'
$groups = 1..4 | ForEach-Object { "android/.qa/clock-run-$_" }
for ($i = 0; $i -lt 4; $i++) {
    python -B android/tests/feedback_trial.py --disposable-emulator emulator-5588 --order $orders[$i] --output $groups[$i]
    if ($LASTEXITCODE) { throw 'Incomplete diagnostic. Preserve the original outputs.' }
}
python -B android/tests/clock_archive.py --output android/.qa/clock-archive.json @groups
```

试验脚本的退出状态表示时钟记录和对账是否完整，原验收结果单列在每次的 `observedChecksPassed` 和 `failures`。不读取、写入用户剪贴板，不记录报文或账户。

### 与共享核心 e9856a5 的隔离对照

候选核心 `e9856a548990a9099e8f4716fbbe373c143515f0` 在完整读取潜在的 1010 应答后暂停启动旧反馈发送，直到媒体线程提交新代或写端放弃该应答。首次 1110 和单纯的端口通知不触发这个等待。已经进入系统的发送不会被撤回。

隔离脚本提交 `09c8141` 给候选使用单独的 `top.qyvega.hu.nativeqa.resizeclock.candidate.debug` 与测试包，Gradle 项目缓存为 `android/.gradle/isolatedResizeClockCandidate`，输出、JNI 和专用 Rust 目标目录在 `android/app/build/isolatedResizeClockCandidate` 下。脚本拒绝覆盖已有基线 APK。候选诊断 APK SHA-256 为 `882f64ff2a9644fb291d842fafef1fb112285f03884983bc1fc41b8c542654b0`。该 APK 只供回环诊断，本机签名开发预览仍为 q36。

[候选 16 次详细记录](../../android/tests/results/avd-resize-clock-e9856a5.json)和[两批逐项对照](../../android/tests/results/avd-resize-clock-comparison.json)均由原始报告复算。复用同一离线 HuNativeQA、相同启动参数、1080p 和 720p 单带视频、静音帧、相同三代流程和主机时序。每版单独启动模拟器后按 ABBA、BAAB、ABBA、BAAB 各执行一组。顺序中的 A、B 只区分应答前检查方式，两版分时运行，没有交替随机化核心版本。复核了媒体输入、合成端、JNI 时钟及采样算法的摘要，变更包名只涉及调试安装隔离。两个版本合计 32 次会话，每版 32 次切代，音视频各 32 个通道计数全部吻合。

| 时序 | 核心 | 满足原有观测项 / 总场次 | 失败场次 | 按执行顺序的拒绝包数 | 旧视频成功发送 / 有效 / 拒绝 | 有效量中的应答前排队视频 |
| --- | --- | ---: | ---: | --- | ---: | ---: |
| A 应答前检查 | c811c89 | 8 / 8 | 0 | 0、0、0、0、0、0、0、0 | 1085 / 1085 / 0 | 5 |
| A 应答前检查 | e9856a5 | 4 / 8 | 4 | 0、2、0、0、0、1、2、1 | 1021 / 1015 / 6 | 7 |
| B 历史截止 | c811c89 | 2 / 8 | 6 | 1、0、1、3、0、2、1、1 | 1084 / 1075 / 9 | 0 |
| B 历史截止 | e9856a5 | 7 / 8 | 1 | 1、0、0、0、0、0、0、0 | 1051 / 1050 / 1 | 0 |

表内每行旧音频均为 8 条成功发送、8 条有效、0 条拒绝，另有 8 次切代没有旧音频反馈。每版 32 次切代均有旧视频反馈。候选版从读取至分发、媒体线程处理、实际生效的中位数在 A 为 244.6、428.6、625.2 µs，在 B 为 134.25、307.85、490.55 µs。各分位数仅描述当批记录。

| 候选组和组内序号 | 时序 | 切代 | 发送 / 有效 / 拒绝 | 末次发送返回领先读完应答，µs | 主机完成应答至处理旧反馈，µs |
| --- | --- | --- | ---: | ---: | ---: |
| 1 组第 2 次 | B | 1→2 | 92 / 91 / 1 | 13230.7 | 297 |
| 1 组第 4 次 | A | 2→3 | 41 / 39 / 2 | 763.7 | 10422–10452 |
| 3 组第 4 次 | A | 1→2 | 88 / 87 / 1 | 1149.2 | 10498 |
| 4 组第 2 次 | A | 2→3 | 42 / 40 / 2 | 5037.4 | 10575–10590 |
| 4 组第 3 次 | A | 1→2 | 88 / 87 / 1 | 360.0 | 10738 |

基线 31 次视频切代的末次发送返回早于读完应答，另一次的最后一包在读后才开始。这说明该批至少有 1 包在读后开始发送。该次共有 3 包遭拒，不能再为另两包指定区间。在其余切代中，6 条被拒的发包都能确认在读取前结束。候选版 32 次视频切代的末次发送返回全部早于读完应答，未观察到读后开始或跨越读取边界的旧反馈。候选的 7 条拒绝全部属于读取前完成发送的流。每行给出的末包领先时间是该次其他旧包领先时间的下界。不能据此得出任何一包相对主机写应答的时刻，也不能从两批小样本推断统计改善。原有拒绝均保留，严格重配验收仍未通过。

#### 复查候选与对照

已保留原件时无需构建，直接运行测试。新建候选时使用 `python -B android/tests/clock_build.py --slot candidate`，会重写该槽位的诊断 APK，原基线槽位不变。默认基线测试可继续使用前一节命令。以下示例要求专用离线模拟器已启动，且所有输出路径未被使用。

```powershell
$orders = 'ABBA', 'BAAB', 'ABBA', 'BAAB'
$groups = 1..4 | ForEach-Object { "android/.qa/candidate-replay-$_" }
for ($i = 0; $i -lt 4; $i++) {
    python -B android/tests/feedback_trial.py --slot candidate --disposable-emulator emulator-5588 --order $orders[$i] --output $groups[$i]
    if ($LASTEXITCODE) { throw 'Incomplete diagnostic. Preserve the original outputs.' }
}
python -B android/tests/clock_archive.py --slot candidate --output android/.qa/candidate.json @groups
python -B android/tests/clock_compare.py --output android/.qa/clock-delta.json android/tests/results/avd-resize-clock-c811c89.json android/.qa/candidate.json
```

仓库中的两份原始归档可直接传给 `clock_compare.py` 离线复算。Python 353 项回归通过，含两版计数、顺序、时钟边界、错误与混用输入的拒绝测试。四组各自完成安装清理，模拟器已关闭，无遗留映射。两个版本的原始日志、签名诊断包、两套 JNI 及 q35、q36 原件均保留。已清掉候选专用 Rust 临时构建文件 278.1 MiB。

## 阶段二十三，Android 原生候选 q37

从 `22f7da4` 隔离构建至 `dist/native/android-q37`，包含连接指引、标准模式回退开关、显示器选择恢复和输入修复。[交付清单](../../android/tests/results/avd-delivery-q37.json)的校验摘要为 `f0e455e711d3f55e8998e9fc6316a8a08b55719667afb76493340d3d8fd615a5`。按[预览说明](android-preview.md)复核 SDK 签名、非调试标志、入口、三 ABI、许可及解码器源码。专用 AVD 从 q36 [升级、回退、再升级](../../android/tests/results/avd-preview-q37.json)的冷启动分别为 573、457、471 ms，首页控件及保留状态通过。该时间仅到本地首页。已还原 AVD 原始 q36 状态，回退材料保留。

[本轮验收失败](../../android/tests/results/avd-failed-q37.json)。API 35 x86_64 模拟器应用测试 46/46，外层重配在新应答至第一帧前拒收了一条旧视频反馈，另有三条在应答前已排队。启动和访客检查未完成。该次 1080p 单带采样 5.299 秒，60 次提交/秒，收包至提交 P50/P95/P99 为 31.868/48.311/50.008 ms，音频队列未丢弃或欠载。仅为短窗合成数据，未验证真机能耗、实际显示延迟及温机稳定性。Kotlin 283、Rust 37、Python 353 项通过，主机及 Android 目标 Clippy 通过。

## 阶段二十四，0.3.6 版本码与候选 q38

`8127f5d` 的 [q38 交付清单](../../android/tests/results/avd-delivery-q38.json)对应 `dist/native/android-q38`，`SHA256SUMS` 摘要 `600abcb7dec6ae3976d30a2a72ceb70ce9d85a24fa47dd8539e036368f0652b7`。说明采用 `b90371b`。按[预览说明](android-preview.md)确认 SDK 签名、独立包名、非调试标志、入口、三 ABI、16 KiB 对齐、许可与解码器源码。版本码从 3005 提至 3006，旧 q37 无法直接覆盖回退。为测试升级，以 q37 的已核对 JNI 和原有源文件仅对齐版本元数据，所得前置包摘要前八位为 `540b2c7a`。该包在重配时拒绝了一条旧反馈，未作为已通过的回退包。[保留数据升级到 q38](../../android/tests/results/avd-upgrade-q38.json)冷启动到首页 459 ms，检测到 11 个控件。

[专用 HuNativeQA](../../android/tests/results/avd-validation-q38.json)冷启，API 35 x86_64、2160×1440、6 核、3584 MiB、120 Hz，断开外网。Kotlin 292 项、应用 49 项通过。含 7 种访客结果、6 种启动流程、32 个文件顺序上传及重配。重配时应答前已排队 5 条有效旧反馈，应答后拒收 0 条。1080p 单带 5.309 秒窗口提交 59.8 Hz，收包到提交 P50/P95/P99 为 33.802/54.577/56.881 ms，音频无队列丢弃和欠载。验收入口仍为 `native_validate.py`，没有修改反馈和音画标准。

实际操作复核包括读凭据时可退出编辑，失败面板重试保留临时选项，同尺寸重连恢复局部 3 倍放大。断开时旧画面不可操作，旧输入法失效，恢复后仍需手动接管系统快捷键。可见分屏与画中画保留画面，失焦不发送按键。组合键按一次排队，在加密连接中整组发送。仍需实体平板、实体键鼠和显示器切换验证。

**温机未通过。** 随后同一台 AVD 上，单带 1080p60、两窗 `tablet.py --native --media-only --media-cycles 1 --media-windows 2 --measure-udp` 的第二窗仅提交 10.8 Hz，音频累计丢弃 218 个压缩包、欠载 200 次。强制兼容音频的独立进程第二窗为 14.8 Hz、队列丢弃 0、欠载 3 次。冷启动通过不能说明长时间使用已稳定。模拟器媒体经测试专用转发，不能据此推断 ARM 设备的持续性能、温升或续航。

## Android 后台恢复与音视频积压

[第 39 个候选结果](../../android/tests/results/avd-failed-q39.json)保留为失败。独立构建 `92eddc7` 通过签名、三 ABI、16 KiB、源码与许可证检查。离线 HuNativeQA 上从 q38 升级、再回退 q38 分别用 712、666 ms 启动到首页，两次保留数据。292 项 Kotlin、49 项设备用例通过。调整窗口时仍有 3 条旧视频反馈在应答后、新代发图前被拒。没有分包时钟，无法判断发送起点。整体重配门槛未过，保留 q38 作为最近完成该轮验收的预览。

* 声音停滞时，只把尚未确认的压缩单元交给兼容解码器。限制系统解码器继续接收输入的试验中，五次均按序恢复全部 26 个单元。静音、关闭切换和短暂停顿均未触发。
* 追帧只在单路 AVC 已显示、待解码至少 12 帧且积压至少 120 ms、新帧可独立解码时执行。不会清空解码器或改分辨率。两项功能可分别关闭，统计面板说明实际恢复动作。
* 同一台运行中的模拟器，沿用上节负载。调试构建关闭追帧并采样队列，第二窗 4.6 Hz，接包到提交 P95 999 ms，未达最低提交量。开启且不采队列时为 12.4 Hz、468 ms，跳过 21 帧，音频队列丢弃与欠载均为零。两次探针有差别，不能把差值全归给追帧。冷机短窗 59.6 Hz、P50/P95/P99 为 35.3/56.8/61.0 ms，没有跳帧或音频欠载。温机仍不适合作为主力使用依据。

另测 `949f5e6`，访客在后台被测试端断开，返回只提示一次。保存的测试设备在后台超时约 61 秒后手动重连，保留只读、静音、全彩。主动退出不弹窗。提示仅留在当前 Activity，不含登录凭据。

## q40 的日用流程与重配

`15d21ff` 的[整套验收仍未通过](../../android/tests/results/avd-failed-q40.json)。专用断网 AVD 上 Kotlin 292 项和应用 50 项通过，外层窗口重配有 1 条旧视频反馈在应答后、新代画面前被拒，另有 1 条在应答前收到。没有逐包时钟，不能由到达时间倒推客户端读取应答的先后。访客与启动套件未完整结束。签名、三 ABI、16 KiB、源码和许可通过。从 q38 保留数据升级和回退到 q38 冷启动首页分别 384、669 ms，未交付 q40。

* 维护与发现。启动器及快捷键服务的八种语言都能区分预览。实测预览设置可见版本、安装时间、包名、更新提示及系统详情入口。附近设备只更新自己的列表。模拟解析失败、成功及失效回调，确认不会覆盖新地址。另以临时调试包刷新附近列表，已保存卡片的焦点保持。设定 1 分钟后台超时，61,091 ms 后断开，手动重连保留只读、静音和画质。短暂停留可恢复。模拟迟到的唤醒未显示旧画面，未测真机深睡。
* 进入桌面。按下列流程构建 v0.3.6 对照 A 与原生 B，使用相同的模拟设备和加密对端。测试包名称与正式版、预览版分开。交替安装 BAAB、ABBA。启动 Activity，点击已保存设备，读到初始标记后发 F8，等对端确认松键并从应用窗口读回对应标记。8/8 完成。从选设备到回显的中位数 A 2,283 ms、B 873 ms，从启动 Activity 到回显 3,014、1,658 ms。包含读屏开销，未计系统拉起进程，不代表实体键盘或物理显示。一次资源采样不全，不比较 CPU。另测原地升级保留旧版省流量标志、设备和偏好，身份变更时拒绝，恢复匹配后可重连。
* 1080p60 单带。冷机短窗 5.295 秒提交 60 Hz、首包至提交 P50/P95/P99 为 34.40/55.82/60.02 ms，无音频欠载和队列丢弃。温机 `hp_compare.py` 两对 BAAB 各取两窗，8 窗均未满足性能要求，宿主 CPU 未达对照条件。A 提交 14.5–21.6 Hz、B 14.4–23.1 Hz，不能判定胜负。后续离线视频单测 306 帧全部提交，图层回调 226 次。不能用单项吞吐证明完整路径达标。

```powershell
python -B android/tests/native_upgrade.py --build-only
python -B android/tests/native_input.py --disposable-emulator emulator-5588 --mode launch --pairs 4 --seed 1226 --report android/.qa/launch.json
python -B android/tests/native_upgrade.py --disposable-emulator emulator-5588 --report android/.qa/upgrade.json
```

## q41 的窗口切换

`ff7d92f` 的[整套验收失败](../../android/tests/results/avd-failed-q41.json)。离线 HuNativeQA 从 q38 升级、回退到 q38 均保留数据，冷启首页分别为 384、735 ms。APK 签名、三 ABI、16 KiB、源码和许可检查通过。Kotlin 293 项通过，设备 49/50。请求返回前台时，系统仍在进入画中画，WindowManager 随后中止该切换，11 秒内未恢复焦点。独立重配在新应答后、新画面前拒收两条旧视频反馈。访客与启动检查未完整结束。保留 q38，未交付 q41。

## q42 的登录和恢复

`2a7cdf1` [整套验收失败](../../android/tests/results/avd-failed-q42.json)。签名、三 ABI、16 KiB、源码和许可通过。离线 HuNativeQA 保留数据从 q38 升级和回退到 q38，冷启首页分别 348、624 ms。原生单测 295 项、兼容版单测 232 项、应用回归 51 项通过。外层重配两次，4 条旧视频反馈在应答前收取，1 条在应答后、新视频前被拒。访客和启动操作已执行，因重配检查失败，外层验证未完整结束。继续保留 q38。1080p60 单带 5.313 秒提交 60 Hz，首包至提交 P50/P95/P99 为 30.72/55.56/58.80 ms。采样前音频已欠载两次，窗内无新增。

* `3672ec3` 在系统中止画中画请求时恢复全尺寸窗口和输入状态。请求未落实时仍暂停输入。离线模拟器上覆盖实际小窗和未收到切换回调两种情况。
* `8d57258` 对整帧只能软件解码的竖屏，只有硬件明确支持目标尺寸和每秒 240 条带时，才优先四带 AVC。原有整帧硬解优先，显式编码不变。异常的单项能力声明不影响其他候选。能力表单测不等于真机吞吐、耗电和温升。
* `49ae9f5` 原屏可提前重连或取消，虚拟屏保留释放等待。失败报告记录本次会话阶段，切换设备时清掉上次画面统计。实测连续两次激活只消耗一次重试，取消后不再拨号。手动恢复只读、静音和画质，不改保存密码。
* `2a7cdf1` 新建、选择发现的设备和选择未保存密码的账户分别定位地址、用户名和密码。独立包在 2160×1440、620×1190 和 1190×620 检查焦点和无效端口提示。后两种窗口以输入框完整可见为准。实体键盘通过按键事件模拟，未验证真实外设。

q42 之后，连接指南会返回正在编辑的表单。从连接失败页查看指南后也可直接编辑原目标。离线模拟器三种窗口验证草稿和焦点保留。另用系统输入逐字填写回环地址和端口，按 Tab 后切至请求观看，触发拒绝，再由指南进入编辑，地址、端口和访客名均保留。

## q43 的签名预览与回退

`536b4af` 的[本地交付](../../android/tests/results/avd-delivery-q43.json)在 `dist/native/android-q43`，清单摘要 `b2de38c7a7d64f5f817a0864794c3ec29f2c180050c046a5201587091ab776b4`。离线核对签名、非调试标志、三 ABI、16 KiB 对齐和解码库源码。原生路径移除 Tokio，随包许可同步更新。

* [同版本码升级、回退、再升级](../../android/tests/results/avd-preview-q43.json)。在断网的 HuNativeQA 上按 q38 → q43 → q38 → q43 覆盖安装，冷启首页分别 400、685、537 ms。另在 q43 将指针速度从 1.0× 调至 1.25×，覆盖回 q38 和再次升级后均读回 1.25×，最后恢复 1.0×。独立包名，未覆盖正式版，未测跨版本码降级。
* [独立构建验证](../../android/tests/results/avd-validation-q43.json)。Kotlin 单测 295 项、模拟器应用测试 51 项通过。含画中画恢复、访客 7 例、启动 6 例。窗口重配 2 次，旧反馈拒收 0 条，拖动和 F8 按预期完成。此前多次重配拒收的记录保留，单次顺利切换无法证明间歇问题已消失。
* 1080p60 单带 5.291 秒，提交 60.1 Hz，首包至提交 P50/P95/P99 为 30.48/52.59/55.45 ms，音频无队列丢弃和欠载。模拟器使用软件解码，真机持续性能、功耗及温升待验。

在 q42 基础上另作温机交替对照。调整追帧幅度和视频接收批次时，4K60 两组四窗分别丢弃 229/82/24/0、0/395/246/288 个视频套接字包，音频均为零。高刷新率的实际图层刷新与请求频率有差距，主机负载超限，缺少可比较的配对。两项实验均未纳入候选，温机性能仍未通过。

## q44 至 q46 的日常操作

* q44。紧凑窗口（620×1190）里切换指针速度，q43 会退到顶部。现在选中项保持在 y=840，切换 SSH 后选项仍在视口内。系统界面树能读到单选组、选中态和开关。文件选取结果等所属会话回到前台再处理。q43 和 q44 往返安装保留 1.25×。[重配未通过](../../android/tests/results/avd-failed-q44.json)，应用测试 51/51 完成，两次重配有 3 条上一代视频反馈在应答后、新媒体前被拒，未将访客和启动报告算作通过。
* q45。仅在原生虚拟屏跟随窗口时显示“暂停自动调整分辨率”。分屏、旋转时在本地缩放。恢复自动后重新读取窗口，暂停状态随本次重连保留，不更改 Mac 的保存配置。固定尺寸和共享屏不显示此项。
* q46。断网 API 35 临时平板启用应用锁，使用系统设备凭据，按 q43 → q45 → q46 覆盖安装。填写测试地址和名称，回到桌面，再进入应用并取消系统验证。q43 和 q45 的完整界面树都含 94 个节点、5 个编辑框和测试地址。q46 锁定时完整树 6 个节点，精简树 3 个，均无编辑框或测试文本。再次验证后 q43 丢失两项，q45、q46 均恢复。草稿只随当前进程保留。已连接时保留渲染表面，锁定期间只允许操作解锁界面。未验证真机指纹和第三方读屏。

**q46 仍未通过整套验收。** [独立构建记录](../../android/tests/results/avd-failed-q46.json)对应 `5d10ce1`。三 ABI、16 KiB 对齐、签名和许可通过，Kotlin 原生 296 项、兼容版 232 项。独立升级包 4 项编辑器检查和 v0.3.6 的保存、身份确认及恢复通过。应用 51/51 完成，含拖动、F8、中心点击及暂停跟随后的窗口变化。旧视频反馈在应答前收取 2 条，应答后、新媒体前拒收 4 条，启动和访客报告未完成。另测 1080p60 单带 5.303 秒，提交 59.9 Hz，首包至提交 P50/P95/P99 为 30.76/48.91/51.21 ms，音频无队列丢弃和欠载，有 30 ms 扩展。

模拟器两次冷启动发现上轮装入的 q43 缺少 ZIP 结尾，保留数据用相同已核验签名包覆盖修复。q43 → q46 → q43 冷启首页分别 200、369 ms，1.25× 可回读，最后恢复 1.0×。执行来宾同步和正常关机后再次冷启动，核对 q43 安装包哈希和 1.0× 成功。没有确认损坏原因，未将模拟器持久化问题归因于真机。未交付 q44 至 q46。

## q47 的重试与升级

`ff8fc43` [本地包](../../android/tests/results/avd-delivery-q47.json)位于 `dist/native/android-q47`，清单摘要 `165c5480b3f50c0398f8916effeeff12ee974f803cca106851f9057e9bdb30dd`。含前述操作与锁屏修复。原机重试保留显示器和相同画面尺寸的视图，正常新开不继承上次裁剪。

* [覆盖和回退](../../android/tests/results/avd-preview-q47.json)。API 35、2160×1440，q43 → q47 → q43 → q47，冷启动首页分别为 281、417、323 ms。回退和再升级都保留 1.25×，最后恢复 1.0×。再升级后读取设置时一次 ADB 超时，重进后确认。独立测试包另通过 4 项编辑器检查和 v0.3.6 保存、身份变化与重新连接。
* [自动化](../../android/tests/results/avd-validation-q47.json)。Kotlin 296 项，AVD 51/51 及全部测试端核对通过。两次重配有 4 条应答前旧视频反馈，拒收 0 条。既往间歇问题继续跟踪。1080p60 单带 5.324 s，提交 59.9 Hz，首包至提交 P50/P95/P99 为 32.398/50.653/57.54 ms。音频无丢弃或欠载，仅作为功能样本。
* 另用隔离的测试 APK 做四次加密回环。关闭自动重连，从主屏 31 切到左屏 50，放大 2.5 倍并暂停控制。主动触发错误后点提示里的“连接”，左屏编号变成 150，画面位置、缩放和只读状态保留。恢复控制并切到合并视图后让对端结束连接，再次重试仍为合并视图和原缩放。正常断开重开回到主屏，未带入缩放。用例首次模糊匹配到标题，改为精确匹配按钮后完成。此项未计入 51 项。尚无多屏 Mac 与 Android 真机对照。

## q48 的手动刷新

`9f4c714` 在原屏和标准模式的工具条提供刷新，静音保留在菜单，高性能模式保留快捷静音。共享核心按实际视频通道选择关键帧请求或非增量整屏请求。模拟器仅观看时点击刷新，检查先前局部覆盖的像素恢复。高性能会话另实点菜单，测试端从零到一次有效刷新请求，只有一轮协商，未收到按键或指针，上传和下载列表均为空。该次计数脚本末尾误将两个空列表与数字零比较而报错，应用测试成功，另外复核了安装摘要与空端口映射。

[整套验收失败](../../android/tests/results/avd-failed-q48.json)。原生与兼容版单测 296 / 232 项，应用 51/51。两次重配中 2 条旧视频反馈在应答前排队收取，另 2 条在应答后、新媒体前被拒。启动和访客检查未完整结束。单带 1080p60 采样 5.321 秒，60.1 Hz，首包至提交 P50/P95/P99 为 33.45/50.47/56.28 ms，无音频欠载或排队丢弃。独立包 q47 → q48 → q47 → q48 冷启动 320、285、276 ms，保留 1.25×，最后恢复 1.0× 并回退到 q47。未交付 q48。

## q49 的仅观看缩放

`3c131c9` 让仅观看的用户也能双指缩放、单指平移，或从菜单放大两倍和恢复完整桌面。手势只改变本地视图，切回控制和重连时不把余下动作传给 Mac。原生和兼容构建分别通过 296、232 项单测。

* API 35 平板模拟器实测切换仅观看后双指缩放、恢复与像素检查。另用隔离测试包直接以仅观看进入高性能加密回环，点放大、向左拖动 908 像素、适应窗口并刷新。冷启动专项只有一轮协商，无拒收，刷新请求从 0 增至 1，按键、指针、上传和下载均为零。此前一次检查时菜单已收起，另一次热机边读界面边截图出现四轮协商。冷启动时减少了界面抓取，无法区分负载和开机状态的影响。
* [热机未通过](../../android/tests/results/avd-failed-q49.json)。应用 50/51，重配测试拖动期间会话提前结束，只发出 152 帧，尚未发出首次改尺寸请求。单独跟踪时拖动 741 ms 并完成两次重配，但发出第二轮协商消息后 11.102 至 21.644 ms 内拒收了 6 条旧视频反馈。尚无证据将两次失败归为同一原因。
* [相同包冷启动复测](../../android/tests/results/avd-validation-q49.json)。应用 51/51，启动、访客、两次重配、32 件顺序上传及其余对端核验通过，重配期间旧反馈排队和拒收均为零。单带 1080p60 采样 5.311 秒，60.2 Hz，首包至提交 P50/P95/P99 为 31.312/51.762/52.806 ms。热机前一轮 58.5 Hz，对应 61.147/100.693/115.389 ms。两轮音频均无欠载或排队丢弃。此处为模拟器短样本，尚无真机续航、发热或长时稳定性结论。
* [本地开发验证包](../../android/tests/results/avd-delivery-q49.json) 位于 `dist/native/android-q49`，签名、三 ABI 和非调试属性已核验。[双向覆盖](../../android/tests/results/avd-preview-q49.json) q47 → q49 → q47 → q49，冷启动首页分别 550、437、461 ms。回退与再升级都保留 1.25×，最后恢复 1.0×。当时推荐试用 q47。

## q50 的拖动与分屏

`517b8a8` 在用户松开手指或鼠标后才请求标准虚拟屏尺寸。专用模拟器同一测试包对照，q49 在按下 257 ms 后仍持键时发出请求，q50 持续拖动 956 ms，松手 150 ms 后发出一次。高性能模式独立测试拖动 734 ms，完成 F8、两次重配及新坐标点击。另加入[接收停顿提示](windows.md#首帧取消和接收停顿)，不改自动分辨率策略。

[热机与交付记录](../../android/tests/results/avd-validation-q50.json)合并保留。单测 297 项、API 35 模拟器 51 项、六组启动、七组访客及 32 件顺序上传均通过。重配前排队 1 条视频反馈，拒收 0 条。1080p 单带 5.329 秒、59.8 次提交/秒，首包至提交 P50/P95/P99 为 26.534/41.481/43.460 ms，无音频欠载或排队丢弃。q49 热机中断原因尚未确定，未完成真机、功耗和持续性能验收。

`dist/native/android-q50` 含三 ABI 非调试包、源码和校验工具。q49 → q50 → q49 → q50 冷启动首页 557、574、548 ms，每次在界面核实指针 1.25×，最后恢复 1.0×。保留 q49 作直接回退。

## q51 的播放恢复与热机表现

[功能套件与双窗结果](../../android/tests/results/avd-validation-q51.json)分开记录。专用离线模拟器的调试构建通过单测 291 项、应用 51 项、启动 6 组、访客 7 组和顺序上传 32 件，重配未拒收反馈。单带 1080p60 的 5.304 秒窗口提交 59.3 Hz，首包至提交 P50/P95/P99 为 31.49/57.79/105.50 ms。按[共享恢复步骤](windows.md#播放中断后的首次高性能重连)断开，6024 ms 后仍用高性能，两次各发 120 帧、200 个音频包，收到 112、118 帧确认。早期试验复用 ADB 转发时一次重连无视频反馈。复现脚本每次拨号单建转发，尚未确定早期失败原因。

**热机持续性能未通过。** 按 q36 双窗命令运行一次，记录中 pressure 含进程和显卡采样。light 去掉这两项，normal 临时以普通优先级运行专用模拟器后还原。三轮提交 16.8–35.2 Hz，SurfaceFlinger 11.78–25.12 Hz，均有超过 50 ms 的间隔。首轮两窗解码 57.3、59.7 Hz，积压期间分别有 200、174 帧仅作参考。threads 关闭呈现采样，尝试读取应用线程计时但未获得有效差值，来宾 UDP 接收缓冲区错误增量 40。无法仅据此定位瓶颈，未在 ARM 设备复核。

`dist/native/android-q51` 为三 ABI 独立非调试预览，q50 → q51 → q50 → q51 冷启动首页 624、591、570 ms，保留应用数据。未升级正式包。

## q52 的首帧断线与换屏

`4bff6d8` 的共享重试规则见 [Windows 与 Android 的首次重拨](windows.md#拖动窗口与首次重拨)。用 `mac_fixture.Session` 完成认证，320 ms 后在首帧前关闭测试连接。q51 第一次没建立连接，重测认证后未重试。q52 在 515 ms 后重新拨号并显示画面，未发送按键。已播放的高性能连接中断后另测 6049 ms 恢复高性能，第二段断开测试前发送 66 幅和 109 个音频包。q51 → q52 → q51 → q52 覆盖启动各 882、727、797 ms，数据保留。

[整套测试两次未通过](../../android/tests/results/avd-failed-q52.json)。热机应用通过 51 项，冷启动通过 50 项，四带解码启动超时。两次重配各拒收 1 条上代反馈，均在应答后、新媒体前。冷启动音频累计欠载 8 次。未交付 q52。单跑解码用例通过时仍能看到平台向过期表面输出的错误，不能据此认定冷启动超时只有这一个原因。首次构建还运行了已删除的 Kotlin 单测类，清理编译任务输出重新构建后 289 项通过，重连间隔测试已迁入 Rust。

## q53 解码表面交接

`d2d0eb8` 会立即隐藏旧画面，在解码器和渲染器释放表面后再移除，异常关闭有兜底。单跑 `CodecAndroidTest#productionCodecSurfacesAndAacEldOutput`，q52 在三条路径中出现过期状态和弃用缓冲队列报错，q53 覆盖同样的路径，20.1 秒通过，未见上述两种错误。未证明所有设备都能正常交接。

[模拟器复测与签名预览](../../android/tests/results/avd-validation-q53.json)。热机整套超过 240 秒，换屏拒收一条旧反馈，单带 33.7 Hz，音频累计欠载 4 次。当时 Windows 仍在编译和实连。独立冷启后用同一 APK，289 项 Kotlin 和 51 项设备用例通过，换屏无拒收，单带 59.9 Hz，音频无欠载。随后按 q36 的 1080p 双窗命令复测，解码 60.1/59.5 Hz，提交 42.5/34.8 Hz，SurfaceFlinger 27.37/21.65 Hz，仍未达到持续性能门槛。

`dist/native/android-q53` 为独立签名开发包，三 ABI 及源码校验通过。q51 → q53 → q51 → q53 启动到首页 776、627、627 ms，均保留设置。没有覆盖正式版。

同一台热机继续跑 `hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --size 1920x1080`，顺序 BAAB。A 为旧调试客户端，B 为 q53 调试客户端。每轮两窗的 SurfaceFlinger 帧率依次为 21.62/12.14、11.51/8.34、12.50/8.94、13.58/12.69。各轮主机 CPU 峰值 45–52%，四轮均标记主机负载和性能不通过，两对都不具备比较条件。另两次只读线程采样时提交为 47.3/38.4 和 47.0/35.3 Hz，个别线程读数超过单核 100%，不作归因。
