# 互 · 展示站

双击 `dist/index.html` 可离线打开「互」0.2.2 的展示站，`dist/` 下的品牌图标、截图与许可文件需一起保留。打包时把正式文件放入 `dist/downloads/`，原文件名为 `PerchDesk-win-x64.zip` 和 `PerchDesk-source.zip`。通过 HTTP 下载时，页面建议文件名为 `互-Windows-x64.zip` 和 `互-源码.zip`。Edge 从 `file://` 打开网站时使用磁盘上的原文件名。

## 构建与检查

使用 Node.js 22.12+ 或 24。网站独立于 Rust 工程。

```powershell
npm ci
npm run build
npm test
```

`npm test` 以无头 Microsoft Edge 打开 `file://` 成品，检查桌面和 320、390 像素移动布局、键盘和触控、减少动态效果、锚点、帧图、原尺寸截图预览和下载路径。也可执行 `npm run dev`，从终端打印的回环地址查看开发版本。

若 `dist/downloads/` 已有发布包，更新网页时执行 `npm run build -- --no-emptyOutDir` 保留它们。

## 来源

React Bits 的 [FadeContent](https://github.com/DavidHDev/react-bits/blob/4731fcb3ae0d5bf760ff989c5dd12b7fc4520241/src/content/Animations/FadeContent/FadeContent.jsx) 和 [SpotlightCard](https://github.com/DavidHDev/react-bits/tree/4731fcb3ae0d5bf760ff989c5dd12b7fc4520241/src/content/Components/SpotlightCard) 来自同一个固定提交。原始实现位于 `src/vendor/react-bits/`，许可和出处位于 `public/licenses/` 和 `public/credits.txt`，构建时一起复制。

网站使用浅蓝色 D 品牌图标。首页、原屏与虚拟屏截图来自 `qa/results/brand-0.2.1/` 的 `home-150-percent.png`、`original-screen-fluent-150-percent.png` 与 `studio-settings.png`，保留实测时的界面和图标。性能数据来自 0.2.0，帧图使用 `qa/results/hp-4k-office-release-180s.json` 中的 180 个完整秒桶。
