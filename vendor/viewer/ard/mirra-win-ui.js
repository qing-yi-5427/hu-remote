import { language, t } from '../locale/studio.js';
import { sendClipboardImage, receiveClipboardImage, uploadFile, downloadFile } from './mirra-transfer.js';
import { save, downloadResult } from './windows-save.js';
import { controls, parseShortcut } from './desk-controls.js';

const zh = navigator.language.startsWith('zh');
const toggleFullscreen = () => window.ipc?.postMessage("fullscreen");

function make(tag, content, attrs = {}) {
    const element = document.createElement(tag);
    if (content) element.textContent = content;
    for (const [key, value] of Object.entries(attrs)) element.setAttribute(key, value);
    return element;
}

async function clipboardPng(blob) {
    if (blob.type === 'image/png') return blob;
    const image = await createImageBitmap(blob);
    try {
        if (image.width * image.height > 16_777_216) throw new Error(t('图片太大，不能复制；可另存原图。'));
        const canvas = document.createElement('canvas');
        canvas.width = image.width;
        canvas.height = image.height;
        canvas.getContext('2d').drawImage(image, 0, 0);
        return await new Promise((resolve, reject) => canvas.toBlob(value => value ? resolve(value) : reject(new Error(t('操作失败。'))), 'image/png'));
    } finally { image.close(); }
}

