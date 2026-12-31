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

如果系统解析不稳定，`lan.py`、`windows_ab.py` 与 `studio.py` 支持在已信任的 `.local` 主机名之外提供 `--discovery-ip`。只使用最近成功连接确认过的同一 Mac 私网 IPv4 地址。它仅作为候选地址。每次实测先按原主机名和端口从本地配置暂存已有的 32 字节 ARD 记录。保活另核对 SSH 记录。记录缺失或长度错误时不会启动会话。数字 IP、IPv6 格式和 UTF-8 主机名使用与 Rust 客户端一致的端点规范化规则。测试目录不回写现有配置，结果不保存候选地址。

### Mac 当前显示模式

`qa/native/mac_modes.py` 用已有的 SSH 身份记录校验 Mac，之后才从专用账户文件读取登录信息。它把仓库中的 `qa/fullscreen_modes.py` 的只读 CoreGraphics 查询经标准输入交给 Mac 自带开发工具中的 Python 3，禁止写字节码。Mac 端需要已经可以运行系统 Python。没有工具时不主动安装。5 秒内共 51 次查询，只在本机保存显示器数量、逻辑与像素尺寸、刷新率及变化时刻。报告中的显示器编号仅在该次采样有效，不能跨进程配对。在线但未激活与未读到模式分开，系统返回刷新率为零时按未知处理。空闲和退出阶段允许无活动屏幕，活动阶段指定 `--require-active`。

```powershell
python -X utf8 -B qa/native/mac_modes.py --host $env:HU_TEST_HOST --account $env:HU_TEST_ACCOUNT_FILE --output .work/mac-pre.json
python -X utf8 -B qa/native/mac_modes.py --host $env:HU_TEST_HOST --account $env:HU_TEST_ACCOUNT_FILE --require-active --output .work/mac-live.json
python -X utf8 -B qa/native/mac_modes.py --host $env:HU_TEST_HOST --account $env:HU_TEST_ACCOUNT_FILE --output .work/mac-post.json
```

三个阶段分别启动上述命令，活动时需在会话已出图后新建 SSH 进程。Windows 端需 Paramiko。脚本只接受局域网 IPv4，可对已核验的 `.local` 名称加 `--discovery-ip`。与原有双屏回归脚本共用读取代码，双屏脚本默认保持必须看到活动显示器的严格要求。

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

`3e36dee` 之后的采样脚本额外记录同一时刻的全机 CPU、最忙 GPU 引擎、Hu 进程以外的 GPU 活动和所有显示适配器的专用显存。只保存聚合数值，后台进程不记名。整机显存按 GPU Adapter Memory 汇总，进程显存按 GPU Process Memory 汇总。屏幕共享或合成的跨进程资源可能重复计入后者。对于有时间戳的源，`steady_resources` 只纳入首帧发送一秒后到最后发送之间的完整采样区间，同时保留全程统计。缺失的观测不补为零。用 `python -X utf8 -B -m unittest discover -s qa/native` 验证重绘去重、计时、异常条带及多适配器计数。

`c1019f7` 用原有配置键分别保存普通和固定窗口位置。启动时内容区按指定物理像素计算，标题栏单独随 DPI 缩放。监视器间移动时保留手动调整过的物理尺寸。实际在 150% 缩放私有桌面上以 `--mode form --density fixed-window --content 640 480` 和 `--content 1280 720 --language en` 复核内容区。跨显示器移动仅有状态测试。

