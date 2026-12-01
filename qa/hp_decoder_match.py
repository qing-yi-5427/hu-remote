"""Compare two WebCodecs acceleration preferences on the same fixture chunks."""

import argparse
import json
from pathlib import Path
import time

import win32gui

from hp_seams import INSTALL
from legacy_session import wait_for
from mac_fixture import mac_native_fixture
from studio_display import snapshot, studio_release_hash, viewer, window_handle


TAP = """(async () => {
    const {default:ui}=await import('./noVNC/app/ui.js');
    const originalDecoder=ui.rfb._ardHp._sink._decoder;
    if(!qaSeams.guard() || !(originalDecoder instanceof VideoDecoder))
        throw Error('The guarded synthetic WebCodecs session was not active');
    const configure=VideoDecoder.prototype.configure, decode=VideoDecoder.prototype.decode;
    const configs=new WeakMap(), chunks=[];
    let chosen, config, bytes=0;
    const restore=()=>{VideoDecoder.prototype.configure=configure;VideoDecoder.prototype.decode=decode;};
    VideoDecoder.prototype.configure=function(cfg){
        configs.set(this,{...cfg});
        return configure.call(this,cfg);
    };
    VideoDecoder.prototype.decode=function(chunk){
        if(this!==originalDecoder && configs.has(this) && chunks.length<20 && bytes<8*1024*1024) {
            if(!chosen && chunk.type==='key') { chosen=this; config=configs.get(this); }
            if(chosen===this) {
                const data=new Uint8Array(chunk.byteLength);
                chunk.copyTo(data);
                chunks.push({data,type:chunk.type,timestamp:chunk.timestamp,duration:chunk.duration??undefined});
                bytes+=data.length;
                if(chunks.length===20) restore();
            }
        }
        return decode.call(this,chunk);
    };
    window.qaDecoderMatch={size:()=>chunks.length,restore, finish:async()=>{
        restore();
        if(chunks.length<8) return {state:'no-independent-key-chain',captured:chunks.length};
        const configurations=await Promise.all(['prefer-hardware','prefer-software'].map(hardwareAcceleration=>
            VideoDecoder.isConfigSupported({...config,hardwareAcceleration})));
        const supported=configurations.map(c=>({requested:c.config.hardwareAcceleration,supported:c.supported}));
        if(supported.some(c=>!c.supported))return {state:'decoder-preference-unavailable',requested:supported,codec:config.codec};
        const subset=[0,1,2,3,4,5,6,7,9,13,20];
        async function replay(configuration) {
            const result=new Map(), formats=new Set(), canvas=document.createElement('canvas');
            canvas.width=176; canvas.height=2*subset.length+1;
            const ctx=canvas.getContext('2d',{willReadFrequently:true});
            let decoderError;
            const decoder=new VideoDecoder({error:e=>{decoderError=e.name;},output:frame=>{
                try {
                    const width=frame.displayWidth,height=frame.displayHeight;
                    const rows=[...subset,Math.floor(height/2),...subset.map(row=>height-1-row)];
                    for(let i=0;i<rows.length;i++)
                        ctx.drawImage(frame,width-704,rows[i],176,1,0,i,176,1);
                    const sample=ctx.getImageData(0,0,canvas.width,canvas.height).data;
                    result.set(frame.timestamp,sample);formats.add(frame.format??'unknown');
                } finally { frame.close(); }
            }});
            try {
                decoder.configure(configuration);
                for(const chunk of chunks) decoder.decode(new EncodedVideoChunk(chunk));
                await decoder.flush();
            } catch(error) { decoderError??=error.name; }
            finally { if(decoder.state!=='closed')decoder.close(); }
            return {result,formats:[...formats],error:decoderError??null};
        }
        const hardware=await replay(configurations[0].config), software=await replay(configurations[1].config);
        const pairs=[];
        for(const [timestamp,left] of hardware.result) {
            const right=software.result.get(timestamp);
            if(!right)continue;
            let total=0,max=0,channelsAtLeast4=0;
            for(let i=0;i<left.length;i++)if(i%4!==3){
                const diff=Math.abs(left[i]-right[i]); max=Math.max(max,diff);total+=diff;
                channelsAtLeast4+=diff>=4;
            }
            pairs.push({timestamp,maxRgbChannelDifference:max,meanRgbChannelDifference:+(total/(left.length*.75)).toFixed(4),channelsAtLeast4});
        }
        return {state:pairs.length?'compared':'decode-replay-unavailable',codec:config.codec,requested:supported,
                chunkCount:chunks.length,hardware:{frames:hardware.result.size,formats:hardware.formats,error:hardware.error},
                software:{frames:software.result.size,formats:software.formats,error:software.error},pairs};
    }};
})()"""


def run(exe):
    with viewer('highperf', 'physical', mute_audio=True, executable=exe) as (dev, pid):
        wait_for(lambda:snapshot(dev)['streaming'], 25, 'The isolated viewer did not stream')
        win32gui.ShowWindow(window_handle(pid).value, 3)
        time.sleep(2)
        with mac_native_fixture(lifetime=45, workload='seam-probe', dev=dev) as fixture:
            state = dev.js(INSTALL)
            wait_for(lambda:dev.js('qaSeams.guard()'), 8, 'The synthetic decoder fixture did not appear')
            if fixture.geometry()['onScreen'] != 1:
                raise RuntimeError('The AppKit fixture was not on screen')
            dev.js(TAP)
            try:
                dev.js("import('./noVNC/app/ui.js').then(({default:ui})=>ui.rfb._ardHp.reoffer())")
                time.sleep(4)
                if fixture.geometry()['onScreen'] != 1:
                    raise RuntimeError('The synthetic AppKit fixture left the display')
                compared = dev.js('qaDecoderMatch.finish()', timeout=12)
            finally:
                dev.js('qaDecoderMatch.restore()')
    return {'buildSha256':studio_release_hash(exe),'viewer':state,'comparison':compared,
            'samplesPersisted':False, 'clipboardSync':False,
            'interpretation':'Preferences request a path. WebCodecs does not prove which backend was selected.'}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    output = json.dumps(run(args.exe),indent=2)+'\n'
    args.report.write_text(output,encoding='utf-8')
    print(output)
