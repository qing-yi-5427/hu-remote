package top.qyvega.hu

import android.app.ApplicationExitInfo
import android.app.ActivityManager
import android.content.ClipData
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.URL
import java.security.MessageDigest
import javax.net.ssl.HttpsURLConnection

// Failure reports carry a local milestone, never a peer-supplied error or profile.
internal enum class SessionStage {
    CONNECT, SSH, IDENTITY, LOGIN, APPROVAL, VIRTUAL_DISPLAY, FIRST_PICTURE,
    DECODER, MEDIA, STREAMING, RECONNECT, BACKGROUND_TIMEOUT
}

internal class Support(a: MainActivity) : Design(a) {
    private val repo = "qing-yi-5427/hu-remote"
    private val pending get() = File(a.cacheDir,"updates/hu.apk")
    private val state = a.getSharedPreferences("diagnostics",0)
    var crashed = false
    private var lastExit = 0
    private var stats = JSONObject()
    fun install() {
        val last = runCatching {
            a.getSystemService(ActivityManager::class.java).getHistoricalProcessExitReasons(a.packageName,0,12)
                .firstOrNull { it.processName==a.applicationInfo.processName }
        }.getOrNull()
        if (last!=null && last.timestamp > state.getLong("ack",0) &&
            last.reason in listOf(ApplicationExitInfo.REASON_CRASH, ApplicationExitInfo.REASON_CRASH_NATIVE,
                ApplicationExitInfo.REASON_ANR)) {
            crashed=true
            lastExit=last.reason
        }
        for (dir in listOf("clipboard","updates","reports")) {
            File(a.cacheDir,dir).listFiles()?.filter { it.isFile && System.currentTimeMillis()-it.lastModified()>86400000L }
                ?.forEach { it.delete() }
        }
    }
    private var failure: JSONObject? = null

    fun clearStats() {
        stats = JSONObject()
        failure = null
    }

    fun recordFailure(stage: SessionStage, firstPictureMs: Long?) {
        failure = JSONObject().put("stage", stage.name.lowercase()).put("firstPictureMs",firstPictureMs)
    }

    fun saveStats(json: JSONObject): SessionStats {
        val sample = SessionStats(json::opt)
        stats = JSONObject(sample.report)
        return sample
    }
    internal fun report() = JSONObject().put("app", BuildConfig.VERSION_NAME)
        .put("android",Build.VERSION.SDK_INT).apply { viewerDiagnostics(this) }
        .put("abi",Build.SUPPORTED_ABIS.firstOrNull()).put("lastExit", lastExit).put("video",stats).put("failure",failure)
        .put("id",java.util.UUID.randomUUID().toString()).toString(2)

