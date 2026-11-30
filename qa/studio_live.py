"""Measure negotiated high-performance states on the provided Mac, never recording pixels or credentials."""
import argparse,hashlib,json,os,socket,subprocess,tempfile,time
from pathlib import Path
from urllib.request import build_opener,ProxyHandler
from websockets.sync.client import connect
from app_executable import app_executable, studio_command
from legacy_session import DevTools,wait_for
from mac_fixture import credential_file,saved_mac


def run(codec,seconds,size,workload,console,report,appkit,executable,fullscreen,
        appkit_workload='pattern',active_office=False):
    target=saved_mac()
    creds=credential_file().read_text(encoding='utf-8-sig').splitlines()
    with socket.socket() as tmp:
        tmp.bind(('127.0.0.1',0));debug=tmp.getsockname()[1]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as data:
        scratch=Path(data)
        test_binary=app_executable(executable)
        build_digest=hashlib.sha256(test_binary.read_bytes()).hexdigest()
        env={**os.environ,'WEBVIEW2_USER_DATA_FOLDER':str(scratch/'profile'),'WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS':f'--remote-debugging-port={debug} --remote-debugging-address=127.0.0.1'}
        child=subprocess.Popen([*studio_command(test_binary),'--host',target['Host'],'--port',str(target['Port']),'--clipboard','0'],env=env)
        http=build_opener(ProxyHandler({}))
        try:
            def page():
                try:
                    with http.open(f'http://127.0.0.1:{debug}/json/list',timeout=.5) as r:
                        return next((p for p in json.load(r) if '/start.html?' in p['url']),None)
                except OSError:return None
            page=wait_for(page,15,'Advanced window was unavailable')
            with connect(page['webSocketDebuggerUrl'], proxy=None, max_size=8 * 1024 * 1024) as ws:
                dev=DevTools(ws)
                if fullscreen:
                    dev.js("window.ipc.postMessage('fullscreen')")
                    time.sleep(.5)
                dev.js("document.querySelector('#density').value="+json.dumps(size)+";document.querySelector('#start .primary').click()")
                wait_for(lambda:dev.js("!!document.querySelector('#noVNC_credentials_dlg.noVNC_open')"),20,'No login prompt')
                dev.js("""(async()=>{
                    const {default:UI}=await import('./noVNC/app/ui.js');
                    const {VideoSink}=await import('./ard/hp/video-sink.js');
                    const {VideoAssembler}=await import('./ard/hp/rtp-video.js');
                    const pushRtp=VideoAssembler.prototype.push;
                    window.arpRtpTrace=[]; window.arpRtpTraceByKey=new Map();window.arpRtpTraceByDon=new Map();
                    window.arpCaptureRtp=()=>{window.arpRtpTrace=[];window.arpRtpTraceByKey.clear();window.arpRtpTraceByDon.clear();window.arpRtpTraceStart=performance.now();};
                    VideoAssembler.prototype.push=function(rtp,now){
                        const time=performance.now();
                        if(window.arpRtpTrace.length<128 && time-window.arpRtpTraceStart<350 && rtp.extension?.length===8){
                            const stripe=(rtp.ssrc-this._baseSsrc)>>>0;
                            const frame=(rtp.extension[6]<<8)|rtp.extension[7];
                            const key=`${stripe}:${frame}`;
                            if(stripe<16&&!window.arpRtpTraceByKey.has(key)){
                                const sample={offsetMs:Math.round((time-window.arpRtpTraceStart)*10)/10,stripe,frame,ssrc:rtp.ssrc,timestamp:rtp.timestamp};
                                window.arpRtpTraceByKey.set(key,sample);window.arpRtpTrace.push(sample);
                            }
                        }
                        return pushRtp.call(this,rtp,now);
                    };
                    const collect=VideoAssembler.prototype._collect;
                    window.packets=[];window.assembler=null;window.packetsPerStripe=[];
                    VideoAssembler.prototype._collect=function(ssrc,seq,ext,buf,now){
                        window.assembler=this;
                        const stripe=(ssrc-this._baseSsrc)>>>0;
                        if(stripe<16)window.packetsPerStripe[stripe]=(window.packetsPerStripe[stripe]??0)+1;
                        if(packets.length<32 && (packets.length<4 || (buf[0]&0x80) || (buf[1]&0x80))){
                            packets.push({stripe:ssrc-this._baseSsrc,seq,parts:ext[4]*256+ext[5],frame:ext[6]*256+ext[7],type:buf[0]&31,param:!!(buf[0]&128),fragmentType:buf[1]&31});
                        }
                        return collect.call(this,ssrc,seq,ext,buf,now);
                    };
                    window.samples=[];window.hpEvents=[];window.testUI=UI;window.completed=0;window.stripeTimes=[];window.decodedPerStripe=[];
                    const stripes=Object.assign(document.createElement('canvas'), {width:375,height:2});
                    const markerContext=stripes.getContext('2d',{willReadFrequently:true});
                    const readDecodedMarkers=(frame,stripe)=>{
                        const shift=stripe*(540-frame.displayHeight);
                        markerContext.drawImage(frame,0,246+shift,375,1,0,0,375,1);
                        markerContext.drawImage(frame,0,284+shift,375,1,0,1,375,1);
                        const {data}=markerContext.getImageData(0,0,375,2);
                        return [0,375].map(row=>{
                            let result=0;
                            for(let bit=0;bit<16;bit++){
                                const at=(row+40+bit*21)*4;
                                if(data[at]+data[at+1]+data[at+2]>440) result|=1<<bit;
                            }
                            return result;
                        });
                    };
                    const paint=VideoSink.prototype._paint;
                    VideoSink.prototype._paint=function(frame){
                        const stripe=this._stripeOf.get(frame.timestamp);
                        const traced=window.arpRtpTraceByDon.get(frame.timestamp);
                        if(traced&&window.arpHpAppKit&&frame.displayWidth===3840&&traced.stripe<4){
                            traced.decodeReadyOffsetMs=Math.round((performance.now()-window.arpRtpTraceStart)*10)/10;
                            traced.decodedCounters=readDecodedMarkers(frame,traced.stripe);
                        }
                        if(Number.isInteger(stripe)&&stripe<16)window.decodedPerStripe[stripe]=(window.decodedPerStripe[stripe]??0)+1;
                        if(stripe===0){window.completed++;if(window.stripeTimes.length<12000)window.stripeTimes.push(performance.now());}
                        return paint.call(this,frame);
                    };
                    const original=VideoSink.prototype.push;
                    VideoSink.prototype.push=function(pic){
                        const traced=window.arpRtpTraceByKey.get(`${pic.stripe}:${pic.frame}`);
                        if(traced){traced.don=pic.don;window.arpRtpTraceByDon.set(pic.don,traced);}
                        if(samples.length<8){
                            const units=[];const d=pic.data;
                            for(let i=0;i<d.length-3;i++)if(!d[i]&&!d[i+1]&&d[i+2]===1)units.push(d[i+3]&31);
                            samples.push({stripe:pic.stripe,key:pic.key,units:units.slice(0,24)});
                        }
                        return original.call(this,pic);
                    };
                    UI.rfb.addEventListener('ardhpstate',({detail:d})=>hpEvents.push({state:d.state,reason:d.reason,failure:d.failure,
                        codec:d.video?.codec,width:d.video?.width,height:d.video?.height,stripes:d.video?.stripes,
                        pictures:d.stats?.pictures,packets:d.stats?.videoPackets,audioPackets:d.stats?.audioPackets}));
                })()""")
                dev.js("(()=>{const v="+json.dumps(creds)+";document.querySelector('#noVNC_username_input').value=v[0];document.querySelector('#noVNC_password_input').value=v[1];document.querySelector('#noVNC_credentials_button').click()})()")
                wait_for(lambda:dev.js("!!document.querySelector('#noVNC_ard_type_dlg.noVNC_open')"),25,'No session picker')
                dev.js("document.querySelector('input[name=ard_display][value=virtual]').click()")
                wait_for(lambda:dev.js("!document.querySelector('input[name=ard_quality][value=highperf]').disabled"),8,'High performance unavailable')
                available=dev.js("[...document.querySelector('#noVNC_ard_type_codec').options].filter(o=>!o.disabled).map(o=>o.value)")
                if codec not in available:raise RuntimeError('Unavailable codec; supported modes '+str(available))
                dev.js("document.querySelector('input[name=ard_quality][value=highperf]').click();const c=document.querySelector('#noVNC_ard_type_codec');c.value="+json.dumps(codec)+";c.dispatchEvent(new Event('change',{bubbles:true}));document.querySelector('#noVNC_ard_type_continue').click()")
                asset_hashes=dev.js("""(async()=>Object.fromEntries(await Promise.all(['video-sink.js','rtp-video.js'].map(async name=>{
                    const bytes=await (await fetch('./ard/hp/'+name)).arrayBuffer();
                    const result=new Uint8Array(await crypto.subtle.digest('SHA-256',bytes));
                    return [name,Array.from(result,b=>b.toString(16).padStart(2,'0')).join('')];
                }))))()""")
                expected_assets={name:hashlib.sha256((Path('vendor/viewer/ard/hp')/name).read_bytes()).hexdigest() for name in asset_hashes}
                time.sleep(seconds)
                visual=None
                if workload:
                    from hp_workload import run_hp_workload, workload_failures
                    try:
                        visual=run_hp_workload(dev,pid=child.pid,seconds=workload,remote_safari=not console,
                                               appkit=appkit,appkit_workload=appkit_workload,active_office=active_office)
                        visual.pop('samples',None)
                        visual.pop('fullMatches',None)
                    except RuntimeError as e:
                        visual={'state':'fixture-unavailable','detail':str(e)}
                else:
                    dev.js('window.arpCaptureRtp()')
                    time.sleep(.5)
                state=dev.js("""(()=>{const r=testUI.rfb,h=r?._ardHp;
                    return {encrypted:!!r?._ardEncryptionEnabled,hpActive:!!r?.ardHighPerformanceActive,
                    codec:h?.video?.codec,width:h?.video?.width,height:h?.video?.height,stripes:h?.video?.stripes,
                    state:h?.state,packets:h?.stats?.videoPackets,pictures:h?.stats?.pictures,audioPackets:h?.stats?.audioPackets,
                    sink:h?._sink?.stats,audioReady:!!h?._audio,events:hpEvents,sampleNalTypes:samples,
                    assembly:window.assembler?.stats,packetHeaders:window.packets,rtpTiming:window.arpRtpTrace};})()""")
                intervals=dev.js("({stripe0:completed,times:stripeTimes})");times=intervals.pop('times')
                intervals['stripe0Rate']=(round((len(times)-1)*1000/(times[-1]-times[0]),2) if len(times)>1 else None)
                summary={'buildSha256':build_digest,'assetSha256':asset_hashes,'assetMatchesWorkspace':asset_hashes==expected_assets,'requested':codec,'requestedSize':size,'clipboardSync':False,'available':available,'sampleSeconds':seconds,'stripeTiming':intervals,'visual':visual,**state}
                summary.pop('packetHeaders',None)
                failures = workload_failures(visual, state, workload) if workload else []
                if workload:
                    summary.update(workloadSeconds=workload, workloadPassed=not failures, workloadFailures=failures)
                if report:
                    report.parent.mkdir(parents=True,exist_ok=True)
                    report.write_text(json.dumps(summary,indent=2,ensure_ascii=False),encoding='utf8')
                brief={k:v for k,v in summary.items() if k!='rtpTiming'}
                print(json.dumps({**brief,'rtpTimingSamples':len(summary['rtpTiming'])},ensure_ascii=False))
                dev.js("window.ipc.postMessage('close')")
            child.wait(8)
            if failures:
                raise RuntimeError(' '.join(failures) + ' See the saved report.')
        finally:
            if child.poll() is None:child.terminate();child.wait()
            time.sleep(.5)

