"""Check for full-color RFB pixels alongside an already isolated ARD virtual screen."""

import argparse
import json
from pathlib import Path
import time

from hp_seams import INSTALL
from legacy_session import wait_for
from mac_fixture import mac_native_fixture
from studio_display import snapshot, studio_release_hash, viewer


PROBE = """(async ()=>{
    const {default:ui}=await import('./noVNC/app/ui.js');
    const {default:RFB}=await import('./noVNC/core/rfb.js');
    const {encodings:encoding}=await import('./noVNC/core/encodings.js');
    const r=ui.rfb, sock=r._sock, hp=r._ardHp;
    const originalHandle=r._handleRect;
    const choices=[encoding.encodingZRLE,encoding.encodingZlib,encoding.encodingRaw];
    const flags=[1010,1110];
    let original=[], received=[];
    const save=RFB.messages.clientEncodings;
    if(!qaSeams.guard() || !r.ardOnVirtualDisplay() || !r.viewOnly || !r._ardEncryptionEnabled)
        throw Error('The verified AppKit virtual screen is required');
    try {
        RFB.messages.clientEncodings=(socket,list)=>{if(socket===sock)original=list.slice();};
        r._sendEncodings();
    } finally {RFB.messages.clientEncodings=save;}
    if(!flags.every(value=>original.includes(value)))throw Error('The verified session did not keep HP negotiation');

    const state=()=>{
        const rect=r._canvas.getBoundingClientRect();
        const p=r._pointerOffset(rect.left+rect.width/3,rect.top+rect.height/3);
        return {connected:!!ui.connected, encrypted:!!r._ardEncryptionEnabled, sameSession:r._ardHp===hp,
            virtualDisplay:r.ardOnVirtualDisplay(), viewOnly:r.viewOnly, media:[hp.video?.width,hp.video?.height],
            framebuffer:[r._fbWidth,r._fbHeight], hpState:hp.state, decoded:hp._sink?.stats?.decoded??null,
            pointer:r._pointerPosition(p.x,p.y)};
    };
    r._handleRect=function(){
        const {encoding:e,x,y,width,height}=this._FBU;
        const result=originalHandle.call(this);
        if(result && received.length<160)received.push({encoding:e,x,y,width,height});
        return result;
    };
    function request(keepHp) {
        if(!qaSeams.guard() || !r.ardOnVirtualDisplay() || !r.viewOnly || !r._ardEncryptionEnabled)
            throw Error('The synthetic source is no longer verified');
        received=[];
        // H.264 remains negotiated in the first attempt. Drop only the two
        // HP markers for the optional second attempt. Keep metadata encodings.
        const data=new Set([0,1,2,5,6,16,1000,1001,1002,1011]);
        const extra=original.filter(e=>!data.has(e)&&!flags.includes(e));
        const chosen=[...(keepHp?[1010]:[]),...choices,...extra,...(keepHp?[1110]:[])];
        RFB.messages.clientEncodings(sock,chosen);
        const quiet=sock._ardHpQuiet;
        try {
            sock._ardHpQuiet=false;
            RFB.messages.fbUpdateRequest(sock,false,0,0,r._fbWidth,r._fbHeight);
        } finally {sock._ardHpQuiet=quiet;}
        return {state:state(),advertised:chosen};
    }
    function readback() {
        if(!r.ardOnVirtualDisplay() || !r.viewOnly || !r._ardEncryptionEnabled || !ui.connected ||
            !received.some(rect=>choices.includes(rect.encoding)))return null;
        const canvas=r._canvas,w=canvas.width,h=canvas.height;
        const target=Object.assign(document.createElement('canvas'),{width:192,height:h});
        const g=target.getContext('2d',{willReadFrequently:true});
        if(!qaSeams.fixtureMarker(canvas)) return {canvas:[w,h],markerVerified:false};
        g.drawImage(canvas,w-216,0,192,h,0,0,192,h);
        const data=g.getImageData(0,0,192,h).data;
        function row(y) {
            let gray=0;
            for(let bit=0;bit<12;bit++)if(data[(y*192+bit*16+7)*4]>147)gray|=1<<bit;
            let n=0;for(;gray;gray>>=1)n^=gray;return n;
        }
        const rows=Array.from({length:h},(_,y)=>row(y));
        const incorrect=rows.filter((n,y)=>n!==y).length;
        return {canvas:[w,h],markerVerified:true,incorrectRows:incorrect};
    }
    window.qaHpLossless={request,read:()=>({state:state(),received:received.slice(),pixelEncodings:choices,
        readback:readback()}),restore:()=>{
        r._handleRect=originalHandle;
        if(ui.connected&&r.ardOnVirtualDisplay())RFB.messages.clientEncodings(sock,original);
    }};
})()"""


def run(exe, retry_standard):
    report = {'sha256':studio_release_hash(exe),'clipboardSync':False,'pixelsSaved':False,'attempts':[]}
    with viewer('highperf','4k',mute_audio=True,executable=exe) as (dev,_):
        wait_for(lambda:snapshot(dev)['streaming'],25,'The isolated high-performance session did not stream')
        with mac_native_fixture(lifetime=25,workload='seam-probe',dev=dev,passive_front=True) as fixture:
            report['isolationAudit'] = fixture.audit
            report['viewer'] = dev.js(INSTALL)
            report['macScreen'] = fixture.scale_screen()
            if report['viewer']['media'] != [3840,2160] or report['macScreen']['logicalPoints'] != [3840,2160]:
                raise RuntimeError('The one-to-one virtual screen did not negotiate 4K')
            wait_for(lambda:fixture.geometry()['onScreen']==1 and dev.js('qaSeams.guard()'),8,
                     'The virtual display did not show the dedicated AppKit fixture')
            dev.js(PROBE)
            try:
                for flags in (True,False) if retry_standard else (True,):
                    request = dev.js(f'qaHpLossless.request({json.dumps(flags)})')
                    time.sleep(3)
                    answer = dev.js('qaHpLossless.read()')
                    report['attempts'].append({'retainedHpFlags':flags,'request':request,'answer':answer})
                    if (answer['readback'] or not answer['state']['connected'] or
                            not answer['state']['virtualDisplay'] or not dev.js('qaSeams.guard()')):
                        break
            finally:
                dev.js('qaHpLossless.restore()')
    return report


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe',type=Path,required=True)
    parser.add_argument('--report',type=Path,required=True)
    parser.add_argument('--retry-without-hp',action='store_true')
    args = parser.parse_args()
    output=json.dumps(run(args.exe,args.retry_without_hp),indent=2)+'\n'
    args.report.write_text(output,encoding='utf-8')
    print(output)
