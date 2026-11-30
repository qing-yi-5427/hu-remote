import { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import FadeContent from './vendor/react-bits/FadeContent/FadeContent.jsx';
import SpotlightCard from './vendor/react-bits/SpotlightCard/SpotlightCard.jsx';
import frames from './frames.json';
import './style.css';

const downloads = {
  windows: { path: './downloads/PerchDesk-win-x64.zip', filename: '互-Windows-x64.zip' },
  source: { path: './downloads/PerchDesk-source.zip', filename: '互-源码.zip' },
};

const connectionImage = {
  image: 'connect.png', width: 1500, height: 975, caption: '连接首页',
  alt: '「互」的 Windows 连接首页，可选择虚拟屏或 Mac 原屏，地址、账号和密码均为空白',
};

const modes = [
  {
    id: 'virtual', label: '高性能虚拟屏', title: '为远程工作开一块屏',
    body: 'Mac 创建一块虚拟显示器，大小可随 Windows 查看窗口变化，也可以固定请求 3840 × 2160、60 Hz。',
    detail: '需要支持高性能屏幕共享的 Apple 芯片 Mac、可用的视频解码器和可达的媒体 UDP 端口。',
    image: 'virtual.png', width: 1680, height: 1080,
    alt: '「互」的会话设置窗口，包含登录方式、会话与虚拟屏尺寸选项',
    caption: '高级查看器 · 虚拟屏会话设置',
  },
  {
    id: 'original', label: 'Mac 原屏', title: '接着用 Mac 当前桌面',
    body: '沿用 Mac 当前显示器及分辨率。在 Windows 上可以缩放到窗口或按 1∶1 查看，再用 Alt 拖动画面。',
    detail: '原屏是 Windows 原生查看器。需要保留 Mac 的外接显示状态时，使用这个模式。',
    image: 'original.png', width: 1500, height: 975,
    alt: '「互」的原屏查看器工具栏，显示测试用本机回环地址和合成渐变画面',
    caption: '原生查看器 · 测试画面',
  },
];

function useReducedMotion() {
  const query = '(prefers-reduced-motion: reduce)';
  const [reduced, setReduced] = useState(() => window.matchMedia(query).matches);
  useEffect(() => {
    const preference = window.matchMedia(query);
    const onChange = (event) => setReduced(event.matches);
    preference.addEventListener('change', onChange);
    return () => preference.removeEventListener('change', onChange);
  }, []);
  return reduced;
}

function Download({ variant = 'button-primary', children = '下载 Windows 版' }) {
  return <a className={`button ${variant}`} href={downloads.windows.path} download={downloads.windows.filename}>
    {children}<span className="arrow" aria-hidden="true">↓</span>
  </a>;
}

function Wordmark() {
  return <a className="wordmark" href="#top">
    <img className="wordmark-icon" src="./perchdesk.png" width="32" height="32" alt="" />
    <span className="wordmark-name">互</span>
  </a>;
}

function Screenshot({ image, onPreview, hero = false }) {
  return <button className="shot-button" type="button" aria-label={`放大查看${image.caption}`}
    onClick={(event) => onPreview(image, event.currentTarget)}>
    <img className={hero ? 'hero-shot' : undefined} src={`./screenshots/${image.image}`}
      width={image.width} height={image.height} alt={image.alt}
      loading={hero ? 'eager' : 'lazy'} fetchPriority={hero ? 'high' : 'auto'} />
    <span className="shot-expand" aria-hidden="true">放大 ↗</span>
  </button>;
}

function ImagePreview({ image, onClose }) {
  const ref = useRef(null);
  const closeButton = useRef(null);
  const [actualSize, setActualSize] = useState(false);

  useEffect(() => {
    ref.current.showModal();
    closeButton.current.focus();
  }, []);

  function dismiss() {
    ref.current.close();
    onClose();
  }

  return <dialog ref={ref} className="image-preview" aria-labelledby="preview-title"
    onCancel={(event) => { event.preventDefault(); dismiss(); }}
    onClick={(event) => { if (event.target === event.currentTarget) dismiss(); }}>
    <div className="preview-controls">
      <h2 id="preview-title">{image.caption}</h2>
      <div>
        <button className="button button-secondary" type="button" aria-pressed={actualSize}
          onClick={() => setActualSize((current) => !current)}>原始尺寸</button>
        <button className="button button-secondary" type="button" ref={closeButton}
          onClick={dismiss}>关闭</button>
      </div>
    </div>
    <div className="preview-scroll" role="region" aria-label={actualSize ? '截图区域，可滚动' : '截图区域'} tabIndex={actualSize ? 0 : -1}>
      <img className={actualSize ? 'preview-original' : undefined} src={`./screenshots/${image.image}`}
        width={image.width} height={image.height} alt={image.alt} />
    </div>
  </dialog>;
}

function Hero({ onPreview }) {
  const content = <>
    <div className="stage-grid" aria-hidden="true" />
    <div className="stage-orbit" aria-hidden="true" />
    <div className="stage-top"><span className="signal" aria-hidden="true" />连接界面</div>
    <Screenshot image={connectionImage} onPreview={onPreview} hero />
    <div className="stage-bottom"><span>Windows x64</span><span>Mac 屏幕共享</span></div>
  </>;
  return <section className="hero layout" aria-labelledby="hero-heading">
    <div className="hero-copy">
      <p className="kicker">Windows 上的 Mac 屏幕共享</p>
      <h1 id="hero-heading">坐在 Windows 前，<br /><em>接着用 Mac。</em></h1>
      <p className="hero-description">用 Mac 自带的屏幕共享，在 Windows 查看原来的桌面，或开启一块高性能虚拟显示器。</p>
      <div className="hero-actions">
        <Download />
        <a className="text-action" href="#modes">了解两种模式<span aria-hidden="true">↘</span></a>
      </div>
      <p className="hero-note">便携版 · 解压即用</p>
    </div>
    <div className="hero-visual">
      <span className="stage-light" aria-hidden="true" />
      <SpotlightCard className="stage" spotlightColor="rgba(162, 197, 255, 0.19)">{content}</SpotlightCard>
    </div>
  </section>;
}

function Modes({ onPreview }) {
  const [index, setIndex] = useState(0);
  const tabs = useRef([]);
  const mode = modes[index];

  function onTabKey(event) {
    const keys = { ArrowLeft: 1 - index, ArrowRight: 1 - index, Home: 0, End: modes.length - 1 };
    const next = keys[event.key];
    if (next === undefined) return;
    event.preventDefault();
    setIndex(next);
    tabs.current[next].focus();
  }

  return <section className="section layout" id="modes" aria-labelledby="modes-heading">
    <div className="section-intro">
      <p className="kicker">显示方式</p>
      <h2 id="modes-heading">按你要做的事选屏幕</h2>
    </div>
    <div className="mode-shell">
      <div className="mode-tabs" role="tablist" aria-label="查看显示模式" onKeyDown={onTabKey}>
        {modes.map((entry, i) => <button key={entry.id} ref={(tab) => { tabs.current[i] = tab; }}
          className="mode-tab" type="button" role="tab" id={`tab-${entry.id}`} aria-controls={`panel-${entry.id}`}
          aria-selected={i === index} tabIndex={i === index ? 0 : -1} onClick={() => setIndex(i)}>{entry.label}</button>)}
      </div>
      {modes.map((entry) => <div key={entry.id} id={`panel-${entry.id}`} role="tabpanel" aria-labelledby={`tab-${entry.id}`}
        hidden={entry.id !== mode.id} className="mode-panel" tabIndex="0">
        <div className="mode-copy">
          <h3>{entry.title}</h3>
          <p>{entry.body}</p>
          <p className="mode-detail">{entry.detail}</p>
        </div>
        <figure className="mode-image">
          <Screenshot image={entry} onPreview={onPreview} />
          <figcaption>{entry.caption}</figcaption>
        </figure>
      </div>)}
    </div>
  </section>;
}

function Performance({ reduced }) {
  const [position, setPosition] = useState(0);
  const summary = <div className="big-stat"><strong>59.62</strong><span>FPS</span></div>;

  function selectChartSecond(event) {
    const bounds = event.currentTarget.getBoundingClientRect();
    const index = Math.floor((event.clientX - bounds.left) * frames.length / bounds.width);
    setPosition(Math.max(0, Math.min(frames.length - 1, index)));
  }

  return <section className="section performance" id="performance" aria-labelledby="performance-heading">
    <div className="layout measure-layout">
      <div className="measure-copy">
        <p className="kicker">4K 实机测试 · 0.2.0</p>
        <h2 id="performance-heading">三分钟的高性能画面</h2>
        {reduced ? summary : <FadeContent duration={600} initialOpacity={0.72}>{summary}</FadeContent>}
        <p>局域网下以 3840 × 2160、H.264 播放合成的办公滚动内容。FPS 按 Windows 画布上可见的完整画面计数。</p>
        <div className="measure-detail">
          <dl><dt>帧间隔 P95</dt><dd>20.6 ms</dd></dl>
          <dl><dt>未观察到的源帧</dt><dd>68 帧</dd></dl>
        </div>
      </div>
      <div className="plot-panel">
        <div className="plot-labels"><div><h3>逐秒可见帧数</h3><p>三分钟办公滚动 · 57–61 帧/秒</p></div>
          <output className="plot-value" htmlFor="seconds">第 {position + 1} 秒 <strong>{frames[position]} 帧</strong></output></div>
        <div className="plot-area" aria-hidden="true">
          <div className="plot-scale"><span>62</span><span>60</span><span>58</span><span>56</span></div>
          <div className="plot-bars" onPointerDown={selectChartSecond}>
            {frames.map((frame, i) => <i key={i} className={i === position ? 'is-selected' : undefined}
              style={{ height: `${(frame - 56) * 100 / 6}%` }} />)}
          </div>
        </div>
        <label className="sr-only" htmlFor="seconds">选择要查看的测试秒数</label>
        <input id="seconds" className="plot-slider" type="range" min="1" max={frames.length} value={position + 1}
          aria-valuetext={`第 ${position + 1} 秒，${frames[position]} 帧`}
          onChange={(event) => setPosition(Number(event.target.value) - 1)} />
        <div className="plot-time" aria-hidden="true"><span>00:01</span><span>01:00</span><span>02:00</span><span>03:00</span></div>
        <details className="measure-note">
          <summary>测试条件与持续运行限制</summary>
          <p>0.2.0 Windows x64 发布版在 Mac 局域网环境中进行了十分钟主动办公测试，平均每秒观察到 59.72 个完整画面，最长画面间隔 40.7 ms。20 次 Mac 选行均确认了视频回显。</p>
          <p>另一轮十分钟无输入测试在末段定格约 12.44 秒。末次采样时 Mac 报告已锁定，具体原因仍在诊断。</p>
        </details>
      </div>
    </div>
  </section>;
}

function Start() {
  return <section className="section layout start" id="setup" aria-labelledby="setup-heading">
    <div>
      <p className="kicker">开始使用</p>
      <h2 id="setup-heading">连接你的 Mac</h2>
      <p className="start-lead">在你有访问权限的 Mac 上开启共享，然后在 Windows 打开「互」。</p>
    </div>
    <ol className="steps">
      <li><div><h3>在 Mac 打开屏幕共享</h3><p>前往「系统设置 → 通用 → 共享」，开启「屏幕共享」或已授权的「远程管理」，并允许目标账户访问。</p></div></li>
      <li><div><h3>在 Windows 解压便携包</h3><p>打开 PerchDesk.exe，始终保留同目录的 perchdesk-studio.exe。高级查看器使用 Microsoft Edge WebView2 Runtime。</p></div></li>
      <li><div><h3>选择模式并连接</h3><p>输入 Mac 的地址和账户，或用「查找设备」搜索局域网。若 UDP 受限，可从首页打开「兼容连接」。</p></div></li>
    </ol>
  </section>;
}

function App() {
  const reduced = useReducedMotion();
  const [preview, setPreview] = useState(null);
  const previewOpener = useRef(null);

  function openPreview(image, opener) {
    previewOpener.current = opener;
    setPreview(image);
  }

  function closePreview() {
    setPreview(null);
    previewOpener.current?.focus({ preventScroll: true });
    previewOpener.current = null;
  }

  return <>
    <a className="skip" href="#main">跳到正文</a>
    <header className="site-header" id="top">
      <div className="layout site-nav">
        <Wordmark />
        <nav aria-label="页面导航"><a href="#modes">显示模式</a><a href="#performance">性能实测</a><a href="#setup">连接指南</a></nav>
        <a className="button nav-download" href="#download">下载 <span aria-hidden="true">↓</span></a>
      </div>
    </header>
    <main id="main" tabIndex="-1">
      <Hero onPreview={openPreview} />
      <Modes onPreview={openPreview} />
      <Performance reduced={reduced} />
      <Start />
      <section className="layout download-wrap" id="download" aria-labelledby="download-heading">
        <div className="download-panel">
          <div><p className="kicker">Windows x64 · 0.2.2</p><h2 id="download-heading">下载「互」</h2><p>Windows 便携 ZIP 与对应源码。</p></div>
          <div className="download-actions"><Download /><a className="button button-secondary" href={downloads.source.path} download={downloads.source.filename}>下载源码 <span className="arrow" aria-hidden="true">↓</span></a></div>
        </div>
      </section>
    </main>
    <footer className="layout site-footer">
      <Wordmark />
      <div><a href="./credits.txt">素材与许可</a><a href="#top">返回顶部 ↑</a></div>
    </footer>
    {preview && <ImagePreview image={preview} onClose={closePreview} />}
  </>;
}

createRoot(document.getElementById('root')).render(<App />);
