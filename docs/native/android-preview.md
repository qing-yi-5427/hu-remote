# 互 · Android 原生开发预览

这个目录供本机验证。候选编号、源码提交、APK 与库文件摘要见 `manifest.json`。应用沿用原项目版本号，使用独立包名 `top.qyvega.hu.nativeqa.preview` 和本地开发签名，关闭调试。此包未发布，尚未通过真机与性能验收。

## 安装前检查

支持 Android 11 及以上，包含 arm64-v8a、armeabi-v7a、x86_64。安装文件为 `Hu-Remote-native.apk`。请把 `hu-android-aac-source.zip` 和其余校验文件一并保留。

从交付记录取得 `SHA256SUMS` 的 SHA-256，在此目录运行下列命令。先核对第一条命令的输出，再执行本地脚本。完整校验需要 Python 3.11 或更高版本、JDK、Android SDK Build Tools 及指向 SDK 的 `ANDROID_HOME` 或 `ANDROID_SDK_ROOT`。

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath ./SHA256SUMS
python -B ./verify/check_delivery.py --expected $trustedDigest
```

`$trustedDigest` 使用从交付记录取得的 64 位十六进制摘要。只想核对文件、源码和 APK 内容时，可以给第二条命令加 `--archives-only`。该选项跳过 SDK 的签名及清单复核。校验脚本不联网、不安装程序、不访问设备或签名密钥。

## 启动和回滚

核对成功后，在目标设备的系统安装器中打开 APK，启动“互”。首次使用时添加 Mac。Mac 端仍使用系统屏幕共享，无需安装附加服务。正式版和预览版的数据相互隔离，本包不会读取正式版保存的账户。需要输入登录密码的操作仍需确认 Mac 焦点并完成本机验证。

编辑 Mac 时，直连“高性能”模式下可以打开“连接时静音”。会话中点“恢复声音”即可播放，自动重连会保留本次选择。若显示声音中断，也可点“恢复声音”重试。标准虚拟屏和 SSH 隧道不传输 Mac 声音。

升级前请保留原包和校验文件。`manifest.json` 中的 `checks.previousApkSha256` 标明在专用模拟器上验证过的升级起点。该包与新包的签名、包名和版本码相同。请先核对来源和摘要。跨版本码升级后，系统可能拒绝覆盖安装较旧的版本。若需要随时返回原有版本，请先查看本批交付记录是否已验证回退。

只有在记录明确确认回退通过时，才建议覆盖安装对应的回退包。专用模拟器可使用 `adb -s <序列号> install -r <已核对的回退包>`。若系统拒绝安装，请保留原有数据，勿清除应用或卸载正式版。回退不能撤销远端操作。

## 许可与可替换解码器

APK 中的 `assets/notices.txt` 随包提供第三方许可。授权为 LGPL 2.1 或更高版本的独立动态库 `libhuaac.so` 包含 FFmpeg 9.0 和 AAC-ELD、HEVC 解码适配器。可以修改、更换该库，也可以为调试修改而逆向分析。对应完整源码、上游归档、适配器、许可证、构建及替换步骤见同目录源码包的 `AAC-NOTICE.txt`。修改后的库请用另行签名的测试包验证。应用运行时不锁定库摘要。
