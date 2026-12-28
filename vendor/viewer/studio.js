import { applyStaticTranslations, language, t } from './locale/studio.js';
import { openStudioLicenses } from './ard/studio-licenses.js';
import { bindFullscreenReveal, bindResizeBorder, bindTitleBar } from './ard/studio-title-bar.js';
import { FIXED_WINDOW_DEFAULT, fixedWindowCss, parseFixedWindow } from './ard/studio-fixed-window.js';

(() => {
    document.documentElement.lang = language;
    document.documentElement.style.colorScheme = window.perchDeskColorScheme || '';
    if (!location.pathname.endsWith('/ard.html')) applyStaticTranslations();
    const send = action => window.ipc?.postMessage(action);
    const isViewer = location.pathname.endsWith('/ard.html');
    const q = new URLSearchParams(location.search);
    const fixedWindow = isViewer && window.ipc
        ? parseFixedWindow(`${q.get('deskFixedWidth')}x${q.get('deskFixedHeight')}`) : null;
    const bar = document.createElement('header');
    bar.id = 'deskBar';
    const mark = document.createElement('img');
    mark.className = 'deskMark';
    mark.alt = '';
    mark.src = 'perchdesk.png';
    const brand = document.createElement('strong');
    brand.textContent = t('互');
    bar.append(mark, brand);
    const actions = document.createElement('nav');
    actions.setAttribute('aria-label',t('会话操作'));
    bar.append(actions);
    function button(parent, glyph, caption, hint, click) {
        const el=document.createElement('button');
        el.type='button'; el.title=hint; el.setAttribute('aria-label', hint);
        const icon=document.createElement('i');
        icon.setAttribute('aria-hidden','true'); icon.textContent=glyph;
        el.append(icon);
        if(caption) { const text=document.createElement('span');text.textContent=caption;el.append(text); }
        el.onclick=click; parent.append(el);
        return el;
    }
    if (isViewer) {
        const menu=document.createElement('div');
        menu.id='deskTools'; menu.hidden=true;
        menu.setAttribute('role','menu');document.body.append(menu);
        const tools=button(actions,'\ue712',t('工具'),t('会话工具'),()=>{
            menu.hidden=!menu.hidden;tools.setAttribute('aria-expanded',String(!menu.hidden));
            if(!menu.hidden)menu.querySelector('button')?.focus();
        });
        tools.setAttribute('aria-haspopup','menu');tools.setAttribute('aria-expanded','false');
        function item(glyph, label, action) {
            const el=button(menu,glyph,label,label,()=>{closeMenu();action();});
            el.setAttribute('role','menuitem');
        }
        function closeMenu(){menu.hidden=true;tools.setAttribute('aria-expanded','false');}
        function divider(){menu.append(document.createElement('hr'));}
        const panel = action => window.mirraWinPanel?.(action);
        if (q.get('deskReadOnly') !== '1' && q.get('consent') !== 'observe') {
            const clip = button(actions,'\ue77f',t('剪贴板'),t('剪贴板'),()=>panel('image'));
            clip.className='deskQuick';
            const files = button(actions,'\ue898',t('发送文件'),t('发送文件'),()=>panel('upload'));
            files.className='deskQuick';
            item('\ue898',t('发送文件'),()=>panel('upload'));
            item('\ue896',t('接收文件'),()=>panel('download'));
            item('\ue77f',t('剪贴板'),()=>panel('image'));
            divider();
            item('\ue765',t('快捷键与输入法'),()=>panel('shortcuts'));
            item('\ue962',t('锁定鼠标'),()=>panel('capture'));
            item('\ue713',t('输入与后台'),()=>panel('settings'));
        }
        item('\ue946',t('会话诊断'),()=>panel('diagnostics'));
        item('\ue9e9',t('显示与音频设置'),async()=>{
            const {default:UI}=await import('./noVNC/app/ui.js');
            document.body.classList.toggle('deskShowControls');
            if(document.body.classList.contains('deskShowControls'))UI.openControlbar();
        });
        divider();
        item('\ue8a5',t('开源许可'),()=>openStudioLicenses(tools));
        document.addEventListener('pointerdown',e=>{if(!tools.contains(e.target)&&!menu.contains(e.target))closeMenu();});
        menu.onkeydown=e=>{
            if(e.key==='Escape'){closeMenu();tools.focus();return;}
            if(!['ArrowDown','ArrowUp'].includes(e.key))return;
            e.preventDefault();const buttons=[...menu.querySelectorAll('button')];
            buttons[(buttons.indexOf(document.activeElement)+(e.key==='ArrowDown'?1:-1)+buttons.length)%buttons.length].focus();
        };
        const mini=button(actions,'\ue8a7','',t('置顶小窗'),()=>{
            if (document.documentElement.classList.contains('deskFullscreen')) return;
            if (mini.getAttribute('aria-pressed') !== 'true') {
                // Freeze the display request before Windows resizes the WebView.
                window.dispatchEvent(new CustomEvent('deskministate', {detail:{active:true}}));
            } else {
                window.dispatchEvent(new Event('deskminirestore'));
            }
            send('mini');
        });
        mini.setAttribute('aria-pressed','false');
        window.addEventListener('deskministate', e=>{
            window.deskMiniState = e.detail;
            mini.setAttribute('aria-pressed',String(e.detail.active));
        });
    }
    const caps=document.createElement('div');caps.className='deskCaption';bar.append(caps);
    const fullscreen=button(caps,'\ue740','',t('切换全屏 (F11)'),()=>send('fullscreen'));
    fullscreen.id='deskFullscreenButton'; fullscreen.setAttribute('aria-pressed','false');
    button(caps,'\ue921','',t('最小化'),()=>send('minimize'));
    button(caps,'\ue922','',t('最大化或还原'),()=>send('maximize'));
    button(caps,'\ue8bb','',t('关闭窗口'),()=>send('close')).className='deskClose';
    bindTitleBar(bar, send);
    document.body.prepend(bar);
    if (window.ipc) {
        bindFullscreenReveal(bar);
        bindResizeBorder(send);
    }
    if (fixedWindow) {
        const root = document.documentElement;
        const align = () => {
            const viewport = {width: window.innerWidth, height: window.innerHeight};
            const css = fixedWindowCss(fixedWindow, bar.getBoundingClientRect().height, window.devicePixelRatio, viewport);
            for (const [name, value] of Object.entries(css)) {
                root.style.setProperty(name, value);
            }
        };
        align();
        root.classList.add('deskFixedWindow');
        window.addEventListener('resize', align);
        window.addEventListener('ardviewportdpi', align);
    }
    send('window-state');
    if (!isViewer && window.ipc) {
        window.addEventListener('keydown', e => {
            if (e.key !== 'F11') return;
            e.preventDefault();
            if (!e.repeat) send('fullscreen');
        });
    }
    const form = document.getElementById('start');
    if (!form) return;
    document.getElementById('deskLicenseOpen').addEventListener('click', event => openStudioLicenses(event.currentTarget));
    document.getElementById('server').textContent=q.get('mac');
    const mode=document.getElementById('mode'), session=document.getElementById('session');
    const requester=document.getElementById('requester'), density=document.getElementById('density');
    const fixedGroup = document.getElementById('fixedWindowDimensions'), fixedInput = document.getElementById('fixedWindowSize');
    const ssh=q.get('ssh')==='1';
    if (ssh) session.querySelector('[value=highperf]').remove();
    if(['highperf','share','virtual'].includes(q.get('session'))) session.value=ssh && q.get('session')==='highperf'?'virtual':q.get('session');
    const resolutions={auto:'window@auto',logical:'window@logical',physical:'window',retina:'window@2','4k':'3840x2160@1'};
    if(Object.hasOwn(resolutions,q.get('density')) || (window.ipc && q.get('density') === 'fixed-window')) density.value=q.get('density');
    if (!window.ipc) density.querySelector('[value=fixed-window]').remove();
    const configured = parseFixedWindow(`${q.get('contentWidth')}x${q.get('contentHeight')}`);
    fixedInput.value = configured ? `${configured.width} × ${configured.height}` : FIXED_WINDOW_DEFAULT;
    if (['control','observe'].includes(q.get('consent'))) mode.value=q.get('consent');
    requester.value=q.get('requester')||'';
    function update(){
        const consent=!!mode.value;
        document.getElementById('identity').hidden=!consent;requester.required=consent;
        session.disabled=consent;density.disabled=consent || session.value==='share';
        fixedGroup.hidden = density.disabled || density.value !== 'fixed-window';
        fixedInput.disabled = fixedGroup.hidden;
    }
    mode.onchange=update;session.onchange=update;density.onchange=update;update();
    let fixedPending = false;
    form.onsubmit=e=>{
        e.preventDefault();
        if (fixedPending) return;
        if(mode.value && (!requester.value.trim() || new TextEncoder().encode(requester.value.trim()).length>63)){
            requester.setCustomValidity(t('请输入 1 至 63 字节的姓名'));requester.reportValidity();return;
        }
        const path=location.pathname.slice(1,location.pathname.lastIndexOf('/')+1);
        const wantsFixed = window.ipc && !fixedInput.disabled;
        const params=new URLSearchParams({autoconnect:'true',resize:'scale',path:'/'+path+'wire',
            ardMediaPath:path+'media',ardResolution:resolutions[density.value] || 'window@auto',deskPhysical:density.value==='physical'?'1':'0',ardEncryption:'2',theme:'perchdesk',
            ardSessionType:mode.value?'share':session.value || (wantsFixed ? (ssh ? 'virtual' : 'highperf') : ''),consent:mode.value,requester:requester.value.trim()});
        params.set('deskReadOnly',q.get('readOnly')==='1'?'1':'0');
        params.set('deskClipboard',q.get('clipboard')==='0'?'0':'1');
        params.set('deskClipboardToMac',q.get('clipboardToMac')==='0'?'0':'1');
        params.set('deskClipboardToWindows',q.get('clipboardToWindows')==='0'?'0':'1');
        params.set('deskCtrlCommand',q.get('ctrlCommand')==='0'?'0':'1');
        const modifierLayout = q.get('modifierLayout');
        if (modifierLayout) params.set('deskModifierLayout', modifierLayout);
        params.set('deskReconnect',q.get('reconnect')==='0'?'0':'1');
        const codec = q.get('codec');
        if (q.get('keepAwake') === '1' && ['virtual', 'highperf'].includes(params.get('ardSessionType'))) {
            params.set('keepAwake', '1');
        }
        if (params.get('ardSessionType') === 'highperf' && ['h264', 'hevc'].includes(codec)) {
            params.set('ardVideoCodec', codec);
        }
        if(ssh || q.get('reducedColor')==='1') params.set('ardQuality','thousands');
        if(ssh) params.set('ardAllowHighPerf','false');
        if (wantsFixed) {
            const dimensions = parseFixedWindow(fixedInput.value);
            if (!dimensions) {
                fixedInput.setCustomValidity(t('请输入 640 × 480 至 16384 × 16384 像素的内容区尺寸。'));
                fixedInput.reportValidity();
                return;
            }
            fixedPending = true;
            window.addEventListener('deskfixedready', ({detail}) => {
                fixedPending = false;
                if (!detail.applied) {
                    fixedInput.setCustomValidity(t('Windows 无法建立指定像素尺寸的窗口。'));
                    fixedInput.reportValidity();
                    return;
                }
                params.set('deskFixedWidth', dimensions.width);
                params.set('deskFixedHeight', dimensions.height);
                params.set('deskFixedScale', detail.scale);
                location.assign('ard.html?'+params);
            }, {once:true});
            send(`fixed-window:${dimensions.width}x${dimensions.height}:${bar.getBoundingClientRect().height}`);
            return;
        }
        send('fixed-window:reset');
        location.assign('ard.html?'+params);
    };
    requester.oninput=()=>requester.setCustomValidity('');
    fixedInput.oninput=()=>fixedInput.setCustomValidity('');
    // The browser can display the form before module evaluation. An early
    // default submission would reload the launcher without its session options.
    form.querySelector('.primary').disabled = false;
    if(q.get('start')==='1')form.requestSubmit();
})();