export function installWindowsUi(UI, observe, studioText) {
    if (!window.chrome?.webview) return;
    window.huDownloadResult = downloadResult;
    const inputs = controls(UI);
    window.addEventListener('keydown', e => {
        if (e.key === 'F11') {
            e.preventDefault();
            e.stopImmediatePropagation();
            if (!e.repeat) toggleFullscreen();
        }
    }, true);

    const dialog = make('dialog', '', { id: 'mirraWinPanel', 'aria-labelledby': 'mirraWinPanelLabel' });
    const heading = make('h2', '', { id: 'mirraWinPanelLabel' });
    const body = make('div');
    const status = make('p', '', { role: 'status' });
    const footer = make('div', '', { class: 'mirraWinButtons' });
    const close = make('button', t('关闭'), { type: 'button' });
    let controller;
    let cleanup;
    function clearPanel() {
        controller?.abort();
        controller = undefined;
        cleanup?.();
        cleanup = undefined;
        body.replaceChildren();
    }
    function finish() { clearPanel(); dialog.close(); }
    close.addEventListener('click', finish);
    dialog.addEventListener('cancel', e => { e.preventDefault(); finish(); });
    dialog.addEventListener('close', () => {
        if (dialog.open) return;
        clearPanel();
        document.getElementById('noVNC_container').querySelector('canvas')?.focus();
    });
    window.addEventListener('pagehide', clearPanel);
    window.addEventListener('perchdesk-text-session', () => { if (cleanup) finish(); });
    footer.append(close);
    dialog.append(heading, body, status, footer);
    document.body.append(dialog);

    function button(text, handler) {
        const el = make('button', text, { type: 'button' });
        el.addEventListener('click', handler);
        return el;
    }
    function open(title, children, onClose) {
        if (dialog.open) finish();
        cleanup = onClose;
        heading.textContent = title;
        body.replaceChildren(...children);
        status.textContent = '';
        close.textContent = t('关闭');
        dialog.showModal();
    }
    async function run(action, success, source) {
        if (controller) return;
        const signal = new AbortController();
        controller = signal;
        let started = performance.now(), last = 0;
        const progress = (done, total, name = '') => {
            if (controller !== signal) return;
            const now = performance.now();
            if (done === 0) started = now;
            else if (done !== total && now - last < 100) return;
            last = now;
            const rate = 1000 * done / Math.max(1, now - started);
            const eta = rate ? Math.ceil((total - done) / rate) : 0;
            status.textContent = name + ' · ' + Math.floor(100 * done / Math.max(total,1)) + '% · ' +
                (done/1048576).toFixed(1) + ' / ' + (total/1048576).toFixed(1) + ' MiB · ' +
                (done === total ? t('等待 Mac 确认…') : (rate/1048576).toFixed(1) + ' MiB/s · ' + eta + ' s');
        };
        if (source) source.disabled = true;
        close.textContent = t('取消');
        status.textContent = t('正在等待 Mac…');
        try {
            const result = await action({ onProgress: progress, signal: signal.signal });
            if (controller === signal) { status.textContent = ''; await success(result); }
        } catch (e) {
            if (controller === signal) status.textContent = e?.message || t('操作失败。');
        } finally {
            if (controller === signal) {
                controller = undefined;
                if (source) source.disabled = source.dataset.pending === "true";
                close.textContent = t('关闭');
            }
        }
    }
    function current() {
        if (!UI.connected || !UI.rfb?._rfbAppleARD || !UI.rfb._ardEncryptionEnabled) throw new Error(t('此功能需要已登录原生 Mac 屏幕共享。'));
        return UI.rfb;
    }
    function label(text, field) {
        const row = make('label', text);
        if (field.type === 'checkbox') {
            row.classList.add('mirraCheck');
            row.prepend(field);
        } else row.append(field);
        return row;
    }
    function finderSelection(rfb, signal) {
        return new Promise((resolve, reject) => {
            function clear() { clearTimeout(timer); delete rfb._mirraFinderSelection; signal.removeEventListener('abort', cancel); }
            function cancel() { clear(); reject(new DOMException('Canceled', 'AbortError')); }
            const timer = setTimeout(() => {
                clear();
                reject(new Error(t('没有收到 Finder 的文件路径。请先在 Mac 的 Finder 中选中文件。')));
            }, 3000);
            rfb._mirraFinderSelection = text => {
                const paths = [...new Set(text.split(/\r?\n/).filter(Boolean))];
                if (!paths.length || paths.length > 16 || paths.some(path => !path.startsWith('/') || path.length > 2048 || /[\x00-\x1f]/u.test(path))) return false;
                clear();
                resolve(paths);
                return true;
            };
            signal.addEventListener('abort', cancel, { once: true });
            rfb.sendKey(0xffe9, 'AltLeft', true);
            rfb.sendKey(0xffeb, 'MetaLeft', true);
            rfb.sendKey(99, 'KeyC');
            rfb.sendKey(0xffeb, 'MetaLeft', false);
            rfb.sendKey(0xffe9, 'AltLeft', false);
        });
    }
    function upload(dropped = null) {
        const file = make('input', '', { type: 'file', multiple: '' });
        const path = make('input', '', { type: 'text', placeholder: '/Users/name/Downloads', maxlength: '2048' });
        const user = UI.rfb?._rfbCredentials?.username;
        if (user && /^[\p{L}\p{N}._-]+$/u.test(user) && !['.','..'].includes(user)) path.value = '/Users/'+user+'/Downloads';
        const destinations = make('div', '', { class: 'mirraWinButtons' });
        if(path.value) for(const [caption,folder] of [[t('下载'),'Downloads'],[t('桌面'),'Desktop'],[t('文稿'),'Documents']]){
            destinations.append(button(caption,()=>{path.value='/Users/'+user+'/'+folder;}));
        }
        const start = button(t('发送'), () => run(async settings => {
            const files = dropped || Array.from(file.files || []);
            if (!files.length) throw new Error(t('请先选择一个文件。'));
            const folder = path.value.trim(), session = current(), complete = [];
            for (const [index,selected] of files.entries()) {
                if (settings.signal.aborted || session !== current()) throw new Error(t('连接已关闭。'));
                const prefix = (index+1)+'/'+files.length+' · '+selected.name;
                const onProgress = (done,total) => settings.onProgress(done,total,prefix);
                onProgress(0,selected.size);
                try {
                    complete.push(await uploadFile(session,selected,folder,{...settings,onProgress}));
                } catch (err) {
                    throw new Error((complete.length ? t('已保存到 Mac：') + complete.join('、')+' · ' : '')+
                        prefix+' · '+err.message);
                }
            }
            return complete.join('、');
        }, result => { status.textContent = t('已保存到 Mac：') + result; }, start));
        open(t('发送文件到 Mac'), [make('p',t('可多选并依次发送，每个文件最多 128 MiB。')),
            dropped ? make('p',dropped.map(f=>f.name).join('、')) : label(t('Windows 文件'), file),
            destinations,label(t('Mac 目标文件夹（完整路径）'), path), start]);
    }
    const surface = document.getElementById('noVNC_container');
    for(const name of ['dragover','drop']) surface.addEventListener(name,e=>{
        if(!e.dataTransfer.types.includes('Files'))return;
        e.preventDefault();
        if(name==='drop' && !observe && UI.connected && !UI.rfb.viewOnly && e.dataTransfer.files.length){
            upload(Array.from(e.dataTransfer.files));
        }
    });
    function download() {
        const path = make('input', '', { type: 'text', placeholder: '/Users/name/Documents/example.pdf', maxlength: '2048' });
        const pending = make('div');
        let lifetime;
        function discard() {
            lifetime?.abort();
            lifetime = undefined;
            pending.replaceChildren();
            delete start.dataset.pending;
            path.disabled = finder.disabled = start.disabled = false;
            status.textContent = '';
        }
        const start = button(t('接收'), () => run(settings => {
            if (lifetime) return;
            const selected = path.value.trim();
            return downloadFile(current(),selected,{...settings,onProgress:(n,total)=>settings.onProgress(n,total,selected.split('/').at(-1))});
        }, ({blob,name}) => {
            lifetime = new AbortController();
            start.dataset.pending = 'true';
            const { signal } = lifetime;
            const action = button(t('另存到 Windows…'), async () => {
                action.disabled = true;
                status.textContent = t('正在保存到 Windows…');
                const outcome = await save(blob, name, signal);
                if (signal.aborted) return;
                if (outcome === 'saved') {
                    discard();
                    status.textContent = t('已保存到 Windows。');
                    path.focus();
                    return;
                }
                action.disabled = false;
                status.textContent = outcome === 'cancelled' ? t('已取消保存，仍可重新选择位置。') :
                    outcome === 'unknown' ? t('未收到保存结果，请检查文件后再试。') : t('保存失败，请重新选择位置。');
                action.focus();
            });
            pending.replaceChildren(make('strong',name+' · '+Math.ceil(blob.size/1024)+' KiB'),make('br'),
                action, button(t('清除接收结果'),discard));
            path.disabled = finder.disabled = true;
            results.replaceChildren();
            action.focus();
            status.textContent = t('已接收。请选择保存位置。');
        }, start));
        const results = make('div', '', { class: 'mirraWinButtons' });
        const finder = button(t('读取 Finder 中选中的文件'), () => run(
            settings => finderSelection(current(), settings.signal),
            paths => {
                results.replaceChildren();
                if (paths.length === 1) {
                    path.value = paths[0];
                    start.focus();
                    status.textContent = t('已填入所选路径，请点击接收。');
                    return;
                }
                for (const selected of paths) {
                    const choose = button(selected, () => { path.value = selected; path.focus(); });
                    choose.title = selected;
                    results.append(choose);
                }
                status.textContent = t('选择要接收的路径，再点击接收。');
            }, finder));
        open(t('从 Mac 接收文件'), [make('p',t('单个文件最多 128 MiB。关闭面板将清除未保存的结果。')),finder, results, label(t('Mac 文件（完整路径）'), path), start,pending],discard);
    }
    function image() {
        const file = make('input', '', { type: 'file', accept: 'image/png,image/jpeg' });
        const send = button(t('选择图片发送'), () => run(async () => {
            if (!file.files?.length) throw new Error(t('请先选择 PNG 或 JPEG 图片。'));
            await sendClipboardImage(current(), file.files[0]);
        }, () => { status.textContent = t('已发送到 Mac 剪贴板。'); }, send));
        const clipboard = button(t('发送 Windows 剪贴板图片'), () => run(async () => {
            const items = await navigator.clipboard.read();
            for (const item of items) {
                const type = item.types.find(x => x === 'image/png' || x === 'image/jpeg');
                if (type) { await sendClipboardImage(current(), await item.getType(type)); return; }
            }
            throw new Error(t('Windows 剪贴板中没有 PNG 或 JPEG 图片。'));
        }, () => { status.textContent = t('已发送到 Mac 剪贴板。'); }, clipboard));
        const get = button(t('读取 Mac 剪贴板图片'), () => run(() => receiveClipboardImage(current()), blob => {
            const suffix = ({ 'image/png': 'png', 'image/jpeg': 'jpg', 'image/tiff': 'tiff' })[blob.type] || 'img';
            const group = make('div', '', { class: 'mirraWinButtons' });
            group.append(button(t('另存图片…'), () => save(blob, `Mac-Clipboard.${suffix}`)));
            group.append(button(t('复制到 Windows'), async () => {
                try {
                    await navigator.clipboard.write([new ClipboardItem({ 'image/png': clipboardPng(blob) })]);
                    status.textContent = t('已复制到 Windows 剪贴板。');
                } catch { status.textContent = t('无法复制这个图片格式，可以另存。'); }
            }));
            body.querySelector('.mirraWinImageResult')?.remove();
            group.classList.add('mirraWinImageResult');
            body.append(group);
            status.textContent = t('已接收图片。');
        }, get));
        const textActions=make('div','',{class:'mirraWinButtons'});
        const nativeButton=id=>document.getElementById('noVNC_clipboard_'+id+'_button');
        if (studioText && !studioText.toWindows) get.disabled = true;
        if (studioText && !studioText.toMac) send.disabled = clipboard.disabled = true;
        if (observe) {
            open(t('剪贴板'), [get]);
            return;
        }
        const session = UI.rfb;
        const sync = make('input','',{type:'checkbox'});
        const toggle = nativeButton('sync');
        const reflectSync = () => {
            sync.checked = !!toggle?.classList.contains('noVNC_selected');
            sync.disabled = !toggle || toggle.disabled || (!studioText.toMac && !studioText.toWindows);
        };
        reflectSync();
        const watchSync = new MutationObserver(reflectSync);
        if (toggle) watchSync.observe(toggle, { attributes:true, attributeFilter:['class', 'disabled'] });
        sync.onchange = () => { toggle?.click(); reflectSync(); };
        const preview = make('textarea', '', {
            id:'desk-clipboard-preview', rows:'5', readonly:'', spellcheck:'false',
            'aria-label':t('Mac 剪贴板文本'),
        });
        const received = make('div', '', { class:'mirraClipboardReceived', hidden:'' });
        let previewText, previewLifetime;
        function clearPreview() {
            previewLifetime?.abort();
            previewLifetime = undefined;
            previewText = undefined;
            preview.value = '';
            received.hidden = true;
        }
        const saveText = button(t('另存文本…'), () => {
            if (previewText === undefined) return;
            save(new Blob([previewText], { type:'text/plain;charset=utf-8' }), 'Mac-Clipboard.txt', previewLifetime.signal);
        });
        saveText.id = 'desk-clipboard-save-text';
        received.append(preview, saveText);
        function readText(writeWindows) {
            const read = button(writeWindows ? t('接收至 Windows') : t('读取到面板'), () => {
                clearPreview();
                run(({ signal }) => studioText.receiveText(current(), signal, writeWindows), result => {
                    if (result.text !== null) {
                        previewText = result.text;
                        previewLifetime = new AbortController();
                        preview.value = previewText;
                        received.hidden = false;
                    }
                    if (result.outcome === 'written') status.textContent = t('已接收至 Windows。');
                    else if (result.outcome !== 'panel') status.textContent = t('无法写入 Windows 剪贴板。');
                }, read);
            });
            read.id = writeWindows ? 'desk-clipboard-read-windows' : 'desk-clipboard-read-panel';
            read.disabled = !studioText.toWindows;
            return read;
        }
        const sendWindows = button(t('发送 Windows 文本'), () => {
            run(() => studioText.sendLocal(true, current(), false), sent => {
                status.textContent = sent
                    ? t('已发送 Windows 剪贴板文本。')
                    : t('Windows 剪贴板暂无可发送的文本。');
            }, sendWindows);
        });
        sendWindows.disabled = !studioText.toMac;
        textActions.append(
            label(t('自动同步'), sync),
            sendWindows,
            readText(true), readText(false),
        );
        const compose = make('details', '', { id:'desk-clipboard-compose' });
        compose.hidden = !studioText.toMac;
        const input = make('textarea', '', {
            id:'desk-clipboard-input', rows:'4', maxlength:'1048576', spellcheck:'false',
            'aria-label':t('输入要发送的文字'),
        });
        const sendText = button(t('发送到 Mac'), () => {
            try {
                if (!studioText.sendText(input.value, current())) {
                    status.textContent = t('未能发送文本。');
                    return;
                }
                input.value = '';
                sendText.disabled = true;
                status.textContent = t('已发送到 Mac 剪贴板。');
            } catch (error) { status.textContent = error.message; }
        });
        sendText.id = 'desk-clipboard-send-text';
        sendText.disabled = true;
        input.addEventListener('input', () => { sendText.disabled = input.value.length === 0; });
        compose.append(make('summary', t('输入文字')), input, sendText);
        open(t('剪贴板'), [
            textActions, received, compose,
            label(t('图片文件 · PNG / JPEG，最多 8 MiB'), file),
            send, clipboard, get,
        ], () => {
            watchSync.disconnect();
            session?.removeEventListener('disconnect', finish);
            clearPreview();
            input.value = '';
            compose.open = false;
        });
        session?.addEventListener('disconnect', finish, { once:true });
    }
    function shortcuts() {
        const group = make('div', '', { class: 'mirraWinButtons' });
        const switchSource = button(t('切换 Mac 输入法'), () => {
            try {
                if (!observe && studioText?.switchInputSource(current())) finish();
            } catch (e) { status.textContent = e.message; }
        });
        switchSource.id = 'desk-switch-input-source';
        switchSource.title = 'Control + Space';
        group.append(switchSource);
        for (const caption of inputs.config.shortcuts) group.append(button(caption, () => {
            try {
                const rfb = current();
                if (observe || rfb.viewOnly) return;
                inputs.send(caption);
                finish();
            } catch (e) { status.textContent = e.message; }
        }));
        const text = make('textarea', '', { rows: '4', maxlength: '1024', placeholder: t('用 Windows 输入法输入文字') });
        const typing = button(t('发送文字按键'), () => {
            try {
                const rfb = current();
                if (observe || rfb.viewOnly) return;
                for (const ch of text.value.replaceAll('\r\n', '\n')) {
                    const point = ch.codePointAt(0);
                    if (ch === '\n') rfb.sendKey(0xff0d, '');
                    else if (ch === '\t') rfb.sendKey(0xff09, '');
                    else if (point >= 32) rfb.sendKey(point <= 255 ? point : (0x01000000 | point), '');
                }
                finish();
            } catch (e) { status.textContent = e.message; }
        });
        open(t('Mac 快捷键与文字'), [group, label(t('文字（按键发送，不覆盖 Mac 剪贴板）'), text), typing]);
    }
    window.mirraWinPanel = action => {
        switch (action) {
            case 'capture':
                if(!observe) Promise.resolve(inputs.capture()).catch(()=>open(t('锁定鼠标'),[make('p',t('当前窗口无法锁定鼠标。'))]));
                break;
            case 'diagnostics': {
                const rfb=UI.rfb, hp=rfb?._ardHp;
                const summary={product:'互',time:new Date().toISOString(),connected:!!UI.connected,
                    encrypted:!!rfb?._ardEncryptionEnabled,desktop:[rfb?._fbWidth||0,rfb?._fbHeight||0],quality:rfb?.ardQualityPreset||'',
                    video:hp?.state||'inactive',codec:hp?.video?.codec,media:[hp?.video?.width||0,hp?.video?.height||0],
                    decoder:hp?._sink?.stats?.decoder,decodedStripes:hp?._sink?.stats?.decoded||0,droppedStripes:hp?._sink?.stats?.dropped||0,
                    stripeSets:hp?._sink?.stats?.stripeSets||0,paintedRefreshes:hp?._sink?.stats?.paintedRefreshes||0};
                const stats = hp?._sink?.stats, transport = hp?._sink?._decoder?.transportStats;
                summary.renderer = stats?.renderer;
                summary.stripes = hp?.video?.stripes;
                summary.pipeline = hp?.stats?.pipeline;
                summary.network = hp?.stats?.network;
                summary.assemblyStalls = hp?.stats?.assemblyStalls || 0;
                summary.adaptiveWaits = stats?.adaptiveWaits || 0;
                summary.inputWaits = stats?.inputWaits || 0;
                summary.guardedWaits = stats?.guardedWaits || 0;
                const audio = hp?._audio;
                if (audio?.stats) summary.audio = {
                    decodedFrames: audio.stats.frames, concealedFrames: audio.stats.concealed,
                    playbackRunning: !!audio._sink?.running,
                    playback: audio._sink?.playbackStats,
                };
                summary.catchUps = stats?.catchUps || 0;
                summary.queueMs = transport?.oldestQueuedAgeMs;
                summary.commitIntervalP95Ms = hp?._sink?.recentInterval?.();
                summary.fallback = rfb?._huFallback || undefined;
                summary.awake = window.huAwakeStatus;
                const line = [summary.connected ? t('已连接') : t('已断开'),summary.codec?.toUpperCase() || t('标准模式'), summary.decoder,
                    summary.renderer,summary.media[0]?summary.media.join(' × '):summary.desktop.join(' × ')].filter(Boolean).join(' · ');
                const timing = summary.commitIntervalP95Ms ?
                    t('近 10 秒提交间隔 p95 · {ms} ms',{ms:summary.commitIntervalP95Ms}) : t('暂无连续画面更新');
                const preview = make('pre', JSON.stringify(summary, null, 2));
                const exportStats = () => save(new Blob([preview.textContent], {type:'application/json'}), '互-session.json');
                const awakeLabel = summary.awake === 'active' ? t('已启用') :
                    summary.awake === 'pending' ? t('正在启用…') : t('未启用');
                const reason = [summary.fallback, summary.awake && t('防休眠')+' · '+awakeLabel].filter(Boolean).join(' · ');
                open(t('会话诊断'), [make('strong',line),make('p',timing),make('p',reason),preview,button(t('导出 JSON'),exportStats)]);
                if (hp) fetch('media-stats', {method:'POST'}).then(r => r.ok ? r.json() : null).then(relay => {
                    if (relay && preview.isConnected) preview.textContent = JSON.stringify({...summary,relay}, null, 2);
                }).catch(() => {});
                break;
            }
            case 'settings': {
                const cfg=inputs.config;
                const list=make('textarea','',{rows:'5',maxlength:'800'});list.value=cfg.shortcuts.join('\n');
                const titles=[t('三指上滑'),t('三指下滑'),t('三指左滑'),t('三指右滑'),t('三指轻点')];
                const bindings=cfg.bindings.map(value=>{const f=make('input','',{maxlength:'48'});f.value=value;return f;});
                const pad=make('input','',{type:'checkbox'});pad.checked=cfg.trackpad;
                const arrows=make('input','',{type:'checkbox'});arrows.checked=cfg.keyboardPointer;
                const caps=make('select','',{id:'desk-caps-lock'});
                caps.append(make('option',t('切换 Mac 输入法（Control + 空格）'),{value:'switch'}),
                            make('option',t('将原始 Caps Lock 键发给 Mac'),{value:'raw'}));
                caps.value=cfg.capsLockPassthrough?'raw':'switch';
                const idle=make('select');
                for(const n of [0,5,15,30,60])idle.append(make('option',n?t('{minutes} 分钟', {minutes: n}):t('保持连接'),{value:String(n)}));
                idle.value=String(cfg.idleMinutes);
                const apply=button(t('保存'),()=>{
                    const shortcuts=list.value.split('\n').map(s=>s.trim()).filter(Boolean), actions=bindings.map(f=>f.value.trim());
                    if(!shortcuts.length || shortcuts.length>32 || shortcuts.some(s=>!parseShortcut(s)) || actions.some(s=>s!=='Keyboard' && !parseShortcut(s))){
                        status.textContent=t('请输入有效的组合键，例如 Cmd+Shift+4。三指动作也可使用 Keyboard。');return;
                    }
                    Object.assign(cfg,{shortcuts,bindings:actions,trackpad:pad.checked,keyboardPointer:arrows.checked,
                                       capsLockPassthrough:caps.value==='raw',idleMinutes:Number(idle.value)});
                    inputs.save();finish();
                });
                open(t('输入与后台'),[label(t('触控板模式（关闭即直接触控）'),pad),label(t('遥控器方向键移动指针，长按确认键右击'),arrows),
                    label('Caps Lock',caps),label(t('后台自动断开'),idle),label(t('快捷菜单 · 每行一个，按显示顺序'),list),
                    ...bindings.map((b,i)=>label(titles[i],b)),apply]);break;
            }
            case 'upload': if (!observe) upload(); break;
            case 'download': if (!observe) download(); break;
            case 'image': image(); break;
            case 'shortcuts': if (!observe) shortcuts(); break;
        }
    };
}
