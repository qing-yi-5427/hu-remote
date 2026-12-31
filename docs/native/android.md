# Android 原生客户端

[首次连接与手势](../../android/README.md) · [原生回环步骤](../../android/tests/LOOPBACK.md#原生版) · [功能覆盖](coverage.md) · [正式版验证](README.md)

## 从源码找到运行路径

| 任务 | 从哪里看 |
| --- | --- |
| 登录、设备发现、触屏和实体键鼠 | [Kotlin 界面](../../android/app/src/main/java/top/qyvega/hu)与[原生查看器](../../android/app/src/native) |
| 会话、剪贴板、文件和连接恢复 | [Android JNI](../../android/relay/src/native) 调用 [Rust 共享核心](../../crates/ard-core/src) |
| 编译与打包 | [根构建入口](../../build.ps1)、[本机原生库](../../android/build-native.ps1)、[APK 检查](../../android/tools/verify_native.py) |
| 自动化检查 | [主机用例和模拟对端](../../android/tests)、[设备用例](../../android/app/src/nativeAndroidTest) |

Gradle 和 Rust 默认选择原生实现。旧版通过 `./build.ps1 Android -Legacy` 或 relay 的 `--features legacy` 单独构建。两条路径使用不同的资源目录、测试包名和运行依赖。APK 的签名和 ABI 检查只说明包的组成。请另做首次连接、断线恢复、输入和显示验证。

## 验证范围

- **配置升级**　正式包、开发预览和调试包的数据相互独立。覆盖安装在同一签名渠道中验证。以旧包保存的设备、账号、只看模式、主题和同步方向为基线，覆盖后检查启动、连接和设置。不要用卸载重装验证迁移。
- **模拟器**　用专用离线设备执行 `native_validate.py`。主机的目录测试和 Kotlin 用例不能替代设备执行。区分完整套件、冷启动和多轮热机结果。v0.4.1 的功能回归通过，暖机后实际显示帧率仍有明显下降，见[对应记录](README.md)。
- **性能**　同时记录收到媒体、解码输出、提交和系统图层的实际显示。报告 P50、P95、P99、丢帧和音频欠载。固定分辨率、色彩、刷新率、主机负载和发送内容，交替执行新旧版。主机过载、没有对齐的时间窗口或缺少参考端时，不据此判定性能通过。
- **真机**　离屏解码不覆盖触控、键鼠、物理显示器、音频播放和无线网络。平板的长时间耗电、发热、多显示器切换和真实 Mac 日常体验仍需单独验收。历史 [Mac 接入模拟器的 13 轮记录](../../android/tests/results/avd-lan-q28.csv) 也不能替代真机。

## 复核重配时钟实验

窗口大小变化时，旧视频反馈与新的协商可能交错。用合成对端比较旧反馈实际发送、接收和拒收的时间。时钟报告只用于诊断，不能将拒收记录算作通过。[原始说明和失败案例](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/docs/native/android.md#android-专用重配时钟实验)保留了设备条件、各次结果和复现限制。

在仓库根目录运行下列命令，可从两份原始输入重新生成比较结果，并验证三个文件一致。无需连接设备或安装旧 APK。

```powershell
python -B -m unittest android.tests.test_feedback_trial
```

[基线](../../android/tests/results/avd-resize-clock-c811c89.json) · [候选](../../android/tests/results/avd-resize-clock-e9856a5.json) · [比较](../../android/tests/results/avd-resize-clock-comparison.json) · [计算代码](../../android/tests/clock_compare.py)

## 迁移记录索引

早期数据来自不同候选版本，需按对应提交复核。[完整阶段记录](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/docs/native/android.md)与[逐轮数据，包括失败记录](https://github.com/qing-yi-5427/hu-remote/tree/e926a15cf3de8a3536895234a1f7602124c2836a/android/tests/results)固定在 v0.4.1。若本地 Git 有该提交，可离线执行 `git show e926a15cf3de8a3536895234a1f7602124c2836a:docs/native/android.md`。需要完整文件树时，用 `git worktree add --detach .work/history-041 e926a15cf3de8a3536895234a1f7602124c2836a` 在独立目录查看。

- [原屏、标准虚拟屏、HP、JNI 和解码器接线](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/docs/native/android.md#基线架构与迁移顺序)
- [真机离屏、AAC 和只读局域网测试](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/docs/native/android.md#第一轮真机离屏结果)
- [多显示器、输入、剪贴板与权限](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/docs/native/android.md#阶段十四启动授权显示器和剪贴板)
- [高刷新率与自动分辨率](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/docs/native/android.md#阶段二十虚拟屏重配和高刷新率)
- [重配时钟采集脚本](https://github.com/qing-yi-5427/hu-remote/tree/e926a15cf3de8a3536895234a1f7602124c2836a/android/tests)依赖 q35 的本机回滚目录、q36 的 APK 和私有临时测量目录。仅检出源码无法重建这些原始设备状态。[构建](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/android/tests/clock_build.py) · [交替采集](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/android/tests/feedback_trial.py) · [汇总](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/android/tests/clock_archive.py)
- [后台恢复与热机](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/docs/native/android.md#android-后台恢复与音视频积压) · [仅查看与缩放](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/docs/native/android.md#q49-的仅观看缩放) · [拖动和分屏](https://github.com/qing-yi-5427/hu-remote/blob/e926a15cf3de8a3536895234a1f7602124c2836a/docs/native/android.md#q50-的拖动与分屏)

以下为历史真机离屏样本和切换至正式版之前的最后一轮预览，保留相应的失败和复测结果。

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

## q53 解码表面交接

`d2d0eb8` 会立即隐藏旧画面，在解码器和渲染器释放表面后再移除，异常关闭有兜底。单跑 `CodecAndroidTest#productionCodecSurfacesAndAacEldOutput`，q52 在三条路径中出现过期状态和弃用缓冲队列报错，q53 覆盖同样的路径，20.1 秒通过，未见上述两种错误。未证明所有设备都能正常交接。

[模拟器复测与签名预览](../../android/tests/results/avd-validation-q53.json)。热机整套超过 240 秒，换屏拒收一条旧反馈，单带 33.7 Hz，音频累计欠载 4 次。当时 Windows 仍在编译和实连。独立冷启后用同一 APK，289 项 Kotlin 和 51 项设备用例通过，换屏无拒收，单带 59.9 Hz，音频无欠载。随后按 q36 的 1080p 双窗命令复测，解码 60.1/59.5 Hz，提交 42.5/34.8 Hz，SurfaceFlinger 27.37/21.65 Hz，仍未达到持续性能门槛。

`dist/native/android-q53` 为独立签名开发包，三 ABI 及源码校验通过。q51 → q53 → q51 → q53 启动到首页 776、627、627 ms，均保留设置。没有覆盖正式版。

同一台热机继续跑 `hp_compare.py --disposable-emulator emulator-5588 --refresh 120 --pairs 2 --windows 2 --size 1920x1080`，顺序 BAAB。A 为旧调试客户端，B 为 q53 调试客户端。每轮两窗的 SurfaceFlinger 帧率依次为 21.62/12.14、11.51/8.34、12.50/8.94、13.58/12.69。各轮主机 CPU 峰值 45–52%，四轮均标记主机负载和性能不通过，两对都不具备比较条件。另两次只读线程采样时提交为 47.3/38.4 和 47.0/35.3 Hz，个别线程读数超过单核 100%，不作归因。
