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
