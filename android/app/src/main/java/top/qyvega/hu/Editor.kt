package top.qyvega.hu

import android.graphics.Rect
import android.os.LocaleList
import android.text.InputFilter
import android.text.InputType
import android.text.SpannableString
import android.text.Spanned
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.WindowInsets
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.*
import java.io.ByteArrayOutputStream
import java.util.Locale

// InputFilter sees typing, IME commits and pastes. Preserve composing spans and
// let Android apply the requested replacement range and cursor movement.
private val addressFilter = InputFilter { source, start, end, _, _, _ ->
    val input = source.subSequence(start,end).toString()
    val normalized = addressText(input)
    when {
        normalized == input -> null
        source is Spanned -> SpannableString(normalized).also {
            TextUtils.copySpansFrom(source,start,end,Any::class.java,it,0)
        }
        else -> normalized
    }
}

internal class Editor(a: MainActivity, private val original: Profile) : Design(a) {
    val existing = a.vault.profiles().any { it.id == original.id }
    private val cached = runCatching { a.vault.load(original) }.getOrElse { Login() }
    private var privateKey = cached.privateKey
    private var model = original
    private var password = cached.password
    private var passphrase = cached.passphrase
    private var expanded = original.usesSsh || original.wake.isNotEmpty() || original.fallback.isNotEmpty()
    private var custom = model.resolution.substringBefore('@').takeIf { 'x' in it } ?: "2560x1440"
    private var fields = mutableMapOf<String,EditText>()
    private var passwordChanged = false
    private var keyChanged = false
    private var focusKey: String? = null
    private var focusOffset = -1
    private var imeWasVisible = false
    private var compact = false
    private var small = false

    private fun group(): LinearLayout = column().apply {
        background = shaped(alpha(card,if (dark) 19 else 96),d(23))
        pad(if (small) 9 else 13,if (compact) 7 else 12)
    }

    private fun input(key: String, value: String, hint: String = key, secret: Boolean = false, number: Boolean = false): EditText {
        val address = key == "host" || key == "fallback" || key == "sshHost" || key == "wake"
        return field(t(hint),if (address) addressText(value) else value,secret,number).apply {
            fields[key] = this
            if (small) {
                textSize = 14f
                pad(10,9)
            }
            if (address) {
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI or
                    InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                imeHintLocales = LocaleList(Locale.ENGLISH)
                filters = filters + addressFilter
            }
            imeOptions = EditorInfo.IME_ACTION_NEXT or EditorInfo.IME_FLAG_NO_FULLSCREEN or
                EditorInfo.IME_FLAG_NO_EXTRACT_UI
            setOnEditorActionListener { _, action, _ ->
                if (action != EditorInfo.IME_ACTION_NEXT) return@setOnEditorActionListener false
                val next = fields.values.dropWhile { it !== this }.drop(1).firstOrNull { it.isShown }
                if (next != null) next.requestFocus()
                else a.getSystemService(InputMethodManager::class.java).hideSoftInputFromWindow(windowToken,0)
                true
            }
            setOnFocusChangeListener { _, focused ->
                if (focused) post { reveal(this) }
                else if (this === fields["host"]) splitAddress()
            }
            // Accept a whole paste immediately. Let typing and composing finish on blur or save.
            if (key == "host") addTextChangedListener(object : android.text.TextWatcher {
                private var whole = false
                override fun beforeTextChanged(s: CharSequence,start:Int,count:Int,after:Int) {
                    whole = start == 0 && count == s.length && after > 1
                }
                override fun onTextChanged(s: CharSequence,start:Int,before:Int,count:Int) = Unit
                override fun afterTextChanged(s: android.text.Editable) {
                    if (whole && BaseInputConnection.getComposingSpanStart(s) < 0) splitAddress()
                }
            })
        }
    }

    private fun splitAddress() {
        val field = fields["host"] ?: return
        val (host,port) = screenSharingAddress(field.text.toString()) ?: return
        field.text.replace(0,field.length(),host)
        if (port != null) fields["port"]?.setText(port.toString())
    }

