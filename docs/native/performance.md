# 性能与实测记录

## 2026-12-28 的正式基线

v0.3.5 独立检出，Windows 机器为 Ryzen 7 9800X3D，GPU 为 RTX 5090 D。工具版本为 Cargo 1.99.0、Node 24.14.0 和 Python 3.14。Mac 主机名可解析，TCP 5900 返回 RFB 003.889，22 返回 SSH 横幅。此时 adb 无已连接设备。服务可达只说明能建立 TCP 连接。

| 测试 | 结果 | 范围 |
|---|---|---|
| 共享查看器 Node | 945 通过 | JS 单元、时序和回放 |
| 工作区 Rust 全特性 | 258 通过，7 默认忽略 | ard-core 34，ard-desktop 116，ard-links 29，ard-resolve 2，Studio 77 |
| 单独启用 D3D11 的两个忽略测试 | 2 通过 | 真 GPU，跨条带光标读回、P3 与 FP16 纹理。未覆盖真实会话 |
| Android Node、Python | 255、186 通过 | 主机测试，不计入 Android 实机 |
| 单独启用 release 解码测试 | 通过 | 单个矩形的 CPU 解码，不含网络、显示或输入 |

| 像素 | 编码 | 负载字节 | P50 毫秒 | P95 毫秒 |
|---|---|---:|---:|---:|
| 3840×2160 | ZRLE | 2304387 | 10.395 | 11.251 |
| 3840×2160 | Zlib | 5057757 | 29.386 | 29.806 |
| 960×540 | ZRLE | 141440 | 0.591 | 0.635 |
| 960×540 | Zlib | 218071 | 1.263 | 1.310 |

基线复现命令在独立检出根目录执行。测试串行运行，单独保存退出码及原始日志。原有微基准未报告 P99。后续配对数据应保留原始时间戳，区分完全呈现与单条带回调，并报告样本数、P50/P95/P99、最大值、实际帧率和源帧缺失比例。

```powershell
node --test --test-concurrency=4 (Get-ChildItem vendor/viewer/ard/tests/test.*.js).FullName
cargo test --workspace --locked --all-features -- --test-threads=1
cargo test -p macdesk-studio --locked --all-features 'hevc::gpu::' -- --ignored --test-threads=1
cargo test --release --locked -p ard-core lossless_decode_throughput -- --ignored --nocapture
node --test (Get-ChildItem android/tests/*.mjs | Where-Object Name -ne 'hp-loopback.mjs').FullName
python -B -m unittest discover -b -s android/tests -p 'test_*.py'
```

## 验收约束

同设备同条件轮换旧版和候选版，保持源帧编号、编码和色彩、显示尺度、目标刷新率、输入轨迹、会话选项和采样窗口一致。高刷新显示器的刷新率与 Mac 源帧率分列。每一轮包含启动、预热、动态和静态段，另测网络中断及长时运行。CPU 按整个进程树单核百分比计算，记录工作集与私有内存、GPU 各引擎和专用/共享显存。输入延迟需匹配发送的序号和实际显示的对应帧，声画同步需使用同一源时钟的图像及音频标记。未测、时间基准不一致、未显示或丢帧身份不明时留空并说明。任何显著退步或覆盖缺口都保留旧路径。
