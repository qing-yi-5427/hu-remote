# Windows 原生客户端

## 运行路径

`dev/native-hu` 通过 Cargo 功能隔离对照版。只构建 `ard-desktop` 并关闭默认功能，生成的启动器仍以 `--studio` 启动同一可执行文件，凭据仍经 stdin 传递。启动器继续管理配置、设备发现、信任、独立窗口、登录反馈和取消。原屏使用既有的 egui 纹理更新。Studio 使用独立 egui 窗口，复用原生会话、输入和布局。保留原有 `legacy` 构建选项用于回归，正式对照取自单独检出的 v0.3.5。

- `5309201` 和 `5dca3bf` 负责 HP 协商、认证媒体和显示时机。在确认目标画面前屏蔽过渡 RFB 矩形。发送前复核只读状态和显示尺寸。
- `6fd66cf`、`2e89ea9` 和 `33eba44` 分离 Web 依赖与视频线程。接收端传递编码数据的所有权，工作线程按 DON 关联条带。遇到积压会申请完整的新编码序列。GPU 暂存层与显示窗口的所有权分开，只有完整、获准、成功附加到 DirectComposition 的画面才会触发首次可见回执。
- `24761be` 用独立工作线程驱动 AAC-ELD 和 WASAPI。可替换的 LGPL 解码库必须随附对应源码与再构建说明。详见 [音频记录](windows-audio.md)。
- `46f247d` 和 `c617196` 接入 H.264 备用解码、D3D11 及光标检测。诊断中保留实际后端。驱动异常后使用禁用 NVDEC 的启动参数，不继续尝试同一驱动。虚拟屏切换时光标遵循已呈现画面。详见 [光标记录](cursor.md)。
- `749dd24` 扩展原生输入。加载现有 `studio-controls.json`，保持配置路径和键名兼容。

## 重建与测试

以下命令从仓库根目录执行。构建 AAC 库需要 [音频记录](windows-audio.md) 的工具链，复现时保留可替换的 DLL、许可证和完整对应源码。QA 版本只供测试。

```powershell
python -X utf8 -B tools/build_native_audio.py --output target/native_audio/common
cargo build --release --locked -p ard-desktop --bin hu-remote --no-default-features --features qa
Copy-Item -LiteralPath target/native_audio/common/hu-avcodec-aac.dll -Destination target/release/
cargo test --locked -p ard-desktop --no-default-features --features qa --bin hu-remote -- --test-threads=1
cargo build --release --locked -p macdesk-studio --no-default-features --features qa --example gpu_observe
node qa/native/wire-reference.mjs
node qa/native/exchange-reference.mjs
python -X utf8 -B qa/native/studio.py --mode form --output .work/form
python -X utf8 -B qa/native/studio.py --mode hevc --density 4k --seconds 60 --host $env:HU_TEST_HOST --account $env:HU_TEST_ACCOUNT_FILE --output .work/session
```

实测需要已受信任的专用 Mac 和测试账户。环境变量分别指向主机名及仓库外的两行 UTF-8 账户文件，账户和密码分行。每次输出到新的空路径，失败保留原始采样。私有桌面隔离用户操作，禁用剪贴板和输入，静音送入 WASAPI。只对未登录的测试表单保存截图。物理显示器的扫描、可见光标、听感和端到端响应需另测。不可把私有桌面成功提交换算成显示帧率。

## 同源回放

`qa/native/reference.py` 使用已验证的基线提交创建一次性源码快照，添加和候选版完全相同的 GPU 计时模块及一次提交后的调用。基线发布文件和独立检出保持原样。测试时不要并行占用回环 UDP 5900/5901。依赖 Python 3.12+、pywin32、cryptography、FFmpeg 和 Windows WebView2（仅对照版）。

```powershell
python -X utf8 -B android/tests/media-fixtures.py --uhd
python -X utf8 -B qa/native/reference.py
python -X utf8 -B qa/native/windows_ab.py --build release --exe .work/stable/hu-remote.exe --output .work/release --seconds 12
python -X utf8 -B qa/native/windows_ab.py --build reference --output .work/old --seconds 12
python -X utf8 -B qa/native/windows_ab.py --build native --output .work/new --seconds 12
python -X utf8 -B qa/native/submissions.py .work/old .work/new --output .work/pair.json
python -X utf8 -B qa/native/test_submissions.py
```

`release` 先检查正式 SHA-256，仅能观察进程、协议和服务端计数。`reference`、`native` 通过 QPC 在同一代码位置记录每个 Present 成功之后的时刻和四个条带编号。以有序且对应同一源帧的条带集合计一次，新窗口重绘不重复计数。仅对按序发送完整条带的无损回环使用此规则。协商多次、帧缺失、顺序错误、源内容或几何参数不一致都会报错。回环端记录最后一条 UDP 发送完成时间。统计使用 nearest-rank，分别报告全样本和按源编号区分的首秒之后样本。资源来自同一个 Windows 作业对象的全部进程。工作集相加可能重复计算共享页。GPU 按相同物理引擎汇总后取该类型最忙的引擎。缺失的计数器保持未知。