    fun feedback() {
        val payload = report()
        state.edit().putLong("ack",System.currentTimeMillis()).apply()
        crashed = false
        panel(t("诊断与反馈"),526) {
            body.add(hint(t("报告只含版本和会话统计。检查内容后可保存或选择分享对象。")))
            body.add(text(payload,13).apply { pad(9); setTextIsSelectable(true) })
            val notes = field(t("描述问题（可选）")).apply { isSingleLine=false; minLines=2 }
            body.add(notes)
            fun export(share: Boolean) {
                val data = payload + "\n" + notes.text.toString().take(5000)
                runCatching {
                    if (share) {
                        val file = File(a.cacheDir,"reports/hu-report.txt")
                        file.parentFile!!.mkdirs()
                        file.writeText(data)
                        val uri = FileProvider.getUriForFile(a,a.packageName+".share",file)
                        val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_STREAM,uri)
                            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                        a.startActivity(Intent.createChooser(send,t("诊断与反馈")))
                    } else {
                        Download(a,"hu-report-${System.currentTimeMillis()}.txt","text/plain").use {
                            it.output.write(data.toByteArray()); it.commit()
                        }
                        a.notice(t("已保存至下载文件夹"))
                    }
                }.onFailure { a.notice(t("操作失败")) }
            }
            body.add(button(t("打开 GitHub 反馈页")) {
                val draft=issueUri(payload,notes.text.toString().trim())
                if (draft.toString().length>7500) {
                    a.notice(t("内容过长，请缩短描述或保存报告。"))
                    return@button
                }
                ask(t("打开 GitHub 反馈页"),
                    t("将把描述和诊断报告带到 GitHub。提交后内容公开，并获得问题编号。请先移除隐私信息。"),
                    t("继续")) {
                    runCatching { a.startActivity(Intent(Intent.ACTION_VIEW,draft)) }
                        .onFailure { a.notice(t("操作失败")) }
                }
            },gap=10)
            actions.add(button(t("保存")) { export(false) },0,WRAP,1f)
            done(t("分享报告")) { export(true) }
        }
    }

    internal fun issueUri(payload:String, note:String):Uri {
        val id=JSONObject(payload).getString("id").take(8)
        return Uri.parse("https://github.com/$repo/issues/new").buildUpon()
            .appendQueryParameter("title","[Android ${BuildConfig.VERSION_NAME}] $id")
            .appendQueryParameter("body",listOf(note,"```json\n$payload\n```").joinToString("\n\n"))
            .build()
    }

    fun licenses() {
        panel(t("开源许可"),590) {
            val docs=a.assets.open("notices.txt").bufferedReader().use { it.readText() }.split('\u000C')
            body.add(text(docs.first().trim(),13).apply { setTextIsSelectable(true); pad(6,8) })
            for (doc in docs.drop(1)) {
                val name=doc.trimStart().substringBefore('\n').trim()
                if (name.isEmpty()) continue
                body.add(item("file",name) {
                    panel(name,680) {
                        body.add(text(doc.trimStart().substringAfter('\n').trim(),13).apply {
                            setTextIsSelectable(true); pad(6,8)
                        })
                    }
                })
            }
            body.add(button(t("查看源代码")) {
                runCatching { a.startActivity(Intent(Intent.ACTION_VIEW,Uri.parse("https://github.com/$repo"))) }
            })
        }
    }

    private fun fetch(address: String, limit: Long, consume: (ByteArray,Int) -> Unit) {
        var url = URL(address)
        repeat(4) {
            require(url.protocol=="https" && url.host in listOf("api.github.com","github.com","release-assets.githubusercontent.com","objects.githubusercontent.com"))
            val conn=url.openConnection() as HttpsURLConnection
            try {
                conn.instanceFollowRedirects=false
                conn.connectTimeout=10000
                conn.readTimeout=20000
                conn.setRequestProperty("User-Agent","Hu-Android/"+BuildConfig.VERSION_NAME)
                if (conn.responseCode in 300..399) {
                    url=URL(url,conn.getHeaderField("Location"))
                    return@repeat
                }
                check(conn.responseCode==200 && conn.contentLengthLong<=limit)
                conn.inputStream.use { input ->
                    val buf=ByteArray(32768)
                    var total=0L
                    while (true) {
                        val n=input.read(buf)
                        if (n<0) break
                        total+=n
                        require(total<=limit)
                        consume(buf,n)
                    }
                }
                return
            } finally { conn.disconnect() }
        }
        error("redirect")
    }

    private var busy=false
    private fun previewInfo() {
        val installed = a.packageManager.getPackageInfo(a.packageName,0).lastUpdateTime
        val whenInstalled = java.text.DateFormat.getDateTimeInstance().format(java.util.Date(installed))
        val message = t("预览版与正式版分别保存设备和设置。更新时请直接安装同一来源、签名相同的原生预览版 APK。请勿先卸载，否则会清空预览版数据。") +
            "\n\n${t("上次安装")}  $whenInstalled\n${a.packageName}"
        ask("${t("原生预览版")}  ${BuildConfig.VERSION_NAME}",message,t("应用信息")) {
            runCatching { a.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS,Uri.parse("package:"+a.packageName))) }
                .onFailure { a.notice(t("系统不支持此操作")) }
        }
    }

    fun checkUpdate() {
        // Native previews are installed side by side. Published preview APKs have another package ID.
        if (BuildConfig.NATIVE_PREVIEW) return previewInfo()
        if (busy) return
        if (pending.isFile && verified(pending)) return installUpdate()
        busy=true
        a.notice(t("正在检查更新"))
        a.io.execute {
            runCatching {
                val out=java.io.ByteArrayOutputStream()
                fetch("https://api.github.com/repos/$repo/releases?per_page=50",4L*1024*1024) { b,n -> out.write(b,0,n) }
                val releases=JSONArray(out.toString("UTF-8"))
                for (i in 0 until releases.length()) {
                    val r=releases.getJSONObject(i)
                    if (r.optBoolean("draft") || r.optBoolean("prerelease")) continue
                    val assets=r.getJSONArray("assets")
                    for (j in 0 until assets.length()) {
                        val item=assets.getJSONObject(j)
                        val code=UpdateVersion.artifact(item.optString("name"), BuildConfig.BUILD_TYPE) ?: continue
                        if (code<=BuildConfig.VERSION_CODE) continue
                        val link=item.getString("browser_download_url")
                        val hash=item.getString("digest").removePrefix("sha256:")
                        require(link.startsWith("https://github.com/$repo/releases/download/") && hash.matches(Regex("[0-9a-f]{64}")))
                        a.runOnUiThread {
                            if (a.foreground && a.session==null) ask(t("发现新版本"),item.getString("name"),t("下载更新")) { download(link,hash,code) }
                        }
                        return@runCatching
                    }
                }
                a.runOnUiThread { a.notice(t("没有可用的 Android 更新")) }
            }.onFailure { a.runOnUiThread { a.notice(t("检查更新失败")) } }
            a.runOnUiThread { busy=false }
        }
    }

    private fun download(url: String, hash: String, code: Int) {
        if (busy) return
        busy=true
        a.io.execute {
            val file=pending
            runCatching {
                file.parentFile!!.mkdirs()
                val digest=MessageDigest.getInstance("SHA-256")
                file.outputStream().use { s ->
                    fetch(url,128L*1024*1024) { b,n -> digest.update(b,0,n); s.write(b,0,n) }
                }
                check(digest.digest().joinToString("") { "%02x".format(it) }==hash && verified(file,code))
                a.runOnUiThread { if (a.foreground && a.session==null) installUpdate() }
            }.onFailure { file.delete(); a.runOnUiThread { a.notice(t("下载或签名校验失败")) } }
            a.runOnUiThread { busy=false }
        }
    }

    private fun verified(apk: File, expectedCode: Int?=null): Boolean = runCatching {
        val pm = a.packageManager
        val current = pm.getPackageInfo(a.packageName,PackageManager.GET_SIGNING_CERTIFICATES)
        val next = pm.getPackageArchiveInfo(apk.path,PackageManager.GET_SIGNING_CERTIFICATES) ?: return false
        val signers = current.signingInfo!!.apkContentsSigners
        next.packageName==a.packageName && next.longVersionCode>current.longVersionCode &&
            (expectedCode==null || next.longVersionCode==expectedCode.toLong()) &&
            UpdateVersion.code(next.versionName.orEmpty())?.toLong()==next.longVersionCode &&
            signers.isNotEmpty() && signers.toSet()==next.signingInfo!!.apkContentsSigners.toSet()
    }.getOrDefault(false)

    private fun installUpdate() {
        runCatching {
            if (!a.packageManager.canRequestPackageInstalls()) {
                a.startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,Uri.parse("package:"+a.packageName)))
                return
            }
            val uri=FileProvider.getUriForFile(a,a.packageName+".share",pending)
            a.startActivity(Intent(Intent.ACTION_VIEW).setDataAndType(uri,"application/vnd.android.package-archive")
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION))
        }.onFailure { a.notice(t("操作失败")) }
    }
}
