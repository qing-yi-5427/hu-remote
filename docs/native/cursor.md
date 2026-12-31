# 高性能画面的光标归属与重复指针检测

## 生效范围

v0.3.5 的 `vendor/viewer/ard/ard-patch.js` 仅在 Windows 查看器、已显示的虚拟屏、服务器承诺省略系统光标且能读解码画面时启用 `CursorOverlay`。Android 共享捕获选择与可见性规则，保持不采样。没有固定的箭头模板。检测器从旧热点上消失的高对比形状中学习轮廓，在另一个热点确认。它只控制本地指针的显示，不覆盖或修复视频。

| 已显示的画面 | 本地指针 | 指针位置 |
| --- | --- | --- |
| 普通桌面或物理显示 | 尊重服务器显隐、系统指针和自定义位图 | 可使用 ARD 1100 |
| HP 虚拟屏，捕获含指针 | 隐藏 | 以视频为准 |
| HP 虚拟屏，捕获省略指针 | 服务器允许且未检出重复图形时显示 | 跟随本地输入，忽略迟到的 1100 |

## 原生接口

- `hp_cursor::CursorPolicy` 在 `video/driver.rs` 中读取用户最终只读选择。等待授权期间临时观察不会把交互会话协商为只读。新一代捕获沿用本次请求的快照，忙碌期间连续修改会合并到实际呈现后的下一次协商。显示器元数据本身不会启动切换。
- `SessionControl::cursor_capture()` 只返回已确认可见的 `Capture`。硬件解码器配置完成时旧画面仍可能可见。只在新代真正呈现时重置采样器。服务器隐藏指针时，局部自定义指针及系统箭头都需隐藏。新形状仍应保留供恢复使用。
- Windows 适配 `Readback::sample(x,y)` 和 `Readback::luma(out)`。前者接收 64 × 64 区域左上角的解码像素坐标，后者非阻塞取回 4,096 字节亮度，不得采集系统桌面或本地指针层。调用 `moved(x,y,dragging,now_ms)` 只记录输入，随后由解码线程根据 `deadline()` 唤醒并调用 `poll(now_ms,(width,height),readable,reader)`。即使没有新帧也要处理定时器。连接、控制、显示、几何及服务器显隐任一条件不满足时传入 false。平台仅在 `Capture::overlay_enabled()` 为真时驱动该检测器。
- `poll` 在显隐变化时返回 true。结合 `Capture::hide_local(server_visible,overlay.hidden())` 决定是否显示。断开、换代和销毁表面时调用 `reset()`。不复用上代采样。
- 移动停止 115 毫秒后发起复制，16 毫秒后尝试读取，忙碌时 12 毫秒后重试一次，300 毫秒后放弃。移动中已有复制会完成，但迟到数据不能作用于新位置。连续拖拽保留显隐状态，静止时仍复查。超时、无效长度或失去读取能力会恢复本地显示。图片缓存仅保存在内存中。

## 回归与边界

```powershell
node --test vendor/viewer/ard/tests/test.cursor-overlay.js vendor/viewer/ard/tests/test.hp-native-hevc.js vendor/viewer/ard/tests/test.virtual-gate.js
cargo test --locked -p ard-core hp_cursor::tests::
cargo test --locked -p ard-core cursor_changes_only_after
node qa/native/hp_cursor/compare.mjs
```

旧版关联测试通过 95 项，Rust 核心通过 7 项，呈现代交接通过 1 项。差分脚本调用原版 ARD 补丁、CursorOverlay 和 NativeHevc 的 GPU 控制消息，使用内存 WebSocket、合成亮度图和虚拟时钟。480 种策略组合、10 个场景、1,964 个定时输入、271 次复制、272 次读取及 18 次显隐变化逐项一致。复现了光标离开后又返回原位置时漏取旧读回的差异，修复后会按约定完成读回并丢弃旧结果。

上述结果无法证明实际 Windows GPU 映射延迟、跨分区 NVDEC 数据、Mac 应用绘制指针、Android 呈现或不同 DPI 下的热点对齐。实机项目需独立验收。原测试与 MPL-2.0 许可保留。回滚时先还原上层平台和差分，再逆序还原 `b455eb4`、`09d7481`。

## Windows 合成

控制模式沿用系统指针。收到 ARD 位图，或触控板和相对鼠标需要在独立位置显示指针时，原生渲染器把带热点的透明位图放在视频上方。直通像素按客户端物理坐标缩放并转换为预乘 BGRA。每个视频裁剪区内只挂一个附加视觉对象，光标共用一张小交换链和同一矩阵，移动不触发视频重绘。相对指针通过系统资源在内存 DIB 中生成形状，不读取桌面。单色反相 I 形指针通过白色笔画和黑色外缘保持可见，无法逐像素反相显示在独立 DComp 层后方的解码内容。

```powershell
cargo test --locked -p ard-desktop --no-default-features --features qa --bin hu-remote viewer::cursor::
cargo test --locked -p macdesk-studio --no-default-features --lib pointer
python -X utf8 -B qa/native/pointer.py
```

实际设备 D3D11 测试由独立桌面启动器创建窗口。验证一次原始位图提交、重复位置不提交、四个裁剪区域共用图像、128 次位置更新不增加位图和视频的 Present 次数、隐藏和更换图像、窗口拆除。12 个系统形状、半透明和反相描边另作单元检查。没有采集系统屏幕，未验证物理显示器的光学结果。
