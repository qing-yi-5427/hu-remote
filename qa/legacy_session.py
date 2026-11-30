"""Run the existing MirraWin build against the saved Mac using a disposable WebView2 profile."""

import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
from urllib.request import ProxyHandler, build_opener

from websockets.sync.client import connect


class DevTools:
    def __init__(self, ws):
        self.ws = ws
        self.seq = 0

    def call(self, method, *, timeout=15, **params):
        self.seq += 1
        self.ws.send(json.dumps({'id': self.seq, 'method': method, 'params': params}))
        while True:
            response = json.loads(self.ws.recv(timeout=timeout))
            if response.get('id') == self.seq:
                break
        if 'error' in response:
            raise RuntimeError(f'Browser operation failed: {method}')
        return response['result']

    def js(self, expression, timeout=15):
        result = self.call('Runtime.evaluate', timeout=timeout, expression=expression, awaitPromise=True, returnByValue=True)
        if 'exceptionDetails' in result:
            raise RuntimeError('Test script failed in the viewer')
        return result['result'].get('value')


def wait_for(action, seconds, failure):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if result := action():
            return result
        time.sleep(0.1)
    raise RuntimeError(failure)


def viewer_endpoint(port, page_name='ard.html'):
    try:
        opener = build_opener(ProxyHandler({}))
        with opener.open(f'http://127.0.0.1:{port}/json/list', timeout=0.5) as response:
            pages = json.load(response)
    except OSError:
        return None
    return next((page['webSocketDebuggerUrl'] for page in pages if f'/{page_name}?' in page['url']), None)


def open_viewer(dev, credentials, mode):
    wait_for(lambda: dev.js("!!document.querySelector('#noVNC_credentials_dlg.noVNC_open')"), 30,
             'The legacy viewer did not show its login prompt')
    dev.js(f"""(() => {{
      const [username, password] = {json.dumps(credentials)};
      document.getElementById('noVNC_username_input').value = username;
      document.getElementById('noVNC_password_input').value = password;
      document.getElementById('noVNC_credentials_button').click();
    }})()""")
    dev.js("""import('./noVNC/app/ui.js').then(module => {
      window.ardBenchUi = module.default;
      window.ardBenchHpEvents = [];
      module.default.rfb.addEventListener('ardhpstate', event => {
        const { state, reason, failure, video } = event.detail;
        const media = video ? (({ width, height, stripes, codec }) => ({ width, height, stripes, codec }))(video) : null;
        window.ardBenchHpEvents.push({ state, reason, failure, video: media });
      });
    })""")
    wait_for(lambda: dev.js("!!document.querySelector('#noVNC_ard_type_dlg.noVNC_open')"), 30,
             'The legacy viewer did not reach its session choice')
    dev.js("document.querySelector('input[name=ard_display][value=virtual]').click()")
    if mode == 'highperf':
        wait_for(lambda: dev.js("!document.querySelector('input[name=ard_quality][value=highperf]').disabled"), 6,
                 'The legacy viewer did not enable High Performance')
    mode_state = dev.js(f"""(() => {{
      const input = document.querySelector('input[name=ard_quality][value={mode}]');
      if (input.disabled) return false;
      input.checked = true;
      input.dispatchEvent(new Event('change', {{ bubbles: true }}));
      return input.checked;
    }})()""")
    if not mode_state:
        raise RuntimeError('This Mac did not offer the requested legacy virtual display mode')
    dev.js("document.getElementById('noVNC_ard_type_continue').click()")
    wait_for(lambda: dev.js("document.documentElement.classList.contains('noVNC_connected')"), 35,
             'The legacy viewer did not connect')
    wait_for(lambda: dev.js("!!window.ardBenchUi.rfb?._ardEncryptionEnabled"), 12,
             'The legacy viewer did not enable session encryption')


def run(binary, mode, scenario, quality=None):
    from mac_fixture import credential_file, saved_mac
    credentials_file = credential_file()
    credentials = credentials_file.read_text(encoding='utf-8-sig').splitlines()
    if len(credentials) != 2 or not all(credentials):
        raise RuntimeError('The test credential file must contain a username and a password')
    target = saved_mac()

    with socket.socket() as port_probe:
        port_probe.bind(('127.0.0.1', 0))
        port = port_probe.getsockname()[1]

    with tempfile.TemporaryDirectory(prefix='arp-legacy-qa-', ignore_cleanup_errors=True) as profile:
        env = os.environ.copy()
        env['WEBVIEW2_USER_DATA_FOLDER'] = profile
        env['WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS'] = f'--remote-debugging-port={port} --remote-debugging-address=127.0.0.1'
        process = subprocess.Popen([str(binary), '--host', target['Host'], '--port', str(target['Port'])],
                                   cwd=binary.parent, env=env)
        try:
            endpoint = wait_for(lambda: viewer_endpoint(port), 30, 'The legacy test viewer did not start')
            with connect(endpoint, proxy=None, max_size=25 * 1024 * 1024) as ws:
                dev = DevTools(ws)
                start = time.perf_counter()
                open_viewer(dev, credentials, mode)
                print(json.dumps({'loginUntilEncryptedMs': round((time.perf_counter() - start) * 1000)}), flush=True)
                if quality:
                    dev.js(f'window.ardBenchUi.rfb.ardQualityPreset = {json.dumps(quality)}')
                    wait_for(lambda: dev.js('window.ardBenchUi.rfb.ardQualityPreset') == quality, 3,
                             'The legacy viewer did not apply the requested standard color mode')
                scenario(dev, process, target)
        finally:
            process.terminate()
            process.wait(timeout=10)
            time.sleep(1)