if __name__=='__main__':
    args=argparse.ArgumentParser();args.add_argument('--codec',choices=['auto','h264','hevc'],default='auto');args.add_argument('--seconds',type=int,default=10)
    args.add_argument('--size',choices=['auto','physical','retina','4k'])
    args.add_argument('--workload',type=int,default=0);args.add_argument('--console-fixture',action='store_true')
    args.add_argument('--appkit-fixture',action='store_true')
    args.add_argument('--appkit-workload',choices=['pattern','office'],default='pattern',
                      help='Use the AppKit pattern or cached scrolling office workload')
    args.add_argument('--active-office', action='store_true',
                      help='Select editor rows in the dedicated 4K office fixture over normal ARD input')
    args.add_argument('--exe',type=Path)
    args.add_argument('--client-fullscreen',action='store_true')
    args.add_argument('--report',type=Path)
    opt=args.parse_args()
    appkit=opt.appkit_fixture or opt.appkit_workload=='office' or opt.active_office
    size = opt.size or ('4k' if opt.active_office else 'physical')
    workload = opt.workload or (600 if opt.active_office else 0)
    if opt.active_office and (size != '4k' or workload < 6 or opt.console_fixture):
        args.error('--active-office requires 4K, at least six seconds, and the dedicated AppKit fixture')
    run(opt.codec,opt.seconds,size,workload,opt.console_fixture,opt.report,appkit,opt.exe,opt.client_fullscreen,
        'office' if opt.active_office else opt.appkit_workload,opt.active_office)
