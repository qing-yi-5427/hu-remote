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