    private fun reveal(field: EditText) {
        if (!field.hasFocus() || !field.isShown || !field.isAttachedToWindow) return
        field.requestRectangleOnScreen(Rect(0,-d(4),field.width,field.height+d(4)),true)
    }

    fun build(host: LinearLayout, title: View) {
        fields.clear()
        compact = a.compactLandscape
        small = a.layoutSize.small
        val split = a.splitForm
        val body = if (split) row().apply { gravity=Gravity.TOP } else column()
        val first = group()
        val second = group()
        val account = model.auth == "account"
        first.add(heading("设备地址"))
        val address = row()
        address.add(input("host",model.host,"IP 地址或主机名"),0,WRAP,1f)
        address.add(input("port",model.port.toString(),"端口",number=true),d(if (small) 69 else 86),WRAP,gap=8)
        first.add(address)
        first.add(input("label",model.label,"显示名称（可选）"),gap=9)
        first.add(heading("登录方式"),gap=14)
        first.add(segments(listOf(t("账户"),t("请求控制"),t("请求观看")),
            listOf("account","control","observe").indexOf(model.auth)) {
            val next = listOf("account","control","observe")[it]
            if (model.auth != next) {
                snapshot()
                model = model.copy(auth=next,user="",remember=false,ssh=false,sshFallback=false)
                password = ""
                passphrase = ""
                privateKey?.fill(0)
                privateKey = null
                a.home()
            }
        })
        first.add(input("user",model.user,if(account) "Mac 用户名" else "你的名字"),gap=11)
        if (account) {
            val pass = input("password",password,"Mac 登录密码",secret=true)
            pass.imeOptions = EditorInfo.IME_ACTION_GO or EditorInfo.IME_FLAG_NO_FULLSCREEN or
                EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
            pass.setOnEditorActionListener { _,action,_ ->
                if (action == EditorInfo.IME_ACTION_GO) { submit(true); true } else false
            }
            pass.addTextChangedListener(object : android.text.TextWatcher {
                override fun afterTextChanged(s: android.text.Editable?) { passwordChanged = true }
                override fun beforeTextChanged(s: CharSequence?,start:Int,count:Int,after:Int) = Unit
                override fun onTextChanged(s:CharSequence?,start:Int,before:Int,count:Int) = Unit
            })
            first.add(pass,gap=9)
            first.add(switch("记住密码和密钥",model.remember) { model=model.copy(remember=it) },gap=4)
            first.add(switch("仅观看",model.readOnly) { model=model.copy(readOnly=it) })
        } else first.add(hint(t("Mac 前的人同意后，可访问当前屏幕。")).apply { pad(7,8) })
        if (account) {
            second.add(heading("显示方式"))
            val modes = listOf("highperf","virtual","share")
            val settings = column()
            fun modeOptions() {
                settings.removeAllViews()
                val hp = model.mode=="highperf" && !model.ssh
                settings.add(hint(t(when {
                    model.mode=="share" -> "操作 Mac 显示器上的桌面。"
                    model.ssh -> "SSH 隧道使用标准模式，不传输声音。"
                    hp -> "随窗口调整分辨率，最高 60 帧，支持 Mac 声音。"
                    else -> "请求独立桌面，实际分辨率由 Mac 决定。"
                })).apply { pad(6,7) })
                if (hp) {
                    settings.add(heading("分辨率"),gap=5)
                    val labels = listOf("自动 Retina","更多空间","固定 4K","自定义尺寸")
                    val choices = listOf("window@auto","window","3840x2160@1","custom")
                    val chosen = choices.indexOf(model.resolution).takeIf { it >= 0 } ?: 3
                    settings.add(item("mac",t(labels[chosen]),fill=card) {
                        panel(t("分辨率")) {
                            labels.forEachIndexed { i, s ->
                                option(if (i==chosen) "check" else "mac",t(s)) {
                                    snapshot()
                                    model=model.copy(resolution=choices[i])
                                    a.home()
                                }
                            }
                        }
                    })
                    if (chosen==3) {
                        val xy = row()
                        xy.add(input("x",custom.substringBefore("x"),"宽度",number=true),0,WRAP,1f)
                        xy.add(text(" × "),WRAP)
                        xy.add(input("y",custom.substringAfter("x"),"高度",number=true),0,WRAP,1f)
                        settings.add(xy,gap=8)
                    }
                    settings.add(heading("视频格式"),gap=6)
                    val codecs = listOf("h264","auto","hevc")
                    val fallback = if (supportsStandardFallback) column().apply {
                        add(switch("高性能不可用时允许使用标准虚拟屏",model.allowStandardFallback) {
                            model=model.copy(allowStandardFallback=it)
                        })
                        add(hint(t("切换仅对本次连接生效。标准模式不传输 Mac 声音。")).apply { pad(6,2) })
                        show(model.codec!="hevc")
                    } else null
                    settings.add(segments(listOf("H.264",t("自动"),"HEVC"),codecs.indexOf(model.codec)) {
                        model=model.copy(codec=codecs[it])
                        fallback?.show(model.codec!="hevc")
                    })
                    if (fallback!=null) settings.add(fallback,gap=5)
                }
            }
            second.add(segments(listOf(t("高性能"),t("标准虚拟屏"),t("原屏")),modes.indexOf(model.mode)) {
                snapshot()
                model = model.copy(mode=modes[it])
                modeOptions()
            })
            second.add(settings,gap=4)
            modeOptions()
        }
        if (supportsStandardQuality) {
            val quality = column()
            fun updateQuality() {
                quality.removeAllViews()
                quality.add(item("mac",t("标准画质"),t(model.standardQuality.label),card) {
                    qualityPicker(model.standardQuality, live=false) {
                        model=model.copy(standardQuality=it)
                        updateQuality()
                    }
                })
            }
            updateQuality()
            second.add(quality,gap=10)
        }
        val extra = column()
        second.add(item("settings",t("网络与安全"),"SSH · IPv6 · Wake-on-LAN",card) {
            expanded = !expanded
            extra.show(expanded)
        },gap=12)
        second.add(extra,gap=6)
        if (account) {
            extra.add(heading("连接顺序"))
            val route=when { model.ssh -> 2; model.canFallbackToSsh -> 1; else -> 0 }
            extra.add(segments(listOf(t("直连"),t("直连优先"),t("仅 SSH")),route) {
                if (it!=route) {
                    snapshot()
                    model=model.copy(ssh=it==2,sshFallback=it==1)
                    a.home()
                }
            })
            if (model.canFallbackToSsh) {
                extra.add(hint(t("主地址和备用地址都无法接通时，才尝试 SSH。验证失败时停止。")).apply { pad(6,8) })
                extra.add(hint(t("SSH 隧道使用标准模式，不传输声音。")).apply { pad(6,2) })
            }
        }
        if (!model.ssh) {
            extra.add(heading("同一台 Mac 的备用地址"))
            val fallback = row()
            fallback.add(input("fallback",model.fallback,"域名、IPv4 或 IPv6"),0,WRAP,1f)
            fallback.add(input("fallbackPort",model.fallbackPort.toString(),"端口",number=true),d(83),gap=8)
            extra.add(fallback)
            if (!supportsStandardQuality) extra.add(switch("标准模式始终省流量",model.reduced) {
                model=model.copy(standardQuality=StandardQuality.saved(it,null))
            })
        }
        if (model.usesSsh) {
            extra.add(heading("使用 SSH 隧道"))
            extra.add(hint(t("连接 Mac 自带的远程登录。首次连接需核对 SSH 指纹。")).apply { pad(6,8) })
            val ssh = row()
            ssh.add(input("sshHost",model.sshHost,"SSH 地址（默认同上）"),0,WRAP,1f)
            ssh.add(input("sshPort",model.sshPort.toString(),"端口",number=true),d(77),gap=8)
            extra.add(ssh)
            extra.add(input("sshUser",model.sshUser,"SSH 用户（默认同上）"),gap=8)
            extra.add(item("lock",t(if(privateKey==null) "导入 SSH 私钥" else "移除 SSH 私钥"),fill=card) {
                if (privateKey != null) {
                    snapshot()
                    privateKey?.fill(0)
                    privateKey = null
                    passphrase = ""
                    a.home()
                } else importKey()
            },gap=8)
            if (privateKey!=null) extra.add(input("phrase",passphrase,"私钥口令（可选）",secret=true),gap=8)
        }
        extra.add(heading("网络唤醒"),gap=6)
        extra.add(input("wake",model.wake,"网卡 MAC 地址（可选）"))
        if (existing) extra.add(button(t("重置设备身份"),danger=true) {
            ask(t("重置设备身份"),t("请先确认设备没有被替换。下次连接会重新验证。"),t("重置")) {
                runCatching {
                    Relay.forget(a,original.host,original.port)
                    Tunnel.trust(a,original,null)
                }.onSuccess { a.notice(t("已重置")) }.onFailure { a.notice(t("操作失败")) }
            }
        },gap=10)
        extra.show(expanded)
        if (split) {
            body.add(first,0,WRAP,1f)
            body.add(second,0,WRAP,1f,15)
        } else {
            body.add(first)
            body.add(second,gap=12)
        }
        val form = scroll(body)
        host.add(form,MATCH,0,1f,if (compact) 4 else 12)
        val actions = row()
        actions.add(button(t("保存")) { submit(false) },0,WRAP,1f)
        actions.add(button(t("连接"),true) { submit(true) },0,WRAP,1.45f,10)
        host.add(actions,gap=if (compact) 6 else 13)
        // MainActivity applies IME insets to the root. Keep the focused control visible
        // when the remaining window is shorter than the fixed header and action row.
        val top = host.paddingTop
        host.setOnApplyWindowInsetsListener { _, insets ->
            val ime = insets.getInsets(WindowInsets.Type.ime()).bottom
            val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
            val visible = insets.isVisible(WindowInsets.Type.ime()) && ime > bars.bottom
            val room = a.windowManager.currentWindowMetrics.bounds.height() - bars.top - maxOf(bars.bottom,ime)
            val minimal = visible && (compact || room < d(266))
            title.show(!minimal)
            actions.show(!minimal)
            val vertical = if (minimal) 0 else top
            host.setPadding(host.paddingLeft,vertical,host.paddingRight,vertical)
            insets
        }
        form.addOnLayoutChangeListener { _, _, t, _, b, _, oldTop, _, oldBottom ->
            if (b - t != oldBottom - oldTop) form.post { (form.findFocus() as? EditText)?.let(::reveal) }
        }
        val previous = fields[focusKey]
        focusKey = null
        if (previous != null) previous.post {
            if (!previous.isShown || !previous.isAttachedToWindow || a.editor !== this) return@post
            previous.requestFocus()
            previous.setSelection(focusOffset.coerceIn(0,previous.length()))
            if (imeWasVisible) a.getSystemService(InputMethodManager::class.java)
                .showSoftInput(previous,InputMethodManager.SHOW_IMPLICIT)
        }
    }

