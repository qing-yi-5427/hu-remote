import assert from 'node:assert/strict';
import { mkdir, readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';

const artifact = new URL('../dist/index.html', import.meta.url);
const screenshots = new URL('../qa-output/', import.meta.url);
await mkdir(screenshots, { recursive: true });
const html = await readFile(artifact, 'utf8');
assert.doesNotMatch(html, /<script[^>]+\bsrc=/i, 'the offline page must inline its script');
assert.doesNotMatch(html, /<link[^>]+rel=["']stylesheet/i, 'the offline page must inline its styles');
const browser = await chromium.launch({ channel: 'msedge', headless: true, args: ['--disable-background-networking'] });

function watch(page) {
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  page.on('request', (request) => {
    if (!request.url().startsWith('file:')) errors.push(`unexpected external request: ${request.url()}`);
  });
  return errors;
}

async function verifyLayout(page, viewport) {
  const geometry = await page.evaluate(() => ({ width: innerWidth, document: document.documentElement.scrollWidth }));
  assert.deepEqual(geometry, { width: viewport, document: viewport }, 'horizontal scrolling detected');
  const image = page.locator('.hero-shot');
  await image.evaluate((element) => element.decode());
  assert.equal(await image.evaluate((element) => element.naturalWidth), 1500);
  const logos = await page.locator('.wordmark-icon').evaluateAll((elements) => Promise.all(elements.map(async (element) => {
    await element.decode();
    return { path: element.getAttribute('src'), width: element.naturalWidth, height: element.naturalHeight };
  })));
  assert.equal(logos.length, 2);
  assert.ok(logos.every(({ path, width, height }) => path === './perchdesk.png' && width >= 32 && width === height));
}

async function captureHero(page, filename) {
  const halo = page.locator('.stage-light');
  await page.locator('.hero-visual').evaluate(async (element) => {
    await Promise.all(element.getAnimations().map((animation) => animation.finished));
  });
  await halo.evaluate((element) => {
    const animation = element.getAnimations()[0];
    if (!animation) throw new Error('missing screen border animation');
    animation.pause();
    animation.currentTime = 1000;
  });
  await page.screenshot({ path: fileURLToPath(new URL(filename, screenshots)) });
  await halo.evaluate((element) => element.getAnimations()[0].finish());
}

try {
  const desktop = await browser.newPage({ viewport: { width: 1440, height: 1024 } });
  const desktopErrors = watch(desktop);
  await desktop.goto(artifact.href);
  await desktop.getByRole('heading', { level: 1 }).waitFor();
  await verifyLayout(desktop, 1440);
  assert.equal(await desktop.title(), '互 · 在 Windows 上打开 Mac');
  assert.deepEqual(await desktop.locator('.wordmark').allTextContents(), ['互', '互']);
  const favicon = await desktop.locator('link[rel="icon"]').evaluate((link) => link.href);
  assert.equal(favicon, new URL('./perchdesk.ico', artifact).href);
  const icon = await readFile(new URL(favicon));
  assert.equal(icon.readUInt16LE(0), 0);
  assert.equal(icon.readUInt16LE(2), 1);
  assert.ok(icon.readUInt16LE(4) > 0);
  await desktop.locator('.hero-visual').evaluate(async (element) => {
    await Promise.all(element.getAnimations().map((animation) => animation.finished));
  });
  const hero = desktop.locator('.stage');
  await hero.hover({ position: { x: 48, y: 48 } });
  const spotlightOffset = await hero.evaluate((element) => Number.parseFloat(element.style.getPropertyValue('--mouse-x')));
  assert.ok(Math.abs(spotlightOffset - 48) < 1, 'React Bits spotlight did not follow the pointer');
  await desktop.mouse.move(0, 0);
  await captureHero(desktop, 'desktop-home.png');
  await desktop.keyboard.press('Tab');
  assert.equal(await desktop.locator(':focus').textContent(), '跳到正文');
  await desktop.keyboard.press('Enter');
  assert.equal(new URL(desktop.url()).hash, '#main');
  assert.equal(await desktop.locator(':focus').getAttribute('id'), 'main');

  const heroImage = desktop.getByRole('button', { name: '放大查看连接首页' });
  await heroImage.focus();
  await desktop.keyboard.press('Enter');
  await desktop.getByRole('dialog', { name: '连接首页' }).waitFor();
  assert.equal(await desktop.locator(':focus').textContent(), '关闭');
  await desktop.keyboard.press('Escape');
  await desktop.getByRole('dialog').waitFor({ state: 'hidden' });
  assert.equal(await heroImage.evaluate((element) => element === document.activeElement), true);

  const virtual = desktop.getByRole('tab', { name: '高性能虚拟屏' });
  await virtual.focus();
  await desktop.keyboard.press('ArrowRight');
  await desktop.locator('#tab-original[aria-selected="true"]').waitFor();
  assert.equal(await desktop.locator(':focus').getAttribute('id'), 'tab-original');
  assert.equal(await desktop.getByRole('tabpanel').evaluate((element) => getComputedStyle(element).animationName), 'mode-in');
  await desktop.getByRole('tabpanel').getByRole('img').evaluate((element) => element.decode());
  await desktop.keyboard.press('Home');
  await desktop.locator('#tab-virtual[aria-selected="true"]').waitFor();
  assert.equal(await desktop.locator(':focus').getAttribute('id'), 'tab-virtual');
  await desktop.getByRole('tabpanel').getByRole('img').evaluate((element) => element.decode());

  const slider = desktop.getByRole('slider');
  await slider.focus();
  await desktop.keyboard.press('End');
  assert.equal(await slider.getAttribute('aria-valuetext'), '第 180 秒，60 帧');
  await desktop.keyboard.press('Home');
  assert.equal(await slider.getAttribute('aria-valuetext'), '第 1 秒，61 帧');
  await desktop.locator('.measure-note summary').click();
  const sustained = await desktop.locator('.measure-note[open]').textContent();
  assert.match(sustained, /0\.2\.0.*十分钟主动办公测试.*59\.72/);
  assert.match(sustained, /十分钟无输入测试.*12\.44/);
  await desktop.getByRole('link', { name: '连接指南' }).click();
  assert.equal(new URL(desktop.url()).hash, '#setup');
  await desktop.getByRole('link', { name: '下载源码' }).waitFor();
  assert.match(await desktop.locator('#download').textContent(), /Windows x64 · 0\.2\.2/);
  const downloadLinks = await desktop.locator('main a[download]').evaluateAll((links) =>
    Object.fromEntries(links.map((link) => [link.getAttribute('href'), link.download])));
  assert.deepEqual(downloadLinks, {
    './downloads/PerchDesk-source.zip': '互-源码.zip',
    './downloads/PerchDesk-win-x64.zip': '互-Windows-x64.zip',
  });
  assert.deepEqual(desktopErrors, []);

  const mobile = await browser.newPage({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  const mobileErrors = watch(mobile);
  await mobile.goto(artifact.href);
  await mobile.getByRole('heading', { level: 1 }).waitFor();
  await verifyLayout(mobile, 390);
  await captureHero(mobile, 'mobile-home.png');
  await mobile.emulateMedia({ reducedMotion: 'reduce' });
  assert.equal(await mobile.locator('.stage').evaluate((element) => getComputedStyle(element, '::before').display), 'none');
  assert.equal(await mobile.locator('.hero-visual').evaluate((element) => getComputedStyle(element).animationDuration), '0s');
  assert.equal(await mobile.locator('.stage-light').evaluate((element) => getComputedStyle(element).display), 'none');
  const mobileImage = mobile.getByRole('button', { name: '放大查看连接首页' });
  await mobileImage.tap();
  await mobile.getByRole('button', { name: '原始尺寸' }).tap();
  const previewImage = mobile.getByRole('dialog').getByRole('img');
  assert.equal(await previewImage.evaluate((element) => element.getBoundingClientRect().width), 1500);
  await mobile.getByRole('dialog').getByRole('region').evaluate((element) => element.scrollLeft = 390);
  await mobile.screenshot({ path: fileURLToPath(new URL('mobile-zoom.png', screenshots)) });
  await mobile.getByRole('button', { name: '关闭' }).tap();
  await mobile.getByRole('dialog').waitFor({ state: 'hidden' });
  assert.equal(await mobileImage.evaluate((element) => element === document.activeElement), true);
  await mobile.getByRole('tab', { name: 'Mac 原屏' }).tap();
  assert.equal(await mobile.getByRole('tab', { name: 'Mac 原屏' }).getAttribute('aria-selected'), 'true');
  await mobile.locator('.plot-bars').tap({ position: { x: 50, y: 10 } });
  assert.notEqual(await mobile.getByRole('slider').getAttribute('aria-valuetext'), '第 1 秒，61 帧');
  assert.deepEqual(mobileErrors, []);
  await mobile.screenshot({ path: fileURLToPath(new URL('mobile-page.png', screenshots)), fullPage: true });
  await desktop.screenshot({ path: fileURLToPath(new URL('desktop-page.png', screenshots)), fullPage: true });
  const compact = await browser.newPage({ viewport: { width: 320, height: 720 }, isMobile: true, hasTouch: true, reducedMotion: 'reduce' });
  const compactErrors = watch(compact);
  await compact.goto(artifact.href);
  await compact.getByRole('heading', { level: 1 }).waitFor();
  await verifyLayout(compact, 320);
  await compact.screenshot({ path: fileURLToPath(new URL('compact-home.png', screenshots)) });
  await compact.getByRole('link', { name: '性能实测' }).tap();
  assert.equal(new URL(compact.url()).hash, '#performance');
  await compact.locator('.measure-note summary').tap();
  await verifyLayout(compact, 320);
  assert.deepEqual(compactErrors, []);
  console.log('Offline Edge checks passed for desktop keyboard and mobile touch (reduced motion).');
} finally {
  await browser.close();
}