def probe(dev, _process, _target):
    time.sleep(3)
    result = dev.js("""(() => {
      const rfb = window.ardBenchUi.rfb;
      if (!rfb) return { connected: false, hpEvents: window.ardBenchHpEvents };
      return {
        connected: window.ardBenchUi.connected,
        encrypted: rfb._ardEncryptionEnabled,
        mode: rfb.ardOnVirtualDisplay() ? 'virtual' : 'shared',
        quality: rfb.ardQualityPreset,
        hpState: rfb._ardHp?._state ?? null,
        hpEvents: window.ardBenchHpEvents,
        sessionType: rfb._ardSessionType,
        virtualLogin: rfb._ardVirtualLogin,
        displayInfoReceived: rfb._ardDisplayInfo2Seen,
        framebuffer: [rfb._fbWidth, rfb._fbHeight],
        viewport: [innerWidth, innerHeight, devicePixelRatio],
        canvas: [...document.querySelectorAll('canvas')].map(c => [c.width, c.height]),
      };
    })()""")
    print(json.dumps(result), flush=True)


def key(dev, *keysyms):
    dev.js(f"""(() => {{
      const rfb = window.ardBenchUi.rfb;
      const keys = {json.dumps(keysyms)};
      for (const key of keys) rfb.sendKey(key, '', true);
      for (const key of keys.reverse()) rfb.sendKey(key, '', false);
    }})()""")


def fixture_probe(dev, process, target):
    from mac_fixture import mac_fixture
    from process_resources import difference, snapshot
    probe(dev, process, target)
    with mac_fixture():
        time.sleep(1.5)
        check_fixture = """(() => {
          const source = window.ardBenchUi.rfb._canvas;
          const canvas = document.createElement('canvas');
          canvas.width = 384;
          canvas.height = 216;
          const context = canvas.getContext('2d', { willReadFrequently: true });
          context.imageSmoothingEnabled = false;
          context.drawImage(source, 0, 0, canvas.width, canvas.height);
          const { data } = context.getImageData(0, 0, canvas.width, canvas.height);
          let purple = 0, teal = 0;
          for (let i = 0; i < data.length; i += 4) {
            const [r,g,b] = [data[i],data[i+1],data[i+2]];
            if (Math.abs(r - 112) + Math.abs(g - 79) + Math.abs(b - 145) < 25) purple++;
            if (r > 110 && r < 175 && g > 222 && b > 181 && b < 235) teal++;
          }
          return purple > 175 && teal > 25;
        })()"""
        wait_for(lambda: dev.js(check_fixture), 14, 'The Mac did not show the disposable visual fixture')
        try:
            print(json.dumps({'macSafariFixtureLoaded': True}), flush=True)
            source = Path(__file__).with_name('canvas_metrics.js').read_text(encoding='utf-8')
            for scenario in ('clarity', 'keys', 'motion', 'mouse'):
                dev.js(f'window.ardBenchScenario = {json.dumps(scenario)}')
                if scenario == 'motion':
                    dev.js("""(() => {
                      const rfb = window.ardBenchUi.rfb;
                      window.ardBenchRectangles = {};
                      window.ardBenchHandleRect = rfb._handleRect;
                      rfb._handleRect = function () {
                        const encoding = this._FBU.encoding;
                        const done = window.ardBenchHandleRect.call(this);
                        if (done && [0, 1, 2, 5, 6, 16, 1002, 1011].includes(encoding)) {
                          window.ardBenchRectangles[encoding] = (window.ardBenchRectangles[encoding] || 0) + 1;
                        }
                        return done;
                      };
                    })()""")
                before = snapshot(process.pid) if scenario == 'motion' else None
                print(json.dumps({scenario: dev.js(source)}), flush=True)
                if before:
                    print(json.dumps({'motionResources': difference(before, snapshot(process.pid))}), flush=True)
                    rectangles = dev.js("""(() => {
                      window.ardBenchUi.rfb._handleRect = window.ardBenchHandleRect;
                      return window.ardBenchRectangles;
                    })()""")
                    print(json.dumps({'framebufferEncodings': rectangles}), flush=True)
        finally:
            key(dev, 0xffeb, ord('w'))


if __name__ == '__main__':
    arg_parser = argparse.ArgumentParser(description=__doc__)
    arg_parser.add_argument('--mode', choices=['standard', 'highperf'], default='standard')
    arg_parser.add_argument('--quality', choices=['adaptive', 'millions'])
    arg_parser.add_argument('--exe', type=Path, default=Path('old/out/MirraWin-x64/MirraWin.exe'))
    arg_parser.add_argument('--fixture', action='store_true')
    options = arg_parser.parse_args()
    if options.quality and options.mode != 'standard':
        arg_parser.error('--quality only applies to standard mode')
    try:
        run(options.exe.resolve(strict=True), options.mode, fixture_probe if options.fixture else probe, options.quality)
    except (RuntimeError, OSError, TimeoutError) as error:
        if isinstance(error, RuntimeError):
            raise SystemExit(str(error))
        raise SystemExit(f'Legacy session failed with {type(error).__name__}')