    fun snapshot() {
        val focused = fields.entries.firstOrNull { it.value.hasFocus() }
        focusKey = focused?.key
        focusOffset = focused?.value?.selectionStart ?: -1
        imeWasVisible = focused?.value?.rootWindowInsets?.isVisible(WindowInsets.Type.ime()) == true
        fun v(key: String, old: String) = fields[key]?.text?.toString()?.trim() ?: old
        fun host(key: String, old: String) = fields[key]?.text?.toString()?.let(::hostText) ?: old
        fun port(key:String, old:Int) = v(key,old.toString()).toIntOrNull() ?: 0
        val address = host("host",model.host)
        model = model.copy(label=v("label",model.label),host=address,port=port("port",model.port),
            service=if (address == original.host) original.service else "",user=v("user",model.user),
            fallback=host("fallback",model.fallback),
            fallbackPort=port("fallbackPort",model.fallbackPort),
            wake=fields["wake"]?.text?.toString()?.let(::addressText) ?: model.wake,
            sshHost=host("sshHost",model.sshHost),
            sshPort=port("sshPort",model.sshPort),sshUser=v("sshUser",model.sshUser))
        fields["password"]?.let { password=it.text.toString() }
        fields["phrase"]?.let { passphrase=it.text.toString() }
        if (fields["x"]!=null) custom = v("x","") + "x" + v("y","")
    }

