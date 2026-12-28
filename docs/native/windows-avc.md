# Windows 原生 H.264 与 HEVC 视频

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

## 原生显示器切换

旧版 `video-sink.js` 监听 `(color-gamut: p3)`，没有单独的用户色域开关。Windows 原生窗口默认跟随当前显示器。QA 子进程可以用 `HU_QA_FORCE_SDR=1` 固定为 SDR。旧版桥接保留调用方要求的固定 SDR 或 scRGB 协议。原生路径读取窗口所在的活动显示路径，优先查询 Advanced Color v2，旧系统可以回退到 v1。广色域 SDR 的线性白值为 1，HDR 采用目标 [SDR 白电平](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/ns-wingdi-displayconfig_sdr_white_level) 的千分比。未开启、查询失败或复制模式下多个输出冲突时按 SDR 呈现。

显示状态正常时至多每秒检查一次。窗口静止且显示模式不变时不增加整帧提交。发生模式切换时按 [DXGI ResizeBuffers](https://learn.microsoft.com/en-us/windows/win32/api/dxgi/nf-dxgi-idxgiswapchain-resizebuffers) 要求释放后缓冲引用，在同一条 DirectComposition 交换链上切换格式，保留原图层和解码上下文。可见且没有新图像覆盖时重绘当前画面。诊断单独记录 `colorReplays` 和最多 64 项 `displayModes`。当前测量的是 [Advanced Color](https://learn.microsoft.com/en-us/windows/win32/direct3darticles/high-dynamic-range) 桌面上呈现的 SDR 和 Display P3 画面，未验证 PQ 或 HLG 视频源。

## 可选 HEVC 4:4:4 解码器

本机 AMD Radeon Graphics 查询到 H.264 和 HEVC Main 的配置分别为 11、5 个，没有 HEVC 4:4:4 配置。RTX 5090 D 分别有 3、2 个，HEVC 4:4:4 的 8、10、12 位档各有 2 个配置。此处验证的是 D3D11 配置枚举。两次查询 Microsoft HEVC MFT 均返回 0x80040154。没有安装扩展。微软的 [HEVC MFT](https://learn.microsoft.com/en-gb/windows/win32/medfound/h-265---hevc-video-decoder) 列出 NV12 和 P010 输出，均为 4:2:0，无法用于本项目的全色度保真后备。

Auto 仍以 NVDEC 探测结果判断硬件能力。单独的 `avc_native::hevc_software_supported()` 检查可选解码器和 D3D11 设备可用性。仅当已协商 HEVC 且 NVDEC 被禁用或初始化失败时，尝试打开 exe 同目录的 `hu-avcodec-aac.dll` 中额外的 3 个 HEVC 接口。普通 AAC 库没有这些接口。打开失败时保留原始错误。已开始解码的流出现错误仍交给会话恢复。没有在后台修改协商的编码、尺寸或条带个数。

可选库通过 `tools/build_native_audio.py --hevc` 构建，FFmpeg 与 AAC 在同一个可替换 DLL 内。C 适配器源自 `android/tools/hevc.c`。Windows 播放线程有独立的解码上下文，接受受限尺寸的 8 位 4 条带图像。解码输出在 AVFrame 复用前按原行跨度上传 3 个完整 R8 平面，使用相同的 YUV 图层池、着色器和 D3D11 呈现。两种 4:4:4 解码器使用相同的 CICP 验证和按流一致性检查。

## 2026-12-29 私有桌面验证

以下命令使用独立输出目录，可保留原始 AAC 库。除非已按 [音频构建说明](windows-audio.md) 缓存构建工具，首次运行会获取已锁定的构建依赖。

```powershell
python -B tools/build_native_audio.py --output target/aac-test
python -B tools/build_native_audio.py --hevc --output target/hevc-test
python -B qa/native/avc/hevc_route.py --release --aac target/aac-test/hu-avcodec-aac.dll --both target/hevc-test/hu-avcodec-aac.dll
foreach ($gpu in "AMD","NVIDIA") {
    python -B qa/native/avc/run.py --release --mode hardware --adapter $gpu --profiles
    python -B qa/native/avc/run.py --release --mode hardware --adapter $gpu --all-pixels --frames 6 --recover 3 --display-switch
    python -B qa/native/avc/run.py --release --mode hardware --adapter $gpu --apple --all-pixels --frames 8 --mf-fallback
}
python -B qa/native/avc/run.py --release --mode software --adapter NVIDIA --all-pixels --frames 6 --recover 3 --display-switch
python -B qa/native/avc/run.py --release --mode nvdec --all-pixels --frames 6 --recover 3 --display-switch
python -B qa/native/avc/run.py --release --mode nvdec --hevc --all-pixels --frames 6 --recover 3 --display-switch
python -B qa/native/avc/run.py --release --mode hevc-cpu --adapter AMD --hevc --dll target/hevc-test/hu-avcodec-aac.dll --all-pixels --frames 6 --recover 3 --display-switch
```

路由测试用新进程分别检查无库、AAC 库和双解码库。允许 NVDEC 时三者均选择 NVDEC。禁用后，前两者按预期报告不支持，只有双解码库选择 `ffmpeg-hevc444-d3d11`。两种 DLL 分别通过同一组 19 个音频测试和当前目录 DLL 搜索隔离检查。

`--all-pixels` 逐单元比较 FFmpeg 参考与 GPU 图层中的全部 YUV 字节。`--recover 3` 每次断开前保留一个未提交图层。重建后拒绝旧代输入和已失效的同号图层，跳过中间一次采集，从下一个随机访问点恢复。每轮检查两次画面，退出时验证合成树已解绑和图层所有权已释放。在每种路径上分别验证 6 次采集，以及每个尺寸 3 次重建。

| 路径 | 画面尺寸 | 常规比对通过 | 恢复比对通过 | 最慢销毁 ms |
| --- | --- | ---: | ---: | ---: |
| AMD MF + H.264 | 1366×768、1920×1080、3840×2160 | 36/36 | 36/36 | 46.099 |
| NVIDIA MF + H.264 | 同上 | 36/36 | 36/36 | 28.721 |
| NVIDIA OpenH264 | 同上 | 36/36 | 36/36 | 22.916 |
| NVDEC H.264 | 3840×2160 | 24/24 | 24/24 | 36.543 |
| NVDEC HEVC | 3840×2160 | 24/24 | 24/24 | 47.428 |
| AMD 软件 HEVC + D3D11 | 3840×2160 | 24/24 | 24/24 | 40.030 |
| NVIDIA 软件 HEVC + D3D11 | 3840×2160 | 24/24 | 24/24 | 14.601 |

`--mf-fallback` 在接纳 4 个 High 5.2 条带后故意使第 5 个硬件输入失败。AMD 与 NVIDIA 各完成 8/8 次采集，32/32 个软件解码单元的全部 YUV 一致。两组在有限输入结束时都仍有 1 个待排空单元。没有据此认定真实静止画面时效达标。未覆盖实际拔卡、系统休眠或驱动重置。

`--display-switch` 在真实交换链上注入 SDR、WCG、HDR、WCG、SDR 模式变化。本机起始白值为 3.25。所有路径在切换后均保留交换链、纹理、条带 token 和有效行，重复应用相同模式不会多提交一次。对每行的 64 列进行取样，SDR、WCG 返回时逐字节一致，HDR 的 FP16 RGB 按 3.25 倍缩放，两次舍入误差上限为 `abs(expected) × 0.00098 + 1.3e-7`，alpha 恒为 1。额外通过 P3 越界色的 FP16 校验与跨条带光标亮度校验。没有更改主机显示设置、实际移动窗口到另一块屏幕或测量物理面板色准。

## HEVC 合成开销

单独运行 `--frames 60 --hevc`，保留相同的编码、适配器和库参数，去掉恢复、切换和全图回读开关。每路共 240 个解码输出，提交 60/60 次，结尾无待排空单元。时间从提交压缩批次到调用 Present 返回，首个带图层回读的画面不计时。

| 路径 | P50 ms | P95 ms | P99 ms |
| --- | ---: | ---: | ---: |
| AMD 软件 HEVC + D3D11 | 14.317 | 16.268 | 16.677 |
| NVIDIA 软件 HEVC + D3D11 | 5.148 | 5.705 | 7.079 |
| NVDEC HEVC | 3.403 | 3.547 | 3.564 |

独立的 CPU 计时使用 Android 合成输入。每组 240 个单元，3840×544，每次采集四条带，SHA-256 为 `4e43eab48245228e43e951e80cf7147deebe296b0f5bd7d348ca93d39cacd243`，CICP 为 `2,2,1,0`。该项只调用可选 DLL 的解码 API，不经过 GPU 显示检查。

```powershell
python -B qa/native/avc/hevc_cpu.py --fixture android/app/build/generated/mediaFixtures/media-hevc444-3840x2160.bin --dll target/hevc-test/hu-avcodec-aac.dll --rounds 4
```

使用 4 个切片线程，4 轮解码分别相当于 147.25–149.31 次完整采集/秒，每轮总耗时 401.85–407.48 ms，进程 CPU 时间 1218.75–1359.38 ms。各轮每次采集耗时 P50 为 6.627–6.714 ms，P95 为 7.024–7.436 ms，P99 为 11.631–12.220 ms。该素材与上表采用的合成序列不同。所有测试均在本地合成素材上完成，不计入真实 LAN、物理显示器扫描、Mac 高刷或 Android 真机验收。

## 旧版 I444 未指定色彩标签

2026-12-29 香港时间，原始合成码流的 CICP 为 `2,2,1,0`，表示未指定原色和传递特性、BT.709 矩阵、有限范围。最初加密回环时 GPU 已交付第一张图面，却在 `reserve_layer` 处因标签不受支持而中止。v0.3.5 的 `video-sink.js` 在 D3D11 展示失败后通过共享平面重试。它的 `hevc-planar.js` 只接受显式的 Apple Display P3 组合，其他 I444 输入通过 `native-hevc.js` 生成 VideoFrame，再由 Canvas 2D 绘制。

[WebCodecs 的色彩空间选择规则](https://www.w3.org/TR/webcodecs/#pick-color-space) 对完全省略色彩空间和传入部分字段的情形有不同处理。旧版将 CICP 中的 2 转成未指定的字段，仍传入颜色对象。[Chromium VideoFrame 构造](https://raw.githubusercontent.com/chromium/chromium/main/third_party/blink/renderer/modules/webcodecs/video_frame.cc#L999)和[媒体帧的兼容 RGB 颜色选择](https://raw.githubusercontent.com/chromium/chromium/main/media/base/video_frame.cc#L1255)可帮助区分这两种行为。最终以本机旧版实际回读作为对照。

```powershell
# 依赖已安装的 WebView2 Runtime 和离线 WebView2 .NET SDK，仅用于旧版比对
python -B qa/native/avc/legacy_i444.py
# 可通过 --sdk 指定带有 lib/net462 和 build/native/x64 的本地 SDK 目录
# 生成 Android 共用的原始 4:4:4 合成码流
python -B android/tests/media-fixtures.py --hevc
$sample = "android/app/build/generated/mediaFixtures/media-hevc444-3840x2160.bin"
python -B qa/native/avc/hevc_color.py --release --fixture $sample
foreach ($gpu in "AMD","NVIDIA") {
    python -B qa/native/avc/hevc_color.py --release --fixture $sample --adapter $gpu --dll target/hevc-test/hu-avcodec-aac.dll
}
```

旧版脚本从 `v0.3.5` 标签读取未修改的 `native-hevc.js`，在私有桌面的临时 WebView2 配置目录建立本地测试页面。测试只调用该模块的原始 `colorSpace(view)`，然后按原分支从合成条带建立 I444 帧并绘制。没有注入用户会话，也不采集桌面像素。测试用 C#、JS、SDK 和运行时均不进入原生包。

- WebView2 159.0.4402.78，256×16 与 3840×544 条带，sRGB 与 Display P3 两种 Canvas，24 组标签，每个组合读取 7×256 个 RGBA 像素。两轮 JSON 的 SHA-256 都是 `e8ba16a0137f0a4f534a8e496d9afdc91858ce0d99598fef1d02664c3459fef9`。
- 旧版 `2,2,1,R` 与 `1,13,1,R`、`1,1,1,R` 在相同范围 R 下读回完全相同。中性灰 Y=128 在有限范围下变为 130，全范围下仍为 128。Windows 的着色器对显式传递值 1 使用标准逆 BT.709，若对未指定传递也使用该公式，灰阶会变亮。因此原生 4:4:4 仅对未指定的原色和传递字段分别使用 1 和 13，所有显式参数保持不变。
- 旧版矩阵未指定时，读回像素与 `1,13,6,0` 相同，连同显式的全范围或 P3 标签也会丢失。Windows 仅补上矩阵 6，保留显式范围、原色和传递字段，避免重现这个丢失行为。Android 独立比较其旧版 MediaCodec 所在设备的表现。此差异仅涉及未指定矩阵的输入。
- 原始标签继续用于同一流内的一致性检查，补齐后相同也不能混用不同描述的条带。未改变 H.264 和旧版桥接的接受范围。单测遍历原生 HEVC 各字段 256 种取值及允许字段的全部组合，拒绝非法标签。没有把其他不支持的显式编码转换成默认色彩。
- 重放上节原始 Android 合成序列的前 24 个条带。对照输入仅在第一单元的 HEVC SPS 中补入原色 1 与传递 13。NVDEC、AMD 和 NVIDIA 上的 FFmpeg 兼容路径各完成两次 6/6 采集。每次 24/24 全图 YUV 与参考一致，且在 64×2160 取样区域内，两组标签的 SDR、WCG、HDR 散列分别一致，跨三条呈现路径也一致。随后六组原有解码路径的逐字节验证、三次恢复和显示模式切换全部通过。
- 上述比较分别验证浏览器中的缺省行为和 Windows 原生标签映射。没有比较浏览器与原生渲染器每个输出像素的绝对误差，不能据此认定两者在所有亮度、屏幕或显示模式下物理外观完全等同。

## 压缩队列积压实验

只在显式编译 `qa` 并给该进程设置 `HU_QA_VIDEO_CATCH_UP=1` 时启用。默认路径保持逐帧处理。发布依赖树不启用 `ard-core/qa`。首次完整桌面完成提交、视频已附着且没有待确认提交后才允许追帧。触发依据为实际等待解码的压缩队列长度和最早入队时间。达到 24 个且已等待 110 ms，或达到 52 个，才尝试寻找最新的完整画面。等待时长不含网络重组。

只对同一世代、同一编码、DON 连续、画面号连续、无重复条带、最新画面覆盖全部条带且无未决重组缺口的队列生效。旧路径可能同时统计已经进入解码器的单元，本实验只选择仍在压缩队列内的连续范围，拒绝不明确的情况。解码器必须接受整个范围。确认目标前不重新选取更新目标，避免持续过载时画面停住。始终依序解码全部访问单元，在逐个确认解码后才登记仅作参考。NVDEC 仍映射并检查表面状态，MF、OpenH264 和 HEVC 软件路径保留几何、布局和色彩检查。旧画面的上传和合成可以省略，既有的队列上限及错误恢复流程保持不变。

```powershell
cargo test --locked --offline -p ard-core --lib hp_media::capture_tests::pressure:: -- --include-ignored --test-threads=1
python -B qa/native/avc/pressure.py --release --mode nvdec --rounds 1
python -B qa/native/avc/pressure.py --release --mode hardware --rounds 1
python -B qa/native/avc/pressure.py --release --mode software --rounds 1
python -B qa/native/avc/pressure.py --release --mode nvdec --hevc --rounds 1
python -B qa/native/avc/pressure.py --release --mode hevc-cpu --hevc --dll target/hevc-test/hu-avcodec-aac.dll --rounds 1
```

最后一项需要前述带 HEVC 的可替换兼容库。共享核心用 v0.3.5 的 `VideoSink._catchUpHevc` 做同输入决策对照。AVC 与 HEVC 分别覆盖完整、稀疏、阈值前后一共 176 组，72 组有省略范围。另测源帧号回绕、目标尚未确认、世代混用、非法条带和拒绝路径。该 JS 参考只比较队列决策。Windows 的四条解码路径分别使用自身的开关对照。

私有桌面用 3840×2160、四个 544 行条带、17 次采集。首次完整提交后积压 52 个单元，随后再到 12 个，检查压缩单元总数始终为 68。关闭时应提交 0 至 16 号画面。开启时要求提交 0、13、14、15、16 号画面，另外 48 个条带只作参考。跳过的 12 幅画面单独记账，不能计入显示帧数。对应每次保留的图层，逐字节检查完整 YUV，尤其是已有参考省略之后的连续输出。计时轮次关闭回读，以关闭、开启、开启、关闭的顺序重放相同码流，计入从压缩队列积压到 13 号画面提交的时间。该时间不含线路、物理显示或扫描，不能代表持续帧率。

2026-12-29 02:27–02:29 香港时间，本机 Windows，禁用默认特性的 Release QA 构建。先按上面命令运行一轮，再将 `--rounds` 改为 4，各路径分别得到 8 个开启和 8 个关闭的计时样本。两次完整回读中，每种组合在关闭时 68/68、开启时 20/20 个保留图层均与连续解码参考逐字节一致。所有组合的 68 个访问单元都得到解码输出。下表仅列第二次测试，单位毫秒。

| 编码与解码器 | 关闭中位数 | 开启中位数 | 关闭范围 | 开启范围 |
| --- | ---: | ---: | ---: | ---: |
| H.264 NVDEC | 23.645 | 20.676 | 23.546–23.841 | 20.230–20.795 |
| H.264 MF+D3D11 | 19.015 | 18.063 | 18.658–19.422 | 13.533–29.326 |
| H.264 OpenH264 | 66.913 | 60.463 | 65.685–70.602 | 60.100–61.074 |
| HEVC NVDEC | 44.010 | 41.271 | 43.585–44.212 | 41.165–41.481 |
| HEVC FFmpeg | 75.149 | 59.483 | 73.199–78.643 | 58.520–60.826 |

开启组中，MF 的最慢样本比关闭组慢约 10 ms。每组仅 8 次且是单个突发，不能代表 P95/P99。所有开启组均减少了实际提交次数，不能用追到目标所需时间证明展示帧率或整体流畅度改善。未做同条件 LAN 过载验收，开关保持仅供 QA 使用。

### 60 Hz 冷启动和发送尾段

2026-12-29 香港时间，`.work/codec-1` 是 Windows 合成四条带 HEVC 加密回环。同一进程的 `gpu.jsonl`、`peer.json`、`window.json`、`process.log` 与 `present.bin` 应分别核验。反馈 ACK 来自媒体收取层，不能代替解码或呈现。

- `auto` 场景已经发出 66 张源画面，260 条带收到反馈。发送间隔峰值 60.802 ms。GPU 线程开始后，CUDA 上下文耗时至 797.96 ms，Direct3D 设备至 1,478.58 ms，解析器至 1,673.17 ms。解码批次数为零，首次提交前已报输入队列溢出。该次日志最终为 Standard，只有一次协商，无法证明 H.264 出图。另一轮 `explicit` 从线程启动至解析器就绪为 251.11 ms，首次提交至解码器为 375.00 ms。两轮顺序和负载不同，不能直接据此量化预热收益。
- Windows 队列按 128 个访问单元和 32 MiB 双重限额运行。在每秒 60 组、每组四条带、持续无消费的条件下，单元上限只覆盖约 533 ms。启动时 GPU 准备和连接并行。握手后最多等 350 ms 再发起媒体协商。这次冷初始化期间尚未开始消费，发送总量也小于 32 MiB，单元数足以触发故障。清空当前世代并报告解码失败可以避免在残缺的参考链上继续输出。已挂接且可见时的可选积压实验不能处理首次画面前的积压。
- `avc-to-hevc-disabled` 场景 300 张源画面、1,200 条带全部应答。解码批次为 307 / 88 / 89 / 99，按批大小折算为 1,146 条带。287 次 D3D 呈现中最先两次的令牌均是同一组 1、2、3、4，与首次挂接时重画相符。按唯一四条带组计数只有 286 张，索引 0 至 285 连续。最后一张距对应源发送约 442.7 ms，距末次源发送约 212.1 ms。缺失的是尾部 14 张，符合测试结束时尚未排空的情况。该轮不能通过完整提交验收。

可在用户已发起连接且编码选择已确定后，测量是否能重叠更多准备工作。须保持相同的 CUDA 和 DXGI 适配器、工作线程上下文所有权、首帧授权、断开撤销及现有等待上限。对发送尾段应分开记录当时已提交数量与连接保持期间稍后提交的数量。没有放宽队列或故障阈值，也不把延后到达或退出时缺失的源画面计为按时展示。

### 冷启动阶段计时

```powershell
python -B qa/native/avc/startup.py .work/codec-1/auto/gpu.jsonl .work/codec-1/explicit/gpu.jsonl .work/codec-1/avc-to-hevc-disabled/gpu.jsonl
python -B -m unittest discover -s qa/native/avc
```

沿用原 QA 计时开关 `PERCHDESK_QA_HEVC_TIMINGS` 及数组格式。脚本分别报告开始事件至解析器就绪、首次送包、首次图层就绪的时刻，以及相邻标记的间隔。早期记录缺少细分阶段时只计算已有的大段耗时。失败轮的后续时间保留为空，没有启动记录的活跃解码统计单独保留。多代重试时不跨记录配对。

在新构建中，CUDA 上下文阶段分解为驱动表加载、驱动初始化、设备枚举、首个设备、首个上下文和能力查询。若首个适配器不可用，其余尝试合并，不记录设备标识。D3D 阶段分为 CUDA 互操作符号、DXGI 工厂、适配器匹配及 D3D11 创建设备。交换链与着色器分开记录，还可查看创建渲染视图、常量缓冲和编译顶点及像素着色器各自的时间。各标签只记录首次到达，收包后反复发生的阶段不再扫描完整的启动事件列表。现有 `qa/native/reference.py` 继续共用计时写入器和相同的 Present 后观察点。没有向旧版插入新的驱动探测调用。

按旧日志重新计算，`auto` 的三个连续阶段分别为 CUDA 797.960 ms、D3D 679.710 ms、交换链及着色器 179.277 ms。`explicit` 相应为 111.922、89.672、46.912 ms。旧日志不能断言其中某个 GPU API 独占整段延时。

## 许可证

现有 `tools/generate_license_catalog.py` 纳入 openh264-sys2 随附的上游 LICENSE。按 [OpenH264 源码许可](https://github.com/cisco/openh264/blob/master/LICENSE) 保留 BSD 两条款及通知。当前回退从源码构建，请在任何分发前另核实适用的专利许可。不能据此声称适用 [Cisco 官方二进制的许可费安排](https://www.openh264.org/faq.html)。离线参考数据使用 FFmpeg 命令行、libx264 和 libx265，这些工具不进入应用。运行时可选 `--hevc` 构建及普通 AAC 构建均以独立的 LGPL 2.1 或更高版本 DLL 提供。双解码版本在不同路径的两次构建中得到相同的 2,260,480 字节 PE，SHA-256 为 `6022a365bd65b7dbe7ad2f35e289a855a893c8295deffdd121019f4148327d79`。构建时校验视频汇编符号，并保留 AAC 使用的浮点 C 路径，详见[非静音差分](windows-audio.md)。`hu-avcodec-aac-source` 随附 FFmpeg 9.0 源归档、完整变更补丁、两个构建脚本、两个 C 适配器、两份通知及许可证。保持同目录替换 DLL 的能力，实际分发前仍需审核适用的编码专利与许可。

## 恢复过程中的画面交接

v0.3.5 的 `hp/video-sink.js` 在预测链中断时调用 `holdPicture()`，保留最后一幅完整画面并阻止迟到输出。虚拟屏权限与这个恢复过程有关，待确认的首帧和权限丢失都不允许继续显示。原生路径分别处理下列情况。

- 同代画面只是在等待经过认证的显示信息时，匹配的回复可以解除等待。
- 已失效的解码代不再收帧，即使原先有显示许可，迟到的提交及回执也无法再次生效。
- `SessionControl::video_frozen` 只认可最近一次已经可见的完整画面。新代只收到配置、第一帧尚未显示或又一次失败时，均不得提前取代它。虚拟显示失效、会话关闭或第一帧从未确认时均不能保留。
- Windows 在同一原生窗口和同一媒体会话中移交 DirectComposition 根节点。静帧只保留交换链及其可视树，旧解码器、纹理图集和 CUDA 上下文在启动新解码器前释放。窗口裁剪变化继续更新可视树。没有可显示区域、权限失效或新画面接管时，撤下静帧。静帧创建失败时安全地移除旧图层。

```powershell
cargo test --offline --locked -p ard-core --lib -- session::tests::resize
cargo test --offline --locked -p macdesk-studio --no-default-features --lib -- gpu::still
```

上面的 `--recover 3` 解码测试现在另外执行一次保留静帧的交接。检查旧解码器销毁后根节点仍在、重裁剪没有增加 DXGI 提交、新画面提交后旧节点无权遮挡或移除新画面，以及撤销会话后不可继续显示。前面的历史表只覆盖旧测试。合成树绑定、提交计数及图层 YUV 读回不证明物理显示器在交接时无闪烁。

用 `a9f40a7` 的静帧交接和 `9915208` 的会话约束重新运行上面的六条路径，参数为 `--release --all-pixels --frames 6 --recover 3 --display-switch`。本机实测 12 个解码器与尺寸组合。正常播放累计 72/72 帧，逐字节核对 180 个条带图层，恢复过程另核对 240 个。36 次模拟重连和 12 次静帧交接的绑定断言全部通过。所有组合均完成了显示模式注入检查。部分轮次与编译并行，以下销毁耗时只用于追查资源释放。

| 解码和呈现 | 尺寸 | 正常图层 | 恢复图层 | 最长销毁 ms |
|---|---|---:|---:|---:|
| HEVC NVDEC | 4K | 24 | 32 | 41.67 |
| H.264 NVDEC | 4K | 24 | 32 | 47.03 |
| H.264 Media Foundation，NVIDIA | 1366×768、1080p、4K | 36 | 48 | 28.85 |
| H.264 Media Foundation，AMD | 1366×768、1080p、4K | 36 | 48 | 51.20 |
| H.264 OpenH264，NVIDIA 呈现 | 1366×768、1080p、4K | 36 | 48 | 23.08 |
| HEVC 4:4:4 FFmpeg，AMD 呈现 | 4K | 24 | 32 | 32.32 |

### 静态画面的重挂与局部遮挡

在 [83b3c3b 的第一组记录](windows-gpu-reattach-01.csv)中，同一组 12 个组合完成 72/72 幅常规画面、36 次重建、12 次静帧交接和 24 次完整重挂。此轮断言检查了根节点，未测量重新挂接前后的 DXGI 计数。最长销毁耗时 53.882 ms。

第二次在 AMD 上的首个 1366×768 测试就停在新增断言，第一次重新挂接后计数由 3 变为 4。原先的假设是整个窗口最小化与局部裁剪都不会触发 Present。核对 `WindowState::publish`、`Presenter::replay_after_attachment` 和播放层后判定，移除整个根节点再显示应重画上次的完整画面一次，否则安静的远端可能不会再送来新帧。已显示过的帧不应重复通知会话。只重新裁剪时则不能再次提交。本次没有改变生产代码。第二次的零重绘假设保留为失败记录。

[第三次的分项计数](windows-gpu-reattach-03.csv)由 `1d94372` 新增只读断言。复用上述六条命令和输入。12 个组合每组在可见、最小化后恢复、整幅遮挡后恢复时分别为 3、4、5。每次完全移除前都检查局部遮挡、清除遮挡和相同位置重复请求。移除两次及恢复后重复放置也不应多提交。12 次静帧交接后另查裁剪旧图不增加提交。常规画面 72/72，正常与恢复阶段分别逐字节核对 180 和 240 个条带，最长销毁耗时 49.141 ms。这里的两次重画不计为新解码帧。计数来自程序持有的私有交换链，物理屏幕有无黑闪仍待实测。
