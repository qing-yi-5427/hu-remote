# Windows 原生 H.264 视频

## 解码与呈现

在 4 条带并允许使用 NVDEC 时，首选旧版已有的 NVDEC 设备路径。其他 H.264 配置由 `macdesk-studio/src/avc_native` 在单个窗口的视频工作线程内处理。所有路径共用 `CaptureQueue`、D3D11 图层池、DirectComposition 窗口、稀疏画面合成、Catmull-Rom 色度重建、光标亮度采样、SDR 与 scRGB 输出。Mac 端不安装组件。

1. 从 System32 按需打开 Media Foundation。使用 [Microsoft H.264 MFT](https://learn.microsoft.com/en-us/windows/win32/medfound/h-264-video-decoder)、[DXGI 设备管理器](https://learn.microsoft.com/en-us/windows/win32/medfound/supporting-direct3d-11-video-decoding-in-media-foundation) 与受保护的同一个 D3D11 设备。检查 D3D11 视频格式、尺寸和 MFT 感知能力。开启 [MF_LOW_LATENCY](https://learn.microsoft.com/en-us/windows/win32/medfound/mf-low-latency) 和 [H.264 特有 VT_UI4 类型的 ICodecAPI 属性](https://learn.microsoft.com/en-us/windows/win32/medfound/codecapi-avlowlatencymode)。
2. 只接受携带 `IMFDXGIBuffer`、D3D11 解码绑定标志且由同一设备提供的 NV12 解码纹理。只在 GPU 上复制所选子资源到可采样的纹理，着色器把可见区按 SPS 裁剪装入共享 R8 图层。正常播放仅在需要光标取样时回读小块亮度。QA 全图回读只编进测试。
3. 初始协商不能提供这个图面时转 OpenH264。第一张图面交付前，最多保留 16 个压缩单元且总计不超过 8 MiB，以便回放到软件解码器。已交付图面后出现错误走会话恢复。没有可用的 D3D11 设备时，软件渲染可使用 WARP。后端诊断分别为 `mf-d3d11`、`openh264-d3d11`、`openh264-warp`。硬件路径以实际输出图面为准。
4. OpenH264 的三个 I420 平面在有效期内用原行跨度直接上传，着色器只改变 U/V 读取位置。没有 CPU 色度交错缓存。单独验证共享着色器的标准色域 8 位和线性 scRGB FP16 两类输出，所有像素都与原有 NV12 路径比较。未使用 openh264 0.9 的实验性 `num_threads` 接口，包装层在初始化之后设置该参数，上游会重建未初始化的线程上下文。

本机 Apple 高性能流使用 High 5.2、4:2:0、16 个参考图面、显式 POC。微软文档列出的保证范围到 High 5.1，故此型号上的成功不能代表所有驱动。当前正式逻辑不改写远端 SPS、不主动清空在用参考帧。Mac 真机首轮由于过早认定硬件不可用而回退软件，队列溢出并重连。调整初始探测边界后，4K 四条带实测第 17 个输入触发首批 16 个输出，随后有 1 个输入在途。两次短程观测分别为 703 与 623 次提交，末次 2812/2813、2492/2493 个已解码/已提交单元，无重连。任务总表的运行条件见 [性能记录](performance.md)。

## 重复测试

需要 Windows 10/11、pywin32、带 libx264 的 FFmpeg、Rust 和已缓存的锁定依赖。HEVC 用例还需 libx265。测试程序只在单独新建且不切换到前台的 Windows 桌面创建窗口。素材由 FFmpeg testsrc2 生成。默认只检查首个图层的所有字节，另核对提交、每个 DON 及 64×64 光标区域。若本机没有对应设备，请将该行标为未验证。

```powershell
python -B qa/native/avc/run.py --release --mode hardware --adapter NVIDIA --frames 120
python -B qa/native/avc/run.py --release --mode hardware --adapter AMD --frames 120
python -B qa/native/avc/run.py --release --mode nvdec --frames 120
python -B qa/native/avc/run.py --release --mode nvdec --frames 8 --all-pixels
python -B qa/native/avc/run.py --release --mode nvdec --hevc --frames 8 --all-pixels
python -B qa/native/avc/run.py --release --mode software --adapter NVIDIA --frames 120
python -B qa/native/avc/run.py --release --mode software --adapter AMD --frames 120
python -B qa/native/avc/run.py --release --mode warp --frames 8
python -B qa/native/avc/run.py --release --mode hardware --adapter NVIDIA --apple --all-pixels
python -B qa/native/avc/run.py --release --mode hardware --adapter NVIDIA --apple --ordered --all-pixels
python -B qa/native/avc/run.py --release --mode software --adapter NVIDIA --apple --all-pixels
```

2026-12-28 再次验证 8 个合成采集周期。AMD Radeon Graphics 与 NVIDIA RTX 5090 D 的 Media Foundation 路径均通过 1366×768、1920×1080 单流及 3840×2160 四条带，分别 48/48 单元全部匹配。RTX 5090 D 的 NVDEC 经 CUDA 与 D3D11 互操作后，4K 四条带 H.264 4:2:0 与 HEVC 4:4:4 各有 32/32 单元匹配。比对的是硬件解码后、显示转换前图层上的完整 YUV 字节。硬件回读仅编入单元测试，不据此推断正常播放帧耗时、物理色准或屏幕显示延时。裸流的参考解码使用固定顺序并禁用重采样帧率，避免 FFmpeg 对较短的 240 Hz 条带序列误判为 25 Hz 后丢弃参考帧。

`--apple` 生成 High 5.2、16 参考图面、12 位 frame_num、13 位 POC LSB 的 3840×544 条带，首个 IDR 后跟三个非 IDR 的 I 条带。此合成流与实机的参考帧标记行为仍有差异。`--ordered` 仅对这个已知无重排的合成序列明确声明零重排序，保留全部参考图面。测试先用 FFmpeg 验证修改排序头部前后的全部解码样本散列相同，再逐个读取 GPU 图层与全部 NV12 字节比较。24 个采集周期、96 个条带时，AMD 和 NVIDIA 两种 MF 模式及 NVIDIA 上的软件回退均 96/96 一致。未声明零重排时 MF 在合成片段末尾仍有 16 个待输出条带，软件回退有 1 个。测试仅到达已知结束点后执行 [MFT 排空](https://learn.microsoft.com/en-us/windows/win32/medfound/mft-message-command-drain)。声明零重排后两种 MF 均为 0 个待输出。没有把排空后提交成功计作静止画面即时更新。

## 合成时序与限制

2026-12-28 本机 Windows，Release 构建。下面是普通 testsrc2 的 3840×2160、4 条带一次批量输入至 D3D 提交的调用耗时，单位毫秒。连续推送、不限帧，去掉首个附带校验的采集周期。每次重放都生成相同参数的输入。除 WARP 外每次 120 个采集周期，全部提交。WARP 仅测 8 个，不能据此评估尾延迟。各次运行未隔离整机 GPU 负载，数字仅用于定位开销。

| 路径 | P50 | P95 | P99 |
|---|---:|---:|---:|
| NVIDIA GeForce RTX 5090 D，NVDEC | 2.094 | 3.208 | 3.494 |
| 同卡，MF+D3D11 | 1.761 | 3.038 | 3.650 |
| 同卡，OpenH264+CPU 交错 | 8.633 | 11.161 | 17.475 |
| 同卡，OpenH264 直接三平面 | 6.435 | 7.306 | 8.404 |
| AMD Radeon(TM) Graphics，MF+D3D11 | 14.937 | 15.949 | 17.750 |
| 同卡，OpenH264 直接三平面 | 15.193 | 16.584 | 17.572 |
| OpenH264+WARP | 61.874 | 70.155 | 70.155 |

显卡驱动的提交返回时间不等于显示器实际呈现时间。以上不包含网络、音频、输入和屏幕扫描，不能替代同条件正式版 A/B。软件光栅化在 4K 未达到 60 fps。本机真实 Mac 的 OpenH264 软件回退仍出现输入队列溢出，未通过验收。QA 构建可组合 `HU_REMOTE_DISABLE_NVDEC=1` 和 `HU_QA_AVC_SOFTWARE=1` 在同一显示适配器上复测。分辨率、图层预算及队列上限保持不变。

## 软件解码线程的隔离验证

仅在测试二进制中，直接使用静态链接的 OpenH264 API，在 Initialize 之前设置线程数。输入、输出描述及压缩数据的生命期覆盖全部工作线程。下面的命令在私有桌面分别验证常规单线程、原生 2 工作线程和 3 工作线程，要求合成单流的每一个字节匹配参考。

```powershell
foreach ($workers in 0,2,3) {
    python -B qa/native/avc/run.py --release --mode software --adapter NVIDIA --small --all-pixels --frames 24 --workers $workers
}
```

2026-12-28 本机的 1366×768 序列三种模式都通过 24/24 单元的像素验证。收到最后一个压缩帧时，三种模式的待输出帧数分别是 0、2、3。后两种要显式结束码流才能在这次测试中交付全部图像。静态桌面可能长时间没有新输入，不能把这种积压转移给用户。因此仅保留测试，实时软件路径继续使用原解码模式。首次图层编译落在不同的输入上，这组小样本的分位数不能代表持续吞吐。

## x64 汇编构建与对照

2026-12-28 在本机 Release 的四条带软件回退上，检查到 OpenH264 构建脚本曾静默改用纯 C++。为比较 CPU 侧解码，测试把两份构建分别放到独立 Cargo 目录。对照组设置 `OPENH264_NO_ASM=1` 并校验构建记录，实验组利用 [NASM 3.02 官方 win64 包](https://www.nasm.us/pub/nasm/releasebuilds/3.02/win64/nasm-3.02-win64.zip) 构建。归档 SHA-256 为 `161d0bfaff53c2f9e9f3e69fd0672323ebabafd1268976a5cec11be92a19aee7`，同时对照 [Scoop 清单](https://github.com/ScoopInstaller/Main/blob/master/bucket/nasm.json)。已下载的归档可用 `--archive` 指定。只向独立编译子进程传入 `NASM` 的绝对路径，不进行系统安装，也不随应用打包。两次都按本次 Cargo 报告的输出路径检查 common 和 decoder 静态库的 MSVC 链接符号，防止误用旧的缓存或 NASM 失败后未察觉。

```powershell
python -B -m unittest discover -s qa/native/avc -v
python -B qa/native/avc/simd.py --adapter NVIDIA --apple --split --frames 8 --all-pixels
python -B qa/native/avc/simd.py --adapter NVIDIA --apple --split --frames 120 --rounds 4
```

`--split` 将每张 3840×2176 的 testsrc2 合成画面沿高度切为四个不同的 3840×544 条带，仍裁出 2160 行显示。两组复用完全相同的压缩字节，逐轮交换运行顺序。8 次采集时两组各 32/32 输出与 FFmpeg 逐字节一致。另在 RTX 5090 D 上运行 4 轮各 120 次，首条带以外关闭测试回读。以下为一次采集的推送到提交毫秒数。末尾同样需显式结束才能交出最后一个单元。

| 轮次 | C++ P50 / P95 / P99 | 启用汇编 P50 / P95 / P99 |
| --- | --- | --- |
| 1 | 11.812 / 12.312 / 13.661 | 11.824 / 12.672 / 13.420 |
| 2 | 12.141 / 13.427 / 15.830 | 11.692 / 12.611 / 13.223 |
| 3 | 11.850 / 12.793 / 13.287 | 11.819 / 12.833 / 13.484 |
| 4 | 11.776 / 12.881 / 13.255 | 11.707 / 12.925 / 13.184 |

前期整机负载变化时另有 3 轮，同一指标 P95 分别跨 16.093–40.137 和 13.645–47.544 ms。去掉 `--split` 的相邻条带相似序列另测 3 轮，P50 分别为 14.856–15.236 和 15.007–15.500 ms。尚未看到稳定的收益，暂不改变生产构建策略。以上验证的是构建产物中有对应汇编实现，不能据此确定每个输入调用了哪些 CPU 指令，也不能代表真实桌面的软件回退已经达标。

## 许可证

现有 `tools/generate_license_catalog.py` 纳入 openh264-sys2 随附的上游 LICENSE。按 [OpenH264 源码许可](https://github.com/cisco/openh264/blob/master/LICENSE) 保留 BSD 两条款及通知。当前回退从源码构建，请在任何分发前另核实适用的专利许可。不能据此声称适用 [Cisco 官方二进制的许可费安排](https://www.openh264.org/faq.html)。FFmpeg、libx264、libx265 在以上测试中只用于离线生成和核对样本。