    private fun submit(connect: Boolean) {
        splitAddress()
        snapshot()
        val p = model
        val bad = when {
            !validHost(p.host) || p.port !in 1..65535 -> "请检查设备地址和端口"
            !p.ssh && p.fallback.isNotEmpty() && (!validHost(p.fallback) || p.fallbackPort !in 1..65535) -> "请检查备用地址和端口"
            p.usesSsh && (!validHost(p.tunnelHost) || p.sshPort !in 1..65535 || !validAccountField(p.tunnelUser)) -> "请检查 SSH 设置"
            p.wake.isNotEmpty() && runCatching { wakePacket(p.wake) }.isFailure -> "请检查网卡 MAC 地址"
            !validAccountField(p.user) || p.user.any { it.isISOControl() } -> "请输入名字，最多 63 个字节"
            p.auth=="account" && (connect || p.remember) && !validAccountField(password) -> "请输入密码，最多 63 个字节"
            original.binding()!=p.binding() && cached.password.isNotEmpty() && !passwordChanged && (connect || p.remember) -> "连接目标已更改，请重新输入密码"
            original.binding()!=p.binding() && p.usesSsh && privateKey!=null && !keyChanged -> "连接目标已更改，请重新导入私钥"
            else -> null
        }
        if (bad!=null) return a.notice(t(bad))
        var save = p
        if (p.resolution=="custom" || 'x' in p.resolution && p.resolution!="3840x2160@1") {
            val w = custom.substringBefore("x").toIntOrNull() ?: 0
            val h = custom.substringAfter("x").toIntOrNull() ?: 0
            if (w !in 800..7680 || h !in 480..4320 || w*h>8294400 || w%2!=0 || h%2!=0)
                return a.notice(t("请输入偶数尺寸，至少 800 × 480，总像素不超过 4K"))
            save=p.copy(resolution="${w}x${h}@1")
        }
        val login = Login(password, if(save.usesSsh) privateKey?.clone() else null, if(save.usesSsh) passphrase else "")
        a.getSystemService(InputMethodManager::class.java).hideSoftInputFromWindow(a.root.windowToken,0)
        if (connect) a.open(save,login)
        else {
            try { a.vault.save(save,login); a.exitEditor() }
            catch (_: Exception) { a.notice(t("无法保存设备")) }
            finally { login.erase() }
        }
    }

    private fun importKey() {
        a.pick(false) { uris ->
            val uri = uris.firstOrNull() ?: return@pick
            a.io.execute {
                val data = runCatching {
                    a.contentResolver.openInputStream(uri)!!.use { stream ->
                        val out = ByteArrayOutputStream()
                        val buf = ByteArray(4096)
                        while (true) {
                            val n = stream.read(buf)
                            if (n < 0) break
                            require(out.size()+n<=65536)
                            out.write(buf,0,n)
                        }
                        buf.fill(0)
                        out.toByteArray().also { require(it.size>40) }
                    }
                }.getOrNull()
                a.runOnUiThread {
                    if (a.editor !== this) data?.fill(0)
                    else if (data==null) a.notice(t("无法打开文件"))
                    else {
                        snapshot()
                        privateKey = data
                        keyChanged = true
                        a.home()
                    }
                }
            }
        }
    }

    fun dispose() {
        if (fields.values.any { it.hasFocus() }) a.getSystemService(InputMethodManager::class.java)
            .hideSoftInputFromWindow(a.root.windowToken,0)
        cached.erase()
        privateKey?.fill(0)
        fields.clear()
        password = ""
        passphrase = ""
    }
}