[双屏全屏回归 #6](../../qa/fullscreen_modes.md) 已同步 `36444ca` 和 `13df696`，同时覆盖原屏和原生高级共享窗口。两者沿用无独占的全屏路径，保留窗口边框样式位，仅拦截系统按当前屏边框向外扩张的精确请求。隔离桌面上向真实窗口投递 F11，使用加密 1080p 合成画面。在第二次全屏中模拟扩张，修复前主屏原屏最大化、副屏高级共享普通窗口都各向外多出一像素。候选版五组共十次往返，主屏 3840×2160、副屏 2160×3840（负纵坐标）均贴边，位置、大小和最大化状态还原，最大化两组再还原也通过。两屏 144 DPI、159.975 Hz，未观察到桌面模式或活动信号改变。对齐 0.3.6 后的 `48279c3` 在两个最大化窗口各复测两次，均抵消外扩请求，退出全屏再退出最大化后回到各自原始矩形。Intel 主屏 100 Hz 与副屏 60 Hz 的降档问题仍待实机验证。

`fd7d13a` 修复原屏小窗口的菜单截断，重连也不再覆盖首次画面时间。隔离桌面上以 150% 缩放连接加密 960×600 色块会话，约 1 秒后强制断线一次。在 960×533 窗口中打开英文菜单并滚动到底，末行可见，首次画面 323 ms、最近恢复 1,430 ms。中文常规窗口分别为 323 和 1,428 ms。两次均未发送远端输入或剪贴板。

**会话中的解码队列溢出。** 第 79 次长测暴露了暂时积压。已成功显示的流耗尽输入队列时，`0d9b063` 和 `48279c3` 保留原编码和最后一次获准显示的画面，废弃受损的解码依赖，新画面确认前撤销密码输入确认。首次解码失败、显示授权丢失和 30 秒内三次恢复上限仍按原规则处理。

本地隔离验证用 `windows_ab.py` 的自动编码、60 Hz、HEVC 4:4:4、4K 四条带及发送报告。临时夹具用 `media-fixtures.py` 的灰底色条版，视频载荷摘要 `afd534eed4c3`。仅首次媒体协商后的第 100 组起把后续视频的发送时间提前 62 帧，音频时序保持原样，接替流正常发送 5 秒。旧构建 `96acee1a` 和新构建 `1e39f023` 均触发队列溢出。旧版新请求不再含 HEVC，被仅接受 HEVC 的对端拒绝。新版同一连接重新协商并提交 300 帧。第二次延迟新应答 1,150 ms，期间仍有可见画面，恢复后同样提交 300 帧。两次最长提交间隔 146.6 / 1,297.3 ms，各有 2 次音频欠载，分别拒收 4 / 5 条反馈。单次协商、媒体完整性与时钟检查均未通过，该试验只验证恢复行为。

`d3ea8af` 使登录取消、正常关闭、重连复用同一套释放流程。先撤去显示资格，用户输入释放后断开连接。音频设备显式停止，视频退出时保留线程所有权，窗口继续处理消息，等待上一代退出后才允许新连接。故障驱动超时或线程异常发出的 `HU:WORKER_FAILED` 会让两种自动化都失败。

实际 LAN 会话用 `python -X utf8 -B qa/native/lan_present.py .work/session --output .work/session-summary.json` 查看 DXGI 时间。每次成功提交均计入，另列条带编号相对前次有变化的提交。稀疏场景无需重新发送所有条带，缺少源帧编号时不推算丢帧率。为对照版设置的浏览器静音参数只传给 LAN 测试子进程。它不能充分说明设备实际发声或两端音频开销一致。

### 播放中刷新和输入溢出

一次私有桌面实测中，`a664b41` 下点击高性能会话的“刷新画面”后，HEVC 对端没有收到请求。原入口只适用于启动中的 AVC。`266370f` 改为只刷新当前可见且已确认的流，与空闲检查合并重复请求，保留原超时。加密回环复测 H.264 和 HEVC 各点击一次，对端各收到一次完整刷新请求，视频和音频均只启动一次，各提交 480 幅并收到 1920 条回执。新构建 `4f0edb9` 在 HEVC 上通过同一检查。各轮有一次音频欠载，未作为连续音频通过。

以下用同一 4K60、四带 NVDEC 夹具，在处理含 DON 625 的批次后只暂停 GPU 工作线程 670 ms，接收、音频和对端继续运行。保留 128 个视频单元和 32 MiB 上限。已显示且允许完整刷新的会话，发生溢出后保留最后画面，只接受同一代、完整连续、以独立解码点开始且更新的桌面。缺少完整替代、再次溢出或超过等待上限仍重新协商。

| 处理方式 | H.264 最长提交间隔 | HEVC 最长提交间隔 | 音频启动次数 | H.264 不响应刷新 |
| --- | --- | --- | --- | --- |
| 直接换流（H.264 `a664b41`、HEVC `266370f`） | 815.74 ms | 835.79 ms | 2 | 同左 |
| GPU 恢复后请求（`728f3ec`） | 700.87 ms | 703.65 ms | 1 | 1039.07 ms |
| 输入队列溢出时请求（`4f0edb9`） | 689.28 ms | 690.23 ms | 1 | 901.32 ms |

较早发起请求后，两种编码的请求时刻从暂停附近的标记后约 679 ms 提前到 539 ms。都从 DON 756 恢复，各提交 447/480 幅，缺 33 幅，无混带或逆序，回执 1920/1920。首次恢复提交比该帧尾包晚 124/126 ms，至 DON 792 已缩到 1.81/8.57 ms。两轮都在音频输入结束 80–86 ms 后欠载一次，没有排队丢弃。故障注入全部未通过无损标准。不响应刷新时要多等一段时间，最多从溢出起等 200 ms。另以 HEVC 暂停 1130 ms 触发二次溢出，只发一次刷新请求，换流后恢复，间隔 1302.25 ms，拒收一条反馈，音频欠载两次。

[第 89、90 轮](windows-refresh-01.json)在同一台真实 Mac 上各连接 28 秒，4K60 H.264 四带 NVDEC，静音，只暂停本机 GPU 线程一次。`a664b41` 暂停 780.07 ms，画面间隔 1039.81 ms，换流一次，音频启动两次、欠载一次。`896cf27` 暂停 780.48 ms，间隔 783.27 ms，刷新请求后 198.37 ms 从完整独立画面恢复，其首片已到达 145.40 ms。仍在原流，跳过 35 幅，音频启动一次、欠载零次。两轮均只登录一次，没有混带。此项是故障恢复试验，不能代替无损长测。复现时用下述工具的 `build mac-before` 和 `build mac-early` 加空闲编号，仅给 `qa/native/studio.py` 子进程设置 `HU_QA_PAUSE_PLAYER=780`，使用各自的 QA 程序和 `--mode h264 --density 4k --seconds 28`。

在开发目录运行 `python -B dist/native/windows-refresh-01/fragment.py --help`。用 `build early 164` 创建独立 QA 客户端，用 `probe 164 hevc manual .work/ui-164` 检查菜单。替换末两个参数为 `stall`、`no-reply` 或 `double` 和未使用的目录可检查故障。历史对照分别用 `menu-before`、`menu`、`delayed`。测试只在归档源码中插入停顿，结果以提交记录和实际收到的请求为准，故障试验按预期返回非零。

### 启动器与原屏

`qa/native/desktop_suite.py` 在私有 Windows 桌面交替启动基线和原生 QA。Pillow 读取合成测试画面。7 组启动器场景覆盖空配置、旧版逐 Mac 外观导入、全局优先级、冲突配置、语言回退和许可页，比较启动前后配置文件的原始内容。所有配置均为合成数据，不记忆密码。6 组原屏沿用 `qa/native_loopback.py` 的 4K RFB 3.3 测试端和原有像素断言，覆盖 125% 至 175% 的程序内缩放、1∶1、局部更新及尺寸变化。测试端仅核对 VNC 应答长度，独立 Rust 协议单测核对应答内容。此处没有真实 Mac VNC 密码认证或实体多显示器切换。

```powershell
python -X utf8 -B qa/native/desktop_suite.py --reference .work/reference/hu-remote.exe --native $qaExe --output .work/launcher-01
```

每项输出窗口回读、控件或应答检查、进程树模块样本数和同尺寸图片的逐像素差异。原屏的采样颜色、分辨率和应答次数需匹配。整个窗口像素差异单独报告，需再检查标题栏、许可内容及抗锯齿等因素。

[第一轮逐项结果](windows-desktop-01.json)使用 `75430c2e` 与 `8e595ab8`，26 次启动均正常退出，428 次进程树完整模块采样未见浏览器运行时。这里的对照组只打开 v0.3.5 的启动器和原屏。旧版虚拟屏使用的 WebView2 另在高性能对照中检查。

* 5 组非许可启动器和 6 组原屏窗口共 11,315,670 个像素逐个 RGB 通道一致。每个原屏用例两侧都收到 12 次应答，包括最后一个从 4K 改到 1280×900 的场景。
* 两侧许可摘要均为 6 项，差异的 4,470 个像素仅出现在替换解码库的那一行。完整页的自动用例选取最长的许可正文。v0.3.5 选中 crossbeam-channel，原生选中 FFmpeg 适配库。两侧均可滚动与返回。两图相差 105,555 个像素，涉及左侧组件索引及右侧正文，顶部导航和搜索区域一致。
* 参考目录 225 项，原生目录 168 项。条目合并了使用相同文本的组件。运行 `python -B tools/native_licenses.py --check` 重新计算原生 Windows x64 的普通及构建依赖，核对 223 个外部 Rust 包、打包组件和移植声明。

### 登录后选择会话及受控显示

`142638c` 将无命令 2 授权的 HP 路径与已获授权的登录分开。先以只读模式建立隧道，在 1103 ACK 后仅请求一次虚拟屏。首次媒体请求同时要求有效 Message 1 和加密 DisplayInfo2 的虚拟标志。旧版本的同尺寸实体屏标志和隧道前的元数据均不足以放行。首次展示后才按用户许可开启输入、交换和音频。若 Mac 一直没有确认版本 5 虚拟显示，等待超时，拒绝自动改为共享实体屏。

`d1d9f76` 的 QA 应答仅用于只读、本地直连的 fixture 合成用户。它通过与 UI 按钮相同的应答路径提交，记录回答次数与首帧，不产生桌面鼠标键盘注入。四次均在独立桌面完成一次应答和登录。共享与标准虚拟各发送 481 次 120 Hz 局部更新，两条 HP 路径各发送 300 帧、1200 个条带确认。最后一个用例先发同尺寸实体屏、端口和 Message 1，等待 450 ms 断言没有提前的控制或媒体请求，再确认虚拟屏。四次首次可见标志分别为 154、161、377、653 ms，相对窗口启动。尚未测量用户实际点击时间。

```powershell
python -X utf8 -B qa/native/windows_ab.py --build native --interactive --mode share --hz 120 --seconds 4 --output .work/choose-share
python -X utf8 -B qa/native/windows_ab.py --build native --interactive --mode virtual --hz 120 --seconds 4 --output .work/choose-virtual
python -X utf8 -B qa/native/windows_ab.py --build native --interactive --seconds 5 --output .work/choose-hp
python -X utf8 -B qa/native/windows_ab.py --build native --interactive --media-only-route --seconds 5 --output .work/choose-deferred
```

### 原生手动登录

Studio 分开显示会话设置、账户、连接进度和已登录后的显示器选择，保留凭据管道、自动登录与来宾请求。手动登录页的第一个回车把焦点移至密码，第二个提交。返回时丢弃手输密码和编辑器撤销记录。启动器保存的账户没有改动。单测 `studio::form` 在 egui 输入帧中验证回车、已填用户名、返回以及再次进入后撤销。

```powershell
python -X utf8 -B qa/native/studio.py --mode form --density fixed-window --content 640 480 --language en --theme light --form-end --output .work/form-small
python -X utf8 -B qa/native/studio.py --mode form --density fixed-window --content 640 480 --language en --theme dark --account-form --form-end --output .work/login-small
python -X utf8 -B qa/native/studio.py --mode form --density fixed-window --content 1280 720 --language en --theme dark --output .work/form-medium
```

在私有 Windows 桌面以 150% 缩放核对以上三种截图。小窗滚至末尾后，两页均显示完整按钮。1280×720 的英文设置页首屏可见自定义尺寸、说明和编码选项，连接按钮在下方，需要滚动。截图限定未连接、空白的 `qa.invalid` 表单，状态改变即停止采集。另用 120 Hz 回环同伴经已认证选择进入共享屏，5 秒内同伴发送 601 次更新。这里的选择由测试钩子回答，尚未覆盖实体键鼠遍历整条路径。

第 67 至 72 轮在 150% 缩放复核账户页和设置页。账户页原先把单行操作区居中在整个可用高度，导致 1680×1080 窗口的卡片接近全高。约束操作区后，中英文账户卡均约 542×436 像素。640×480 内容区也能完整显示账户操作，设置页仍支持滚动。宽度不足时两行显示按钮，单测覆盖 220 与 312 逻辑点和三种可用高度。

### 访客申请与只读控制

`qa/native/consent.py` 在私有桌面使用同一 127.0.0.1 测试端，提供 31 观看和 32 控制。使用包含汉字、空格及非 BMP 字符的虚构访客名，核对口令留空、未建账户身份缓存、批准前未发送后续消息。人为等待 600 ms 后，分别批准或拒绝。另在等待中关闭、仅提供不匹配的认证方式，或在首图后断开连接。全部启用重连，要求访客不能自动再次发起请求。QA 验证等待文案确实走过绘制路径，且原生窗口只在请求写出后报告 `CONSENT`、获准建立会话后报告 `APPROVED`，两者都不会触发启动器保存账户。

```powershell
python -X utf8 -B qa/native/consent.py --build release --exe $releaseExe --output .work/guest-release
python -X utf8 -B qa/native/consent.py --build native --exe $qaExe --output .work/guest-native
```

[同伴记录和版本摘要](windows-approval-01.json)含确认加密前后的全部控制模式。v0.3.5 正式二进制 6/7 通过，原生 QA 7/7 通过。四个获准场景原生首帧准备耗时 616–629 ms，含上述等待。指定控制申请及本机只读时，正式版先发送模式 1，随后改为 0。原生版只发送 0。两版观看均只发送 0，正常控制均只发送 1。没有注入键鼠、读取真实剪贴板或触发真实 Mac 审批，消息顺序不足以证明出现过实际控制。原生访客名按 UTF-8 校验 1–63 字节，修剪空白前拒绝 ASCII 控制字符。

访客会话显示为共享当前屏幕。切回账户时保留先前的虚拟屏及自定义尺寸。选择控制请求同时启用只读时提示实际权限，名称校验使用和连接计划相同的规则。空白表单可用下列命令检查，真实姓名或会话开始后禁用截图。

```powershell
python -X utf8 -B qa/native/studio.py --mode form --guest-form observe --theme light --output .work/form-observe
python -X utf8 -B qa/native/studio.py --mode form --guest-form control-readonly --theme dark --language en --output .work/form-control
```

### 会话关闭和重连

`qa/native/lifecycle.py` 在临时私有桌面、隔离用户目录、回环端口及合成账户上执行加密的 RFB 会话。每次重试都要重新握手和取得画面。负例更换合成服务器身份并检查连接在提交账户前终止。虚拟屏的 6 秒最小等待保留。结束判断使用已确认的虚拟登录或已呈现的虚拟画面，不能从用户点选的模式推断授权。

```powershell
python -X utf8 -B qa/native/lifecycle.py --build release --output .work/lifecycle-release
python -X utf8 -B qa/native/lifecycle.py --build native --output .work/lifecycle-native
```

正式版为已核对哈希的 v0.3.5。原生初版在 `virtual-end` 和 `virtual-sleep` 回到登录页，正式版自动关窗。修正后两版 8 种情况均符合预期。下表为首次修正后完整轮，计时从同伴关闭连接前到下一个 TCP accept。每种场景单轮计时用于核对退避规则，不能代表尾延迟。

| 故障 | 正式版 | 原生 | 共同结果 |
|---|---:|---:|---|
| 共享屏幕断线 | 510.128 ms | 503.273 ms | 第二次认证成功，有新画面 |
| 虚拟屏断线 | 6005.913 ms | 6003.838 ms | 等待旧虚拟屏退出后重连 |
| 禁用重连 | 1 次 | 1 次 | 连接结束，保留窗口 |
| 迅速再次断开 | 2 次 | 2 次 | 抑制快速循环 |
| 重拨时主机身份改变 | 1 次认证 | 1 次认证 | 第二次连接在身份确认阶段终止 |
| Mac 主动结束虚拟会话 | 自动关闭 | 自动关闭 | 不重连 |
| 虚拟显示器持续休眠 | 自动关闭 | 自动关闭 | 防抖结束后不重连 |
| 约 150 ms 后唤醒 | 1 次 | 1 次 | 原连接保留，继续更新 |

原生结果来自 QA 二进制 `ab08b042c337823d13e4197bf6264f29eb41ca00f2c60a0a0affe69a527813fd`。每次运行的目录包含进程退出、阶段时间、同伴收发计数及终止分类。这里没有模拟网卡切换、路由器丢包及真实 Mac 注销。

### 首次使用与版本辨识

`d4a2c2d` 到 `1d3cfda`。首屏“连接指南”说明共享、地址和显示方式。查找由用户发起，Windows DNS-SD 在同一个 3 秒窗口内按变化通知。仅有一条同主机同端口记录时直接选中，多账户由用户选择，切换设备不自动连接。用授权 Mac 的 `PERCHDESK_TEST_HOST` 运行 `cargo test -p ard-links supplied_service_is_returned_by_windows -- --ignored --nocapture`，只输出首次和最终结果的时间。合成双账户场景验证选择框打开后设备离线仍能选择指定配置。

首页和 Studio 登录框失焦后丢弃编辑历史，应用失焦隐藏明文。中英文启动器在 740×530 逻辑像素下检查，覆盖主备地址同时失败、过长进度和取消。正式版更新清单只提供单个程序，预览在替换前确认。离线测试使用仓库清单和模拟按键，未对用户安装执行更新。

第八包之后的 `f779faf`。在独立桌面向 150% 缩放、740×530 的原生窗口投递鼠标和键盘消息。相同的英文深色空白配置，旧候选填地址后回车会失焦，后续账户和密码均为空。新候选及中文浅色窗口完成地址、账户、掩码密码输入，未发起连接、未写入配置。单测另覆盖错误端口重新定位、修改账户失效旧密码、按住回车和同帧输入法事件。未验证实物键盘和输入法候选窗。

### 地址与身份选择

`qa/native/routes.py` 在新建的 Windows 私有桌面和临时配置下运行。两个端点分别绑定 IPv4 和 IPv6 回环，由系统分配端口。备用地址情形下主地址占用端口但不监听，其他情形下备用端口处于监听，检查是否发生多余的连接。使用虚构账户，既不读取设备密码，也不访问真实 Mac。每轮核对信任记录数量、所绑定的主端点和文件内容，结果只写校验状态。

```powershell
python -B qa/native/routes.py --build release --output .work/address-baseline
python -B qa/native/routes.py --build native --output .work/address-native
python -B qa/native/routes.py --build package --exe $exe --output .work/address-preview
```

七项分别为 IPv6 直连、IPv4 失败转 IPv6、IPv6 失败转 IPv4、主端身份已变、备用端身份已变、合成账户登录被拒和等待协议问候期间关闭。身份变化的两项要求在提交账户前停止。登录被拒时不应改走备用地址。关闭负例要求在对端未发送任何数据时退出，不产生主机记录。成功的三项核对加密和只读更新，带探针的原生进程还需在退出前保有 RFB 画面。该测试不覆盖路由器故障、跨网段访问、真实凭据重置或隧道。

[两版各七项的结果](windows-connection-01.json)都符合预期。初版原生窗口在发起连接时就通知启动器正在登录。在主机身份改变或仍等待问候时也会误报。现在共享核心完成登录应答写入后才通知一次，不传递用户名、密码或服务器身份。修正后，身份变化只报告窗口和转入手动连接，登录被拒多出一次登录通知，问候阶段关闭只有窗口通知。成功路径的三个原生首帧耗时依次为 24、2089、2069 ms。每个场景只有一次计时，未据此比较速度。

同一主机的一组地址先试原首选，按 [RFC 8305 的建议间隔](https://www.rfc-editor.org/rfc/rfc8305.html#section-5)在 250 ms 后试另一地址族，明确失败可提前。最多同时尝试两个 TCP 连接，25 ms 一次检查取消。仅向选中的连接发送协议数据。`.local` 仍先问多播，系统答案、发现提示、用户备用地址和 SSH 均按各自原有顺序处理。

Windows 私有桌面另以 `localhost` 的同一端口分别监听两个回环地址，逐一用已满的待接受队列模拟无响应。系统首选 IPv6。进程启动到另一端接受连接，按 v0.3.6、上一版原生、此次原生排序，IPv6 阻塞为 839/2266/494 ms，IPv4 阻塞为 2744/205/203 ms。每种各一次，均在协议问候前关闭，未发应用数据。此时间不代表首次出图。 本次七项身份与地址检查均通过。

### 临时防休眠和备用地址

普通或高性能虚拟屏需要用户开启保活，且已加密、获准并提交过对应画面。SSH 隧道和共享原屏不自动启动额外保活连接。直连时使用当前会话的 TCP 对端并将端口改为 22，保留 IPv6 的 scope。主地址、发现地址和备用地址仍共用用户配置的 Mac 名称下保存的 SSH 主机密钥。主机身份校验在账户认证前完成。没有继续使用原连接时丢弃旧的状态接收端，避免上轮回调覆盖新会话。界面分别提示远程登录不可用、身份改变、认证失败和 macOS 保活命令失败。

```powershell
uv run --with paramiko python -B qa/keep_awake_ssh_loopback.py
uv run --with paramiko python -B qa/keep_awake_ssh_loopback.py --peer
```

第二条命令使用不可解析的 `configured.invalid` 作为保存的名称、一个随机回环端口作为真实对端。测量两次续租、关闭时 EOF、认证拒绝、主机密钥变化前没有提交账户，以及异常断开后约 30 秒重新建立租约。两个入口均检查临时配置内仅存在预期的一个 SSH 身份文件。测试服务只响应续租协议，未执行真实远程命令。LAN 长测另用 `qa/native/studio.py --keep-awake`，从本地配置复制已有的桌面和 SSH 身份到临时目录。

### 窗口、菜单和快捷键

#### 缩放和平移

`03b6633` 让高级共享在本地缩放后同时提供“适应窗口”和“显示原始像素”，任选一项即可到达。悬停原始像素会提示当前键位对应的 Alt 或 Ctrl+Alt 拖动。原屏和高级共享的标准画质子菜单在旁边放不下时需要点击展开，避免滚动时盖住其他选项。从第十一个 Windows 预览包起包含这些改动。

* 用下方英文小窗口命令加 `--exe target/debug/hu-remote.exe`，150% 缩放，640×480 内容区。修改缩放入口后，滚动两次意外展开画质列表，点击显示设置落到列表上。修正弹出条件后，同样的滚动和点击能进入设置。诊断、小窗、F11、F10 及还原通过。
* 另用临时 QA 驱动在英文浅色 640×480、中文深色 1280×720 做加密回环。隔离窗口本身没有焦点，首轮合成触控被忽略。仅给触控事件所在帧模拟焦点，临时配置启用触控板模式，两组均完成双指缩放 → 适应 → 原始像素 → 适应，主动点开画质改为 16 阶灰度，再完成原窗口回归。对端按键、指针、手势、剪贴板及文件传输均为零。已移除临时驱动。实体触屏、键鼠和平移手感仍待验证。

#### 窗口回归方法

`--chrome` 只用于本机回环合成的 960×600 普通虚拟桌面、固定夹具身份和独立 Windows 桌面。脚本在测试子进程的 egui 输入队列中提供点击、滚轮、Esc、F11 和 F10。真实键盘、系统鼠标和剪贴板不参与。只保留合成窗口的菜单、设置页、会话诊断和其他时刻的标题条。该选项不接受 LAN 参数。

```powershell
python -B qa/native/windows_ab.py --build native --mode virtual --seconds 12 --chrome 640 480 --language en --theme light --output .work/chrome-en-small
python -B qa/native/windows_ab.py --build native --mode virtual --seconds 12 --chrome 640 480 --theme dark --output .work/chrome-zh-small
python -B qa/native/windows_ab.py --build native --mode virtual --seconds 12 --chrome 1280 720 --language en --theme dark --output .work/chrome-en
python -B qa/native/windows_ab.py --build native --mode virtual --seconds 12 --chrome 1280 720 --theme light --output .work/chrome-zh
```

150% 缩放，窗口内 4 组各 8 秒。标题栏最小可拖动宽度依次为 112.5、115.7、235.8、239.0 DIP。640×480 小窗的快捷入口收进菜单，滚动两次到显示设置。大窗无需滚动。按 Esc 关闭设置后点两次置顶小窗，F11 进入全屏、F10 固定并取消、F11 退出。四组均还原窗口和内容区，合成同伴均未收到按键、指针、文件或剪贴板操作。前一轮英文测试的滚轮落点停在嵌套菜单入口，未进入设置。复测把落点放到菜单主体内，便于复现。菜单上滚动条常显，未选中框单独描边。这里没有覆盖系统级键盘钩子、物理拖拽或跨屏移动。

更新的用例增加关闭设置、重新打开工具菜单和会话诊断。合成同伴通过加密的 1102、1107、1109 发送虚拟账户、16×16 双色位图、设备版本和输入源。旧式方形像素和 PNG 分别测试通道顺序与透明度，PNG 使用独立的像素尺寸及分配上限。离开诊断弹窗即释放纹理，诊断界面不向远端发送本地按键或触发剪贴板同步。测试窗口不会捕获 LAN 画面。

前两次 640×480 英文自动测试在第二次打开菜单处停下。分开模拟鼠标先移到标题栏再按下的动作，并在 Esc 后单独验证窗口已关闭，四组各 12 秒全部走完 24 个步骤。每组均生成 11 张合成截图，能打开带头像的诊断、关闭并完成迷你、全屏、固定工具栏和还原，远端误发事件为零。小窗滚动两次，大窗至多一次。

### 独立 x64 原生预览和源码重建

便携版与正式构建脚本分开。先安装 Python 3.12 或更新版、Git for Windows、MSVC x64 C++ 工具与 Windows SDK、Rust 的 x86_64-pc-windows-msvc 工具链。系统的 `tar.exe` 需要能读 zstd 归档，见 `tools/build_native_audio.py`。下面的打包命令默认获取缺少的锁定依赖、GNU Make 和 NASM。首次构建前的离线清单检查需要先准备 Cargo 缓存。

```powershell
python -m pip install pefile==2024.8.26
cargo fetch --locked --target x86_64-pc-windows-msvc
python -B tools/native_licenses.py --check
python -B tools/package_native.py --output-dir dist/native/preview-x64 --hevc --preview-number 14
python -B tools/package_native.py --verify dist/native/preview-x64
```

只需要 AAC 库时省略 `--hevc`。离线构建使用 `--offline --make-package $make --nasm-package $nasm`，两个路径分别为 `make-4.4.1-3-x86_64.pkg.tar.zst` 和 `nasm-3.02-win64.zip`。归档摘要由构建脚本校验。程序采用无默认特性的 release 配置，不启用 QA。脚本只写本地新目录，保留已存在的输出。更新源、安装、签名及发布均不在打包范围。

`Windows-x64` 与 `Hu-Remote-native-Windows-x64.zip` 逐项核对。可替换解码库的完整源代码同包附带，`Hu-Remote-native-source.zip` 包含本次构建源码、所有标有 MPL 的派生文件和用于迁移对照的旧版代码。原生运行目录没有 JS、HTML、WASM 或额外浏览器运行时。源码归档从 Git 跟踪清单读取，解压后从 `native-source-files.txt` 重建，构建过程中源文件有变动即停止出包。另检验 x64 PE 普通导入和延迟导入、解码库导出、依赖图和嵌入标记。这些静态检查与实际进程树检查分开记录。

在同一 Windows 主机核对便携目录的运行时。先按上文准备测试素材。以下用合成加密回环，媒体是静音，限只读，不连接用户的 Mac。每次开始前比对程序和动态库与 `build-info.json` 的摘要、架构、配置和特性。需要至少两次完整进程树模块样本，另外保留采样不全的次数。任意一次发现浏览器模块、意外 QA 输出，或在媒体会话中从未采到解码库，均报告失败。启动超时场景没有媒体包，故不要求加载音频库。

```powershell
$exe = 'dist/native/preview-x64/Windows-x64/hu-remote.exe'
python -B qa/native/windows_ab.py --build package --exe $exe --mode share --monitors auto --seconds 5 --output .work/preview-monitors
python -B qa/native/windows_ab.py --build package --exe $exe --mode h264 --seconds 8 --output .work/preview-avc
python -B qa/native/windows_ab.py --build package --exe $exe --mode hevc --seconds 8 --output .work/preview-hevc
python -B qa/native/windows_ab.py --build package --exe $exe --mode hevc --no-nvdec --seconds 8 --output .work/preview-hevc-compat
python -B qa/native/hp_lifecycle.py --build package --exe $exe --output .work/preview-startup
```

最后一个 HEVC 兼容测试需要含 HEVC 的动态库。便携版没有逐帧探针，结果只能说明连接、加载模块、协议确认和退出行为，不能由此断言视频已提交、声音已播放或每帧使用了某个解码器。

也可以执行完整的便携包回归。专用脚本在运行前后都校验整个交付目录，逐项确认程序和解码库身份，并把固定的 36 项场景写到交付目录之外。7 项地址与身份、7 项访客、8 项断开和重连、6 项启动恢复沿用上文测试端。另 8 项覆盖原屏显示器变更、标准虚拟屏、1080p 单条带、4K AVC、4K HEVC、关闭 NVDEC 后的两种编码、加密后另发虚拟屏请求。媒体均为静音合成回环。访客控制仅核对模式，不注入输入。

```powershell
python -X utf8 -B qa/native/preview_suite.py --delivery dist/native/preview-x64 --output .work/preview-02 --expect-paths
```

该套件需要带 HEVC 兼容库的交付包。每个场景单独保存运行证据，`summary.json` 列出完整进程树样本和外层验证状态。普通构建没有提交计时。媒体输入帧数、ACK、模块加载都不等同于实际解码输出或可见帧数。脚本不会使用用户账户或安装应用。

[第一版交付回归](windows-preview-01.json)使用提交 `83b3c3b`，压缩包和便携目录在运行前后都通过独立验证。使用 `--expect-nvdec` 得到 34/36，1,106 次完整进程树模块采样均未见 Web 运行时。保留两项失败。

1. 单条带 H.264 的 16 次进程采样都没有 NVDEC。该流由 `playback/backend.rs` 分配给 Windows 原生 AVC 路径。每次采样都有该进程的 VideoDecode 活动，平均 3.37%。这批样本未检查具体的系统解码 DLL，无法单独认定后端。
2. `windows_ab.py` 只允许原生 QA 程序启动延迟确认的虚拟屏，导致打包程序测试在参数解析阶段退出。更正后仍只允许合成回环重新测试，同一包单独通过。共发送 480 帧，收到 1,920 条视频确认，音频 800 包。加密后请求虚拟屏，收到显示确认前未放行，反馈拒收零条。单项复测没有替换原始结果。

`--expect-nvdec` 仍要求每条启用驱动的 HP 流都加载 NVDEC，包括单条带。在本机另用 `--expect-paths` 核对与实际选路相符的六种 HP 输入。单条带 AVC 和手动禁用 NVDEC 的四带 AVC 要求加载微软 H.264 解码模块，且不加载 NVDEC。启用驱动的四带 AVC 和 HEVC 要求 NVDEC。上述硬件路径都要求播放中每一笔客户端进程采样有视频解码活动。禁用 NVDEC 的 HEVC 兼容路径要求无该模块且视频解码引擎计数为零。观察区间为第 2 至 7.5 秒，至少 6 个完整样本覆盖 3 秒，每次都核对 AAC 动态库。主机总体或其他进程的活动无法计入。模块和 GPU 计数仍不能证明每个画面或声道的实际输出。

### 第二次 x64 原生预览回归

[36 项交付记录](windows-preview-02.json)使用独立源码树 `60eaa26`、关闭默认特性、无 QA 的 x64 包。源码和成品压缩包分别为 21,184,320 和 18,520,925 字节。程序为 13,147,648 字节，SHA-256 为 `f6785e3a56ea78e5f03af4e7e0b60aeee886e36f2a219ff18dea2a24e13cacd0`。外层 `SHA256SUMS.txt` 的 SHA-256 为 `f129102b5e14fec3ecdcc7e48b2cb013dfc17a493c089a831f676de94994edc2`。程序 ZIP 中无网页、脚本或 WebAssembly，配套源码保留旧实现作对照。

使用上面的 `--expect-paths`，验证前后两个压缩包、便携目录和库均保持一致。12 组 36 项通过。1,145 个进程树样本中有 1,141 个完整，均未观察到浏览器运行时。4 个不完整样本分别属于禁用重连、虚拟屏结束、虚拟屏休眠、自动模式等待授权，不计入缺失模块的证据。这一结果不覆盖上一轮指定全部 NVDEC 的验收项。

| 高性能输入 | 解码路径证据 | 作业内解码活动 / 采样 | VideoDecode 均值 | 对端发送画面 / 收到视频 ACK |
|---|---|---:|---:|---:|
| 1080p AVC 单带 | 微软 H.264 模块 | 11/11 | 4.40% | 480 / 480 |
| 4K AVC 四带 | NVDEC | 11/11 | 5.55% | 480 / 1920 |
| 4K AVC 四带，禁用 NVDEC | 微软 H.264 模块 | 11/11 | 13.45% | 480 / 1920 |
| 4K AVC 四带，延后请求虚拟屏 | NVDEC | 11/11 | 5.54% | 480 / 1920 |
| 4K HEVC 四带 | NVDEC | 11/11 | 11.37% | 480 / 1920 |
| 4K HEVC 四带，禁用 NVDEC | 兼容库，未观察到硬解活动 | 0/11 | 0% | 480 / 1920 |

每项均发出 800 个音频包。表中百分比是中央观测时段的进程引擎活动，不能解读为全机负载、解码吞吐量或光学呈现率。驱动开关只作用于对应的隔离客户端。既有安装和主工作树未修改。

### 第三次 x64 原生预览回归

[包与检查记录](windows-preview-03.json)来自独立提交 `22f7da4`，包含连接指引、按设备关闭标准回退、Studio 自动重连选屏和文件保存保护。无 QA，已校验配套源码、替换库与依赖清单。成品 ZIP 18,538,525 字节，`SHA256SUMS.txt` 的 SHA-256 为 `6b38eda954cb58d2e712c12a996ace8d4eb38635f1ba113711f07e042fb08d33`。

按第二批相同的 `--expect-paths` 标准，36/36 通过。六组媒体路径和 ACK 数与上表相同。1119 个进程树样本中 1118 个完整，均未加载浏览器运行时。就地切换标准屏时一个样本不完整。这批检查不含后续首页原屏菜单与文件工具改动，也不证明真实网络的连续音频已经通过。

### 第十四次 x64 原生预览回归

2026-12-31，`296ed88`，原生开发预览 0.3.6 #14，未签名。`dist/native/preview-x64-14` 的便携包 18,660,001 字节，源码包 21,487,219 字节，清单 SHA-256 为 `2eb1e51471786652d4e5440a745f790e5f9e5d90fcd6df7d157c1270827f75a2`。第 13 包为中间构建，未安装。

* [整包 36/36](windows-preview-14.json)，包含 [连接时静音、音频提示和接收保护](#连接时静音与本机声音)。回归前后校验通过，六个高性能场景逐一检查解码路径。1129 次进程树采样中 1128 次完整，未观察到 Web 运行时。另用 QA 构建测得静音启动及正常播放两次登录的重拨间隔分别为 6,017 和 6,015 ms，33 项音频测试与组件搜索隔离检查通过，真实默认输出用静音样本验证释放及重新启动。
* 旧版示例配置启动后 486 ms 首次观察到窗口。整套本地替换后读取现有设置，在隔离桌面启动，469 ms 观察到 1500 × 975 的可操作窗口，模块完整采样 13/13，正常退出。任务栏目标和 8 份本地记录摘要保持不变。第 12 包、第 11 包和正式版 0.3.6 可回退。
* [上一阶段 45 分钟实连](performance.md#第-8-轮-4k-hevc-与音频校正试验)单列，未将 QA 专用音频校正带入包内。`be8fa26` 的拖放修改在本包之后。

### 第十二次 x64 原生预览回归

`288349f`，2026-12-31，`dist/native/preview-x64-12`，开发预览 0.3.6，未签名。便携包 18,643,653 字节，源码包 21,474,013 字节，清单 SHA-256 为 `b6ee304b175a5dc3ed93a785b5289d2a5b4878fbadb55b0a17f3e60131bfcf57`。

* [包内程序 36/36](windows-preview-12.json)，沿用第 11 包的测试和解码路径要求。测试前后均核验通过，1136 次进程树采样中 1136 次完整，未观察到 Web 运行时。Rust QA 测试 583 项通过，36 项默认跳过，格式和 Clippy 通过。包含[拖动及登录重试](#拖动窗口与首次重拨)、[保留登录草稿](#首次填写连接信息)和[HEVC 坏帧恢复](#hevc-拒绝画面后的恢复)。解码失败后在重置设备之前撤销原画面的输入确认。
* 先用旧版示例配置启动，首个窗口样本 468 ms。将整套文件部署到 Windows 任务栏原目标后，读取现有设置，在隔离桌面上启动，485 ms 观察到 1500 × 975 的可操作窗口，12 次模块采样全部完整，正常关闭。启动时间不含连接。快捷方式及 8 份配置、信任和窗口记录摘要未变。第 11 包与正式版 0.3.6 单独保留以便回退。
* [局域网同设备两次 23 分钟](performance.md#4k-稀疏更新与播放回调)用带计时的 QA 程序执行，不计入包内回归。长时音画同步和电源状态切换时的停顿仍在跟踪。

### 第十一次 x64 原生预览回归

`daa71c0`，2026-12-31，`dist/native/preview-x64-11`。包含[缩放与窄窗口菜单](#缩放和平移)修复和按当前视频通道刷新。沿用基线版本号 0.3.6，未签名，未发布。便携包 18,634,941 字节，源码包 21,451,451 字节，清单 SHA-256 为 `0803c137ca80350b7d108f9d0571288e23791150a7413d6d542c4d8d83e3ff8e`。

* [包内程序 36/36](windows-preview-11.json)。上次在编译 HEVC 依赖时按额度暂停，本轮完整重建，测试前后均核验通过。六组媒体各 480 幅、800 个音频包，单条带 480 次回执，四条带各 1,920 次。1080p AVC 和关闭 NVDEC 的 4K AVC 使用 MF，另三组 4K 使用 NVDEC，关闭 NVDEC 的 HEVC 使用兼容解码。1,122 次进程树采样中 1,121 次完整，未观察到 Web 运行时。回执无法证明画面在屏幕上的呈现时刻。
* 先用旧版示例配置启动，再将完整的原生程序目录部署到任务栏目标，原 0.3.6 目录独立保留。启动检查工具初次缺少退出回调，补齐后两次均能正常关闭。隔离桌面上实际安装程序第一个可见窗口样本为 469 ms，窗口 1500×975，13 次模块采样均完整。未接管实体键鼠。快捷方式和 8 份本地配置、信任及窗口记录升级前后摘要一致。此项不计入 36 个回环场景，也不代表远程首帧时间。

### 第十次 x64 原生预览回归

`896cf27`，本地未签名预览 `dist/native/preview-x64-10`。包含解码能力预检、[播放中刷新和输入溢出](#播放中刷新和输入溢出)的修复，以及画面中断时撤回旧的文本输入授权。便携包 18,635,611 字节，源码包 21,436,717 字节，清单 SHA-256 为 `4c08c714fa27a8b970a47f44495e87b95b283f99601c8b496e389fad04583d84`。

[包内程序 36/36](windows-preview-10.json)，运行前后完整性校验通过。六组各 480 幅和 800 个音频包，回执均齐全。1080p AVC 和关闭 NVDEC 的 4K AVC 使用 MF，另三组 4K 使用 NVDEC，关闭 NVDEC 的 HEVC 走兼容路径。1,129 次进程树采样中 1,127 次完整，未发现 Web 运行时。回环测试未采集呈现时刻，实际连续性参见[真机记录](hp-media.md)。

### 第九次 x64 原生预览回归

`405eb01`，本地 `dist/native/preview-x64-09`。纳入首次登录键盘导航和[静止画面恢复](hp-media.md#持续更新和静止桌面的缺口)。便携包 18,632,791 字节，源码包 21,409,429 字节，清单 SHA-256 为 `0714aab43553229f9362a6e45cb8e4db5351af57a65958cb850dbe56980c73ce`。

[包内程序 36/36](windows-preview-09.json)，两次包校验通过。六组视频各发送 480 幅和 800 个音频包，单带收到 480 条回执，五组四带各 1,920 条。观察到 1080p AVC 和禁用 NVDEC 的 4K AVC 走 MF，另三组 4K 走 NVDEC，禁用 NVDEC 的 HEVC 使用兼容解码。1,145 次进程树采样中 1,139 次完整，未发现 Web 运行时。此项为无损回环，不能覆盖真实链路上的卡顿和恢复。

### 第八次 x64 原生预览回归

`86c0ad5`，本地 `dist/native/preview-x64-08`。本次加入双栈连接回退、默认音频输出设备切换、单画面和四分带缺帧恢复。便携包 18,622,013 字节，源码包 21,399,526 字节，清单 SHA-256 为 `f0ffc1a1df8e91e1019084ef03374fc6064a283630dadf778c51b8cae299beb4`。

[包内程序 36/36](windows-preview-08.json)，六组解码路径、帧数、音频包数与回执数同第六包。1,132 次进程树采样中 1,128 次完整，取消握手、虚拟屏休眠与唤醒、HEVC 超时各有一次枚举不完整。未观察到 Web 运行时。此套件验证离线合成场景，实际音频设备切换和 Mac 长时体验另验。

### 第七次 x64 原生预览回归

`b71f526`，本地 `dist/native/preview-x64-07`。包含全屏修复、局域网发现更新、重连倒计时操作、多屏方位与会话恢复说明。便携包 18,601,677 字节，源码包 21,374,035 字节，清单 SHA-256 为 `886e0d835e615951e5e9a764b22300099f0ec1ecfc6472381096dc3592ef1c30`。

[包内程序 36/36](windows-preview-07.json)。六组媒体均按下列第六次的相同路径解码，帧数、音频包数和回执数一致。1,124 个进程树样本仅结束虚拟会话时有一次枚举不完整，未观察到 Web 运行时。该结果不覆盖不同刷新率的 Intel 多屏环境或真实 Mac 长时播放。

### 第六次 x64 原生预览回归

`15d21ff`，本地 `dist/native/preview-x64-06`。便携包 18,592,393 字节，源码包 21,352,469 字节。清单 SHA-256 为 `4f7df2247f7215cd68153fa2bdf61d125c14ba5aa7f18dde3a320f2c39d43a85`。不启用 QA 和音频时钟试验。

[路径和进程树检查](windows-preview-06.json) 36/36 通过，1,144 个样本中 1,142 个完整，未观测到 Web 运行时。关闭重连与结束虚拟会话各有一次枚举不完整。六组媒体各 480 帧、800 个音频包。1080p AVC 用 Media Foundation，480 个回执。4K AVC 和 HEVC 用 NVDEC，禁用后分别用 Media Foundation 和兼容解码，各组均收到 1,920 个回执。以上合成检查不包含长时实连的连续性验收。

### 第五次 x64 原生预览回归

来自 `8127f5d`，已对齐 v0.3.6 全屏修复。便携包 18,583,924 字节，源码包 21,328,722 字节。清单 SHA-256 为 `94bed30f020de6238ead0370c7ba7f55c458951ee0a597f3ef69ec216ea3331a`。

[交付回归](windows-preview-05.json)按原有 `--expect-paths` 检查 36/36 通过。1,145 次进程树采样中有 1,144 次完整，无 Web 运行时记录。身份变更场景有一次模块枚举不完整。六组媒体各发 480 帧和 800 个音频包，1080p 收到 480 个回执，4K 各组均收到 1,920 个。1080p AVC 使用 Media Foundation，4K AVC 和 HEVC 使用 NVDEC，禁用驱动后分别使用 Media Foundation 和兼容解码。此包未启用实验性音频时钟校正。

### 第四次 x64 原生预览回归

[独立包与验证](windows-preview-04.json)来自 `d26e38f`。原屏增加显示器和文件工具，自动重连保留缩放。Studio 新增会话静音和保持虚拟屏分辨率。成品 18,567,430 字节，配套源码 21,305,879 字节。可执行文件 SHA-256 前八位为 `99bc255e`，清单 SHA-256 为 `b165d31301726a80afad843787b80d7113ed10c9137e09daa609daa044dd7c17`。

同一组 `--expect-paths` 检查 36/36 通过，1,128 个进程树样本均完整，无 Web 运行时。六组媒体均发 480 帧和 800 个音频包，1080p 收 480 次回执，4K 每组 1,920 次，实际解码路径符合第二批表格。该套件未自动点击新增菜单，交互与实机证据另见下文。应用内时钟校正仍在研究中，未启用。

### 高性能会话的解码器选择

会话设置和登录后选屏使用同一策略。只有当前选择需要 HEVC 时才启动能力检查。硬件和软件分别用无账户参数、无标准输入的子进程检查，每项限时 6 秒。自动模式只有在 HEVC 4:4:4 硬解可用时才优先选择 HEVC，显式 H.264 无需等待任一检查。驱动明确报告不支持 4:4:4 时仍可使用 H.264 硬解。检查进程异常退出时自动模式避免重复进入 CUDA 驱动。

显式 HEVC 优先 NVDEC，必要时另查包含 4:4:4 解码器的可替换动态库。禁用 NVDEC 时只检查软件路径。缺少解码器或检查异常均在客户端说明，支持重新检查和手动改选。自动协商仍然每次只提供一种编码，显式选择不会静默改用另一种编码。关闭原生 GPU 选项只关闭 NVDEC，D3D11 仍用于显示，H.264 也可使用 Media Foundation。

用相同 QA 可执行文件与两套不同动态库运行下列命令。将 `--hardware-hevc` 设为本机实测的 4:4:4 硬解能力。脚本使用私有桌面、本地合成账户和两份不同的解码库，检查直接选择、自动选择、登录后更改，以及仅有 AAC 动态库并关闭硬解时能否在 TCP 连接前终止。保留进程、协议与提交失败，不能用单独的解码器测试替代。

```powershell
python -B qa/native/codec_matrix.py --aac $qaAacExe --compat $qaHevcExe --hardware-hevc yes --output .work/codec-matrix
```

首轮 4K60 四条带、每项 5 秒，6/9 通过。初始设置和选择触发的检查顺序均正确。以下失败不计为通过，另见[解码器记录](windows-codecs-01.json)。测试时有其他编译负载，不能从本轮推断独占运行时的吞吐。

* 软件 HEVC 完整提交 300 帧，发送端到截止时只发出 499/500 个音频包。
* 自动选 HEVC 时，GPU 线程启动到 CUDA 上下文耗时 798 ms，到解析器就绪耗时 1673 ms。原生视频输入队列已满，66 帧只收到 260 个条带回执，未观察到画面提交。该固定编码测试端拒绝切换，不能证明后续编码可用。
* 登录后从 H.264 切换至禁用硬解的 HEVC，条带回执 1200/1200，提交 286 个不同的完整画面及一次重复。最后提交帧距对应尾包约 443 ms，结束时未提交第 287 至 300 帧。回执不能替代出图。

[第二轮](windows-codecs-02.json)使用同一组二进制和相同参数，9/9 通过。预期无可用解码器的一项在连接前结束，另八项各完整提交 300 帧。复测说明首轮三种失败并非每次发生。负载下的解码器冷启动、队列溢出和发送端音频包数仍需分别分析。

自动启动的高性能会话从 `a664b41` 起在创建窗口时并行执行必要的检查，完成后主动唤醒窗口。手动连接仍按最终选择检查。相同的私有桌面、加密回环、4K60 四带及发送报告，启动进程至首次提交的耗时如下。可用 `windows_ab.py --build native --exe $exe --mode hevc --seconds 5 --sender-reports --output $dir` 重放，自动选择时另加 `--auto-codec`。两版均含相同的 QA 采样代码，视频摘要 `c277030c9193`。

| HEVC 4:4:4 硬解 | `5f3aaf4`（ms） | `a664b41`（ms） | 顺序 |
| --- | --- | --- | --- |
| 自动 | 851.08、693.36 | 625.91、605.68 | 旧新新旧 |
| 指定 | 825.99、781.54 | 605.72、621.31 | 新旧旧新 |

8 次各提交 300 个完整画面，收到 1200 条回执。新构建另跑上述解码选择矩阵，9/9 通过，缺解码器时未尝试连接。此处只有单机短样本，未测启动器到首次可操作时间，也未重现此前的高负载冷启动失败。

### 高性能启动超时及回退

共享核心从首次确认画面起计算 60 秒播放稳定期。加密的虚拟屏仍在启动时，首次等待 Message 1 到期后最多多等 5 秒。仍然超时且已开启自动重连时，只按原设置再试一次，两次连接之间至少间隔 6 秒。显式 HEVC 保留这一条重试路径，其余高性能故障不能自动改用 H.264 或标准画面。

自动或 H.264 会话只有在用户允许切换且服务器授予虚拟登录时才可以转到标准虚拟屏。旧配置默认允许。可在「高级设置 → 显示与性能」关闭，或在原生客户端命令行传入 `--standard-fallback 0`。关闭时，高性能媒体错误会显示原因，网络中断仍按自动重连设置处理。明确指定 HEVC 且已确认播放后发生网络中断时也可按原格式重连。未收到 Message 1、仍在首次协商且不满足继续等待条件时可在同一连接上切换。其他可恢复的高性能故障要先断开并重新申请虚拟登录，后续手动登录仍按原配置。仅展示过已确认的高性能虚拟画面不会授予普通屏幕权限。切换会撤销旧画面、停止音频并收回视频线程，重拨窗口显示倒计时和尝试次数。

原生 Windows 和 Android 在同一加密回环中关闭回退，分别等待 5034 ms 和 5019 ms，均保持无标准画面。默认允许时，分别在 5042 ms 和 5036 ms 切入已授权的标准虚拟屏。Windows 重拨场景等待 6010 ms，首个标准画面在 6535 ms 就绪。标准模式没有远程声音，Windows 在切换提示和会话诊断中均说明这一限制。

Windows 与 Android 使用 `android/tests/native_startup.py` 的相同六个加密回环场景，并注入普通画面检测误显示。以下工具对正式版只检查网络行为、进程和运行时模块。原生 QA 版另检查首帧路径、终止原因、重试次数和媒体线程退出。在回环中观测到同一连接恢复，不代表当前局域网 Mac 会批准标准虚拟登录。

```powershell
python -B qa/native/hp_lifecycle.py --build release --output .work/hp-startup-release
python -B qa/native/hp_lifecycle.py --build native --output .work/hp-startup-native
python -B qa/native/hp_lifecycle.py --build package --exe $nativeExe --output .work/hp-startup-package
```

[六项加密回环](windows-connection-01.json)在两版均通过。显式 HEVC 的两次等待各约 10 秒，重拨间隔为 6004 / 6016 ms（正式版 / 原生）。自动模式在已授权的原连接上约 4993 / 5046 ms 转入标准画面，原生首帧为 5376 ms。断开后重新申请的 H.264 用例间隔为 6008 / 6005 ms，原生首次可用画面为 6532 ms。两次成功恢复均观察到一个旧媒体线程退出。未授权和显式限制的负例无标准首帧。原生会在加密隧道建立后再次确认未授予的虚拟请求，正式版未观察到对应的加密请求。计时为单次观测，部分用例与其他工作重叠，只核对状态转换。

### 共享桌面的显示器菜单

Windows Studio 与 Android 的共享桌面都从唯一主屏开始。首次收到多个显示器且主屏标记不唯一时，保留合并视图。旧式 1101 列表只含编号和尺寸，按原顺序显示，收到非空 DisplayInfo2 后忽略旧式列表。多屏菜单按合并画面的 X、Y 排序。用户选择后如锁屏导致全部编号更换，按逻辑坐标、主副屏属性和同类屏幕中的次序恢复。明确选择全部时保持合并。只剩一个屏幕时不提供切换菜单。

同一会话自动重连时，用户手选的显示器或合并视图只在内存保留。新连接收到经认证的多屏详细列表后，先按原编号再按同类屏幕次序恢复。系统自动选择的主屏不算手动偏好。手动重新登录、新建 Android 隧道、只有旧式列表时不沿用。Android 菜单标明主屏和选中项，旧布局的失效点击不会改选同位置的新显示器。

加密回环中，Windows 断线后 513 ms 重新建连，520 ms 请求重编号的左屏 150，未先切到 131，恢复后菜单和后续切换正确。离线 Android 模拟器的左屏、右屏重编号和全部屏三组，从失活到恢复焦点、允许输入且回读目标色块分别为 619、619、651 ms。全部屏另有一次断线前菜单至选屏回显 4144 ms，同包复测 175 ms，原因未确认。两端计时终点不同，尚无实机多显示器结果。

```powershell
python -B -m unittest discover -s qa/native -p test_monitor_fixture.py
python -B qa/native/windows_ab.py --build release --mode share --monitors auto --seconds 5 --output .work/monitors-release
python -B qa/native/windows_ab.py --build native --mode share --monitors auto --seconds 5 --output .work/monitors-native
python -B qa/native/windows_ab.py --build native --mode share --monitors menu --seconds 12 --output .work/monitors-menu
```

离线测试直接运行 v0.3.5 的 `display-info.js`，检查 SetDisplay 字节和菜单排序。自动组依次请求主屏 31、131、231、331。菜单组与 Android 共用加密回环服务端，预期为 31、50、150、142、231、全部。原来的第二块副屏消失时，剩余的第一块副屏无法匹配该位置，会重新选择主屏 231。窗口捕获限于 QA 版的只读合成账户、无剪贴板、私有桌面和本地回环。[两版自动组与原生菜单组](windows-connection-01.json)均收到上述预期命令，未观察到控制、键鼠或剪贴板消息。此处的菜单组由 QA 在原生窗口内触发。固定 960×600 的合成图用于分离选择和尺寸变化，真实多显示器、不同缩放及切换中的几何变化还需实测。

### 会话诊断和本地导出

在原生 Studio 的「工具 → 会话诊断」中查看实时摘要，展开「JSON 预览」核对内容，再用「导出 JSON」自行选择本地文件。默认文件名 `互-session.json`。确认后异步写入同目录的临时文件，成功后再替换。若目标在选择后被另一程序改动，则停止保存。预览和文件均只从固定字段生成，不序列化账号、键盘输入源名称、服务器名称、地址、SSRC、剪贴板、图像、原始时钟或配置对象。UTC 时间、软件版本、尺寸和运行计数会出现在文件里。头像仅在界面显示。

高性能会话按连续两次同代媒体报告计算最近一个区间的收包、组帧、解码和提交数。采样区间实际长度记录在 `pipeline.ms`。缺少上一次样本、代次变更、计数器回退或时钟不前进时不产生差分。显示间隔分位数取最近 10 秒内最多 4096 个 GPU 提交通知。计算分位数、生成 JSON 和窗口排版前解除视频状态锁。网络报告逐音视频流显示最近区间的接收和丢包数，另有累积尚缺、重排、重复、过期与抖动。界面分区从 1 编号，兼容字段 `network.video[].index` 从 0 编号。

* `stripeSets` 是每个分区累计输出数量的最小值。稀疏刷新下，条带可能来自不同画面。`commits` 记录捕获队列确认的提交。前者、后者、显示器扫描次数不可互换。
* `adaptiveWaits`、`inputWaits` 和 `guardedWaits` 分别跟踪提前提交、其中输入触发的进一步提前提交、提前检查后需要延长等待的次数。缺少尾条带时另计 `tailWaits`。
* `paintedRefreshes` 在旧版仅指 WebView 刷新。原生 HP 不存在这一阶段，值为空。旧 JS 的解码器跳过计数也没有统一对应值，`droppedStripes` 和 `pipeline.dropped` 留空。迟到、被替换、仅作解码参考的条带分别记录，不能相加作为丢帧率。原生传输数据放在 `transport`，没有旧版 HTTP 媒体桥的批处理统计。
* 常规声画偏差要求有效的同源 SR 映射，正值表示视频较晚。测试构建的推算不进入导出文件。

以下检查通过 Git 读取 v0.3.5 的实际面板脚本，在 Node 中替换 DOM、保存函数和媒体输入，运行原导出处理器。原生端使用私有桌面、指定回环对端和合成数据，自动打开实际面板、保存界面截图与预览字节。文件写入及覆盖保护另由 Rust 测试验证。脚本不会在 LAN 驱动界面，也不会替用户点击 Windows 保存对话框。带 `--diagnostics` 的轮次不参与性能配对。

```powershell
node --experimental-vm-modules --no-warnings qa/native/diagnostics-reference.mjs
python -B qa/native/windows_ab.py --build native --exe $nativeQaExe --mode virtual --chrome 640 480 --seconds 12 --theme light --output .work/diagnostics-rfb
python -B qa/native/windows_ab.py --build native --exe $nativeQaExe --mode hevc --sender-reports --diagnostics --seconds 10 --theme dark --output .work/diagnostics-hevc
python -B qa/native/windows_ab.py --build native --exe $nativeQaExe --mode h264 --sender-reports --diagnostics --seconds 10 --language en --theme light --output .work/diagnostics-avc
```

原生 `8e595ab8` 运行上述三个隔离用例，RFB、HEVC、H.264 均生成可解析的 JSON 和诊断面板截图。两组 HP 导出都包含四条带和静音设备计数。重复检查 v0.3.5 导出处理器，标准和高性能样本均通过。写入保护和隐私检查由独立测试覆盖，未在用户会话中打开保存对话框。

### 动态虚拟屏与按键顺序

Windows 高性能会话在用户停止拖动 250 毫秒后比较 ARD 实际发送的模式。通常至少相差 24 个 Mac 点才请求改变。原生像素匹配模式比较对齐、限幅后的像素，显示倍率变化仍单独判断。标准虚拟屏沿用 200 毫秒和 2 点的设置。自定义尺寸及固定 4K 在连接时确定目标，在会话内明确应用新设置时重新确定。跨显示器、迷你预览和还原本身不应把临时尺寸传给 Mac。

控制消息进入队列并不代表已经发出。高性能路径由写入线程确认实际请求，正在拖动或重协商时保留最新窗口目标。若首次重协商被拒或返回的仍是原画面，协议层恢复上次请求，客户端用当前窗口重算。相同模式再次失败后不会无限重发。新尺寸已经准备但画面仍不可见时，指针保持锁定。

键盘可在已确认的虚拟会话改尺寸时继续工作，滚轮和捏合在入队和发送时都检查尺寸状态。此期间按住的鼠标组合须全部松开后才允许新点击。来自原版 `_sendMouse`、`_handleWheel` 和 `sendKey` 的 147 组参考输入包含三种新点击及各七种起始和追加按键组合。Rust 对入队和写入两种先后关系分别检查。

```powershell
node --test --test-concurrency=1 vendor/viewer/ard/tests/test.studio-mini.js vendor/viewer/ard/tests/test.hp-virtual-display.js vendor/viewer/ard/tests/test.virtual-gate.js
node qa/native/wire-reference.mjs
cargo test -p ard-core --lib session::tests::resize
cargo test -p ard-desktop --no-default-features --bin hu-remote studio::follow
```

在 v0.3.5 独立源码树上首条命令对应的三个文件合计 101 项通过。独立编译窗口跟随与显示模式模块通过 9 项。完整客户端、真实窗口和换屏协商按单独的运行记录判定。

Windows 配对回环在临时配置中按测试端口保存普通窗口的位置和大小，使用 `physical` 跟随，在 150% 缩放时给 1920×1080 画面另留 57 个标题栏像素。先核对首条 0x1d 的逻辑和实际尺寸。再按住左键，改变窗口到 1280×720，超过 250 毫秒后松开。对端等 F8 按下和松开后才回复原尺寸，第二次请求才答复目标尺寸。客户端还要在重协商期间拦截滚轮和按键组合，在最终画面上发出一次坐标为 (640,360) 的左键点击，之后 22 点宽度变化不应触发协商。

```powershell
python -B android/tests/media-fixtures.py
python -B android/tests/media-fixtures.py --resize
python -B qa/native/resize_windows.py --build release --exe .work/stable/hu-remote.exe --output .work/resize-reference
python -B qa/native/resize_windows.py --build native --exe target/release/hu-remote.exe --output .work/resize-native
```

默认保持原反馈接收时序。另可对两端同时加 `--drain-before-answer`，在旧发送线程结束、新应答发出之前，非阻塞检查当时已经排队的一批反馈。详细计数见 `resize.json` 的 `queuedAudioFeedback` 和 `queuedVideoFeedback`。应答前未通过校验的包、新应答之后的旧反馈和所有其他拒收都判失败。两个模式分别对照，不能从各轮挑选通过的样本拼成一对。

两台客户端依次使用同一组合成媒体，在不切换到前台的独立桌面运行。只向测试进程及其作业对象内的子窗口投递消息。此测试覆盖加密对端收到的事件与内容区域的物理像素换算，不判断物理显示器的扫描延时、声音或真实鼠标手感。

### 窗口跟随的真实事件对照

在本机 144 DPI 私有桌面测试真实子进程、Windows 消息、加密 HP 对端和合成媒体。两版相同条件按组核对，`release` 固定为 v0.3.5 发行文件，`native` 为带诊断功能的 x64 优化构建，启动时删除影响媒体行为的诊断变量。所有回环均禁用真实剪贴板和文件交换。60 与 120 为发送节奏，不能当作物理刷新率。要求先发送至少 90 帧，按住拖动并完成一次 F8，收到原尺寸应答后至少 24 帧，第二次请求后至少 90 帧。等待尺寸确认期间不得向远端发送鼠标、滚动或捏合事件，最终精确点击中心。最后的微调不许产生第三次尺寸请求。所有被拒的反馈都判失败。

[22 像素微调原始计数](windows-resize-02.csv)中的第 1、2 组为修复前复现，未采集拒绝的尺寸，两次原生拖动都缺少松键，正式版请求的具体尺寸未知。第 3 至 9 组使用 `b003b5f` 原生输入和 `44bd86e` 测试端。前两次新增记录只比较是否执行应答前的队列检查，其余条件见表。

| 组 | 目标 | 发送 Hz | 等待中移动 | 答复前检查 | v0.3.5 | 原生 |
|---|---|---:|---|---|---|---|
| 3 | 1280×720 | 60 | 否 | 否 | 请求 1282×720 | 旧视频反馈拒收 1 |
| 4、5 | 1280×720 | 60 | 否、是 | 是 | 两次请求 1282×720，均在首次失败 | 两次通过 |
| 6、7 | 1536×864 | 60 | 是、否 | 是 | 两次多发 1560×864 | 两次通过 |
| 8 | 1536×864 | 120 | 是 | 是 | 多发 1560×864 | 通过 |
| 9 | 1280×720 | 120 | 是 | 是 | 请求 1282×720 | 通过 |

原生 7 次均完成松键、两次精确请求和中心点击，等待期间远端收到的指针及手势均为零，6 次完整通过。正式版的 4 次 1280 目标在首次请求时已失配，3 次 1536 目标在 22 像素微调时跨过 24 像素重协商门限。没有将不匹配请求改写为正确尺寸。

[整像素附加对照](windows-resize-03.csv)改用 1536×864 和 18 像素微调，在 150% 下等于 1024×576 和 12 个 CSS 像素。6 组交替先后次序，`slot` 表示组内顺序。两版均能精确发出两次请求及中心点击。第 10、14 组沿用旧时序，在 60、120 Hz 各失败一次。正式版共拒收 3 条、原生 4 条，全部在新媒体发送前被处理，匹配上一代视频反馈。第 11、12、13、15 组应答之前按当时有效的流校验一次队列，分别检查到 7 和 4 条已排队的有效旧视频反馈，两版各 4 次完整通过。它们不能覆盖旧时序失败，也不能证明 Android 跨 ADB 转发时相同。新流收到反馈的时间不足以断言客户端实际发送的时间。

```powershell
python -B android/tests/media-fixtures.py --resize-aligned
python -B qa/native/resize_windows.py --build release --exe .work/stable/hu-remote.exe --target 864p --hz 120 --motion --step 18 --drain-before-answer --output .work/check-aligned-release
python -B qa/native/resize_windows.py --build native --exe target/release/hu-remote.exe --target 864p --hz 120 --motion --step 18 --drain-before-answer --output .work/check-aligned-native
```

默认仍为 720p、60 Hz、同位置、22 像素微调、旧时序。`--motion` 让等待期间的组合键分别偏离中心 5 和 9 个设备像素，最后仍须精确点击中心。每次使用新目录。第 1、2 组旧文件无新字段，不能直接送入新版判定器。

### 对端何时收到旧反馈

`c4f4414` 的 `--trace-handover` 仅供本机回环诊断，要求带 QA 特性的原生程序、独立测试桌面和回环地址。Windows 进程和测试端使用同一台主机的 QueryPerformanceCounter。每代两路套接字各保留成功发包数和最后一次 send 调用前后计数，不采集报文、地址、键值或视频。诊断另存完整读入控制消息、分派它和实际启用新媒体时刻。RFB 写入返回前，另一进程可能已经完整读到应答。各次区间只按可证明的先后归类，边界相交均不下结论。

[十次诊断的 20 次切换](windows-resize-clock-01.csv)分别覆盖同坐标及移动组合、60/120 Hz、18/22 像素变化。两种接收时序分别执行五次。每次都完成首次请求、原尺寸应答、再次请求、新尺寸点击，没有等待期间的指针或手势。逐代核对的 16 条音频反馈均正常处理，2,603 条视频反馈中 2,599 条通过，4 条按旧时序被拒。未在原始失败上改判。下表仅列有拒收的切换。单位 µs。

| 次序 | 新应答序号 | 旧视频最后一次发完至开始写应答 | 写完应答至处理旧包 | 拒收数 |
|---|---:|---:|---:|---:|
| 6 | 2 | 6,434.6 | 397.7 | 1 |
| 6 | 3 | 8,500.7 | 409.6 | 1 |
| 7 | 3 | 7,943.2 | 309.7 | 1 |
| 9 | 3 | 6,341.6 | 469.0 | 1 |

发送由一个线程串行完成，最后一次发送调用已在新应答写入前返回。由此可排除这些旧反馈是在客户端收到新应答后才发出的解释。无法用此证据区分内核转发耗时与测试端收到后等待处理的时间。20 次应答写入耗时 43.0 至 98.2 µs，测试端写入返回到客户端工作线程激活的中位数为 75.4 µs。两路都按上一代成功发包数等于正常处理、应答前检查及拒收的总和逐代核对。最后一代仍在使用，没有纳入跨代核算。没有给旧反馈追加宽限期，没有暂停客户端对仍有效媒体的确认。这些时序不用于热路径性能比较，也不代替 ADB 或 LAN 的证据。

```powershell
cargo build --release --no-default-features --features qa -p ard-desktop --bin hu-remote --locked
python -X utf8 -B qa/native/resize_windows.py --build native --exe target/release/hu-remote.exe --target 864p --step 18 --hz 120 --motion --trace-handover --output .work/clock-raw
python -X utf8 -B qa/native/resize_windows.py --build native --exe target/release/hu-remote.exe --target 864p --step 18 --hz 120 --motion --trace-handover --drain-before-answer --output .work/clock-queue
python -X utf8 -B -m unittest discover -s qa/native -p "test_resize*.py"
```

两条运行命令都需要把解码 DLL 放在程序旁边，按前述步骤生成两个尺寸的数据。带 `diagnosticClock` 的结果单独存放。缺读数、跨代包数不守恒、时间顺序不符或错误的启用顺序均使计时检查失败。

共享核心 `e9856a5` 将反馈暂缓窗口收窄到读完应答至媒体切换生效。[与正式版同条件复测](windows-resize-04.csv)时，两版均在原时序下失败 2/2，增加应答前检查后通过 4/4。[独立计时的 20 次切换](windows-resize-clock-02.csv)中，16 条音频反馈全部有效，视频有效 2,612/2,618。6 条拒收的末次发送都在开始写新应答之前，最少提前 266.4 µs。第 16 次还记录了 3 条额外键盘事件，已有记录不能确定类别。键盘计数为整场值。保持失败判定，未在客户端增加延时或丢弃有效流的反馈。

### 会话面板在缩放切换时的交互

输入设置、显示与音频、会话诊断、文件与剪贴板、密码确认共用一套原生面板布局。较小窗口中标题可以随正文滚动，主要操作保持在正文外，极窄时按钮上下排列。文本输入、音量数值编辑和默认值恢复仍可用。文件传输在状态变更时定位到反馈，连续进度更新保留用户当前的滚动位置。密码确认依然需要显式点击和 Windows Hello。

```powershell
cargo test --offline --locked -p ard-desktop --no-default-features --features qa --bin hu-remote -- modal_ --test-threads=1
```

测试从 640 × 480 物理像素内容区开始，在同一个 egui 窗口内以 25% 步长从 100% 切换到 400%，覆盖中文和英文。五组测试含 9 种状态，每种语言和倍率检查外框、操作按钮边界、启用状态与按下及松开事件。无效尺寸不得触发“应用”。长文件名、导出失败、折叠标题和手势输入错误均有回归用例。

这是离屏交互测试。诊断和文件用例给真实面板提供模拟正文，密码用例只验证两枚按钮的命中结果。系统 DPI 切换、文件对话框、Windows Hello 和跨物理显示器的可见性仍需另测。

另用 QA 可执行文件从工具菜单实际打开上传、下载、剪贴板和输入设置，再按 Esc 关闭。该路径要求本地测试账户、私有桌面和已关闭的双向剪贴板。它不点击选择文件、发送、接收、保存和验证身份等操作。检查使用 Pillow，比较完整的面板状态、返回后的窗口、图片尺寸和除去标题栏的内容。

```powershell
python -B qa/native/test_panel_report.py
python -B qa/native/windows_ab.py --build native --exe target/release/hu-remote.exe --mode virtual --chrome 640 480 --panels --seconds 11 --theme light --language zh-CN --output target/panels-zh
python -B qa/native/windows_ab.py --build native --exe target/release/hu-remote.exe --mode virtual --chrome 640 480 --panels --seconds 11 --theme dark --language en --output target/panels-en
```

QA 程序 `8e595ab8` 在 150% 缩放下完成上述两轮，已逐张查看简中浅色和英文深色的实际截图。640×480 内容区的输入面板可滚动，恢复默认、取消和保存保留在底部。剪贴板、收发文件面板均能显示并关闭。私有桌面没有获得前台控制，发送和读取按钮保持禁用。另行查看三张空白访客表单，观看、控制、只读控制分别保留各自的方式与提示。只读控制明确说明获批后仍只能观看。未向真实 Mac 发送访客申请。

### 文件和剪贴板授权的持续性

`3403bf6`、`a3db456` 将文件、剪贴板任务绑定到发起时的可写会话。后台线程不持有会话的强引用。切换只读、失去虚拟屏或断开会使先前的许可失效，重新获准后不会恢复旧任务。已确认的虚拟屏普通改尺寸时，指针坐标可能暂不可用，文件和文本传输仍可用。权限检查还保留本机的前台窗口、剪贴板序号和目标文件状态检查。

```powershell
cargo test --offline --locked -p ard-core --lib -- session::access session::tests::resize
python -B qa/native/exchange_windows/loopback.py
```

新增用例覆盖不同会话、短暂只读往返、临时丢失显示授权、仅解码恢复以及旧上传完成通知先于下一次界面刷新到达。加密回环核对 279 条记录，上传 0、32,769、2,097,153 字节，最大文件再次下载后逐字节一致。取消、图片发送与读取、模拟粘贴和 Finder 选择均完成。未调用用户的系统剪贴板。

### 画面与输入交接的复查

| 路径 | 变更 | 检查点 |
|---|---|---|
| 剪贴板回复 | `3bce3fa`、`ffb87fa` | 过期图片回复只移除其对应的本地请求。请求入队、解码和交付均保留原授权，失权时已排队的自动同步、手动文本及图片不再发送 |
| 文件传输 | `ffb87fa` | 文件作业绑定原授权和作业编号。数据读入前后、开始发送分片时、交付已写完的私有暂存对象时分别复核。旧取消消息不能替换当前作业 |
| Windows Hello | `cb6ba44` 后续扩展到原屏 | 原屏和 Studio 使用独立的 `TypingPermit`。确认、验证返回、写线程实际发出键值时均检查原会话、控制权限、显示器切换历史、已交付的画面尺寸代次和视频代次。普通键入仍可在尺寸交接时使用，文件和剪贴板授权保持独立 |
| 延迟图片粘贴 | `386f636` | 本机剪贴板序号改变只取消这次粘贴。若原授权已失效，连同后续积压的键、文字和复制通知一起清空。已实际按下的键由控制线程释放一次 |
| GPU 合成 | `3edbe01` | 区分解码器上一次提交和此刻可见的画面。恢复时仍有保留图可以沿用，保留图撤下且替代图未到时暂停输入。静态桌面重新显示时可直接重挂，不能多算一次视频提交 |

```powershell
cargo test --offline --locked -p ard-core --lib -- session::tests::resize::revocation session::tests::displays session::tests::clipboard
cargo test --offline --locked -p macdesk-studio --no-default-features --lib -- playback::tests::coverage
cargo test --offline --locked -p ard-desktop --no-default-features --bin hu-remote -- studio::media studio::controls input::deferred
python -B -m unittest discover -s qa/native -p test_resize_windows.py
python -B qa/native/exchange_windows/loopback.py
```

同尺寸显示器之间往返、画面尺寸变化后恢复，以及未收到显示器切换回复时，旧确认都应当失效。相同编号重复上报不会中断确认。HP 解码恢复时可以保留最后的画面，直到替代画面提交成功才允许新确认。原屏第一帧尚未交给查看器时也不能确认。测试用本地通道模拟 Windows Hello 返回，检查验证期间短暂切到只读再恢复的情形。加密回环增加了等待粘贴时的只读往返，核对 40 次按下或释放，结束时没有按住的按键或鼠标按钮。

这些检查不会替用户操作系统剪贴板、输入真实密码或发起访客请求。窗口保持前台、Mac 上的实际焦点位置、物理输入和真实显示器仍需单独验证。

### 原屏中的显示器、文件和重连

从 `20211f8` 起，原生 Mac 账户原屏在同一连接中提供显示器和文件工具。宽窗口直接打开显示器菜单，窄窗口从“窗口”进入。原屏默认合并显示，沿用原画质设置和文本同步策略。手动图片工具不启用自动图片同步。只读、VNC 和兼容路径保留各自限制。

复测用 Windows 私有桌面、加密回环与隔离配置。用 QA 构建连接 `android/tests/mac_fixture.py` 的本地对端，按 `monitor_fixture.py` 提供三屏列表，关闭系统剪贴板同步。打开“窗口”后点画面以收起选单，再次点击操作。修改前收到第一次按下，修改后只收到第二次。另测 640 × 480 英文深色工具页、显示器重新编号和分块上传下载。

`d328e2b` 在同一连接的自动重试中保留显示比例及工具栏固定状态，分辨率一致时保留平移位置并按当前窗口约束。用 `MACDESK_QA_RECONNECT=1`，窗口 1440 × 975，1.25 倍界面，切至 1∶1、选左屏 50 后断开测试端。重连提供第二组显示器，断开至重拨 1,001.5 ms，至请求左屏 150 为 1,008.7 ms，至收到预定测试点击为 1,601.9 ms。960 × 600 合成画面横向覆盖像素 240 到 1199，点 (640, 500) 收到 (400, 263)。仅验证到该次点击时已可操作。Studio 独立回环从断开至选中 150 为 532.8 ms。均未测实体设备或真实 Mac 输入延迟。

### 登录与临时仅查看

`15d21ff` 选中设备后将光标放在缺少的地址、Mac 账户或密码。启动时自动选中、保存设置都不移动光标。私有桌面 740×530、150% 缩放，用隔离配置选择原屏设备，分别补密码和补账户后按 Tab 填密码。按回车前无连接，回车后均建立加密回环，点击画面和 F8 各收一组完整事件。未保存测试密码。

`0b73c02` 原屏打开“窗口 → 仅查看”即可暂停控制。使用中、英文界面分别实测，缩放 150%、640×355、禁用剪贴板。断线约一秒后重连，首次控制模式依旧为只看。暂停后及重连后尝试点击、F8 都未送达，明确恢复后才收到一次点击和一组按键，未残留按键。仅限原本允许控制的会话，访客和原本只看的连接无法借此取得控制。

`ff7d92f` 会在本次查找中合并分批返回的名称和地址，刷新不会保留上次的连接提示。实测已知 Mac 首次出现约 274 ms，查找共 3.02 s。查找失败或打开连接指南后，“手动添加”新建连接，“手动输入”保留未保存的表单。两者与重试、查找均可由辅助功能识别为按钮。多屏使用 Mac 合并画面的排列标注相对主屏的位置。共享模式 `--monitors menu` 加密回环通过，未测真实多屏。

原屏倒计时可点“立即重连”或用 Esc 取消。私有桌面、加密回环、640×355、150% 缩放，正常等待至重拨 1002 ms，主动点击在断开后约 575 ms 发起重拨，Esc 未再连接。仅查看模式跨重连保留，确认恢复控制前未接收到测试输入。英文断线原因在 `2544622` 修正后已复核。虚拟屏保留至少 6 秒的释放等待。

### 临时静音与保持当前分辨率

高性能会话可在工具栏静音或恢复，窄窗口收入“工具”。连接中断时，未确认的音量预览不能使恢复后的声音更响。仅本次会话生效。用 1080p 合成 H.264 和静音 WASAPI，点击两次工具栏，解码计数从 218 到 509 期间静音计数保持在 56,160 对，随后增至 200,160 对。未测实际听感。

虚拟屏选择随窗口调整时，可在“工具”勾选“保持当前分辨率”。本地缩放继续生效，不改每台 Mac 的偏好。设置页预览保持的尺寸，重拨继续使用它。取消勾选或显式切换尺寸策略即恢复按所选方式调整。固定模式无此菜单。

* 私有桌面只读检查，窗口宽 1680 缩到 1536，保持期间零次重配。解除约 252 ms 后请求 1536 × 864。固定源仍答复 1920 × 1080，又请求一次。该轮媒体和时钟检查不通过。
* 可操作检查用 `resize_windows.py` 的原生、864p、60 Hz、18 像素、移动、应答前检查组合。在 144 DPI 中文界面临时扩展驱动，拖拽前勾选，放开 780 ms 后确认仍只有一个媒体流且未请求重配，取消勾选再走原流程。中间两轮未收到中心点击、未能取消保持。改为一次检查窗口归属后连续投递一整次点击，`e2a09b27` 拖动 454 ms，F8 一对、两次精确请求、一次中心点击，全程零拒收。隔离桌面偶发丢失合成点击的原因未确定，尚需实体键鼠验证。

[实机窗口调整的画面与声音间隔](performance.md#局域网虚拟屏连续调整窗口)仍列为日用问题。

### 后台断开计时

`22f0f4d` 将后台期限保留到同一次自动重连结束。窗口恢复时先检查是否已到期，再处理拨号和输入。提前还原或手动断开清除计时。未开启时不计时。

用两个隔离桌面分别启动第九包和修复版 Studio，使用临时配置设置 5 分钟后台断开，开启自动重连、仅查看，关闭剪贴板。加密原屏回环提供静态首帧。以最小化指令为起点，确认最小化约 15 秒后断开首个连接，保持窗口最小化直至对端观察到第二次断开。两版均重新认证一次，旧版 316.017 s、新版 300.008 s。都返回手动连接，键鼠及双向剪贴板计数为零，正常退出。未验证系统休眠。

### 播放中断后的首次高性能重连

`5660012` 把两端的恢复选择放到共享核心。已经确认过高性能画面，首次传输中断且允许自动重连时，先用原设置重试，保留音频机会。再次连接后若播放不足 60 秒又断开、首帧前断开或发生明确的媒体故障，才按授权和用户设置判断能否切换标准虚拟屏。每次新连接重新认证，显式 HEVC 和关闭切换均不降级。

加密回环在 1080p H.264 播放 120 帧后断开控制连接。第 11 包同源 Windows QA 和 Android q50 调试包分别在 6023、6053 ms 后改走无声标准模式。修改后 Windows 两次都收到 120 帧确认及 200 份音频反馈，重拨间隔 6025 ms。再模拟一次连续早断时，第三次按授权使用标准模式，禁用切换时三次都保持高性能。关闭自动重连时只提示手动操作。复现用 `qa/native/hp_redial.py --windows <QA程序>` 或 `--disposable-emulator <专用模拟器>`，先生成完整 1080p 测试流。脚本检查重新登录后确有音视频播放，允许末尾在断开时仍有在途数据。

局域网 Mac 实测在 `908e904` 的临时 QA 构建上用已保存的配置副本，4K H.264、仅查看、静音并关闭剪贴板。显示约 8 秒后仅关闭测试客户端自己的连接。前后相邻 DXGI 提交间隔 8201 ms，自动重拨一次，两段均为 NVDEC / D3D11，高性能音频解码 840、1658 包，末次采样各无欠载。两段帧间隔 P50/P95/P99 各为 17.43/76.12/85.46 和 17.50/76.74/85.42 ms，中断间隔单列。仍有周期性停顿。此测试未计入物理掉线探测时间，也未验证扬声器听感。

`703a4fd` 保留 TCP 空闲 30 秒再探测，按套接字尝试设置 3 秒间隔和 4 次重试。Android 在系统允许时同时限制未确认数据等待，保留更短的系统限制。专用 AVD 上对端暂停读取时旧配置到 51.96 秒仍阻塞，修改后 42.49 秒返回超时，正常空闲 47 秒可继续收包。不同网络和内核的耗时可能不同。Windows 另在 `cc7d32b` 对设备配置的原子替换受阻时延迟 4、12 ms 重试，仅重试替换。实测占用 8 ms 后可保存，持续占用仍报告失败、原件逐字节不变且清理本次临时文件。

### 首帧取消和接收停顿

`385f1fd` 将认证后的等待分成虚拟屏启动和等待画面。Windows 私有桌面加密回环，640 × 480 虚拟屏点击取消、共享原屏按 Esc 都没有远端输入。按住取消跨过首帧再松开也未发送鼠标操作。正常看到画面后，原位置点击送达，取得焦点后 Esc 按下、松开均送达。一次补请求在 4.07 秒得到完整图像。始终无图且关闭重连时只补一次，14.01 秒断开。

`2759860` 在同代连续音视频活动后，5 秒内三次接收间隔超过 50 ms 且各不超过 250 ms，两端会话信息会提示用有线网络对照。提示自动消失，不写入导出报告。真实 Mac 动态虚拟屏 2240 × 1364 HEVC 硬解、仅查看、静音。第 11 包同源码 QA 与新 QA 两次分别 38、42 秒，提交间隔 P50/P95/P99 为 16.34/19.46/81.94 和 16.38/19.41/83.12 ms。第二次从启动器进程开始到首次 DXGI 提交 3.34 秒，长间隔 74 次，首个带提示的状态样本为会话窗口启动后 5.87 秒。两轮均无重连或音频欠载，未证明[周期性停顿](performance.md#周期性停顿诊断)消除或链路归因。

### 拖动窗口与首次重拨

Windows 在 `fd8872f` 之后等用户松开系统窗口边框再调整远端虚拟屏。私有桌面加密 RFB 虚拟屏回环，144 DPI，用系统大小调整消息模拟拖动，停在两处中间尺寸。修改前两次提前请求，修改后中途零次，退出调整 185 ms 后只请求最终的 1024 × 576。高性能 H.264 回环缩到 1664 宽后取消，没有调整远端。随后原有 864p 测试两次请求均完成，F8 与中心点击送达，旧反馈拒收为零。上述均为合成消息，真实跨显示器拖拽仍待验证。

`4bff6d8` 把 Studio 和 Android 的重试间隔、次数与循环保护放到 Rust。虚拟屏重试至少等 6 秒，原屏首次 0.5 秒，已稳定播放 60 秒重置预算。失败拨号只能继续已有重试，认证成功但首帧前断开可启动一次恢复。手动取消、身份冲突、登录拒绝及关闭重连仍由各端先过滤。Windows 高性能回环 6030 ms 重新登录，两次各确认 120 帧、收到 200 份音频数据。

### HEVC 拒绝画面后的恢复

`3b73b60` 仅在已显示、允许完整刷新的 NVDEC 会话中尝试局部恢复。拒绝出错画面后，释放同批未展示的输出，重新创建解析器和解码器，保留最后画面和音频。只从同一代的完整独立画面恢复，200 ms 内等不到、首次显示未完成或五秒内再次失败仍触发原有恢复。设备和映射故障不适用。

可用 QA 构建重现。仅给测试进程设置 `HU_QA_REJECT_PICTURE=455`，执行 `python -B qa/native/windows_ab.py --build native --exe <QA程序> --mode hevc --seconds 6 --hevc-vui p3 --separate-sampler --sender-reports --output <新目录>`。在第 455 个正常表面模拟硬件拒绝，前后提交间隔 156.24 ms，提交的四带编号从 449–452 跳至 481–484，未出现跨帧拼接。维持一次协商，对端发送 360 幅并收到 1440 个条带反馈，音频设备未重启。改为 291 后下一独立画面超出期限，452.39 ms 后进入第二代，仍用 HEVC。两轮末次采样各有一次音频欠载。后一轮不符合正常播放工具的单代检查，保留失败，不纳入无损成绩。

另在真实 Mac 仅查看、静音 4K 会话中用同一开关模拟一次拒绝，序号 740。前后提交间隔 79.61 ms，下一次四带全部更新，未重启音频设备，2120 包均解码，零欠载。此处只模拟客户端拒绝，未向 Mac 注入异常数据。

### 首次填写连接信息

`c128e03` 修复首次连接时重复点击手动连接、或再次选择当前发现的 Mac 会丢失已填信息的问题。再次选中相同地址和端口时收起密码明文并定位下一项，换端口或新建连接不继承旧密码。用启动器控件回放复现后修复，启动器 43 项通过。

### 连接时静音与本机声音

“高级设置 → 显示与性能”按设备保存直接高性能连接的静音偏好。旧配置默认播放，工具栏操作随本次重连保留，不改下次手动连接的偏好。静音时丢弃待播音频，释放 WASAPI 输出，取消静音后从新包开始。测量用的静音输出独立于用户开关，仍实际解码和提交无声音频。设置和诊断面板区分缺少组件、解码器、输出设备和播放线程错误，报告仅保留固定类别与累计次数。

使用 `qa/native/hp_redial.py --windows <QA程序> --start-muted` 验证两次虚拟登录均接收并确认 120 幅画面和音频反馈，两次均不启动设备。另用 `qa/native/exchange_windows/loopback.py` 验证系统关闭窗口时对未保存的接收结果先询问，保存中保持窗口，保存后可直接关闭。只在当前有效会话内保留未保存文件。

打包时可传 `--preview-number`，首页、会话报告和 `build-info.json` 会显示包号，正式版更新比较仍使用基础版本。

### 原屏和虚拟屏的文件拖放

`be8fa26` 在原生启动器启用拖放。此前原屏禁用了拖放，虚拟屏在资源管理器持有焦点时丢弃选择。两个窗口现在只在已有有效权限、无其他弹窗和传输时接收候选路径。面板要求窗口获得焦点并明确点“发送”才读取文件。加密回环用失焦的 egui 拖放事件复现，改动后选中三项，无自动传输，重新授权当帧和弹窗中均不接收。确认后依次发出 0、32,769、2,097,153 字节并核对回读。尚未复测资源管理器的物理拖放。
