"""Probe the existing read-only Standard virtual session with full-color encoding."""

import argparse
import json
from pathlib import Path

from legacy_session import wait_for
from mac_fixture import mac_native_fixture
from studio_display import studio_release_hash, viewer


SETUP = """(async()=>{
    const {default:ui}=await import('./noVNC/app/ui.js');
    const r=ui.rfb;
    if(!ui.connected || !r?._ardEncryptionEnabled) return null;
    const mode={sessionType:r._ardSessionType??null,sessionSelectNeeded:!!r._ardSessionSelectNeeded,
        requestedVirtualLogin:r._ardVirtualLogin,virtualDisplayAsked:!!r._ardVirtualDisplayAsked,
        virtualDisplay:!!r.ardOnVirtualDisplay(),highPerformance:!!r._ardHp,readOnly:!!r.viewOnly,
        clipboardDisabled:new URLSearchParams(location.search).get('deskClipboard')==='0'};
    if(mode.sessionType!==2 || !mode.virtualDisplay || mode.highPerformance || !mode.readOnly || !mode.clipboardDisabled)
        return {...mode,isolated:false};
    const encodings={}, handler=r._handleRect;
    r._handleRect=function(){
        const encoding=this._FBU.encoding;
        const result=handler.call(this);
        if(result && encoding>=0)encodings[encoding]=(encodings[encoding]??0)+1;
        return result;
    };
    r.ardQualityPreset='millions';
    const readback=()=>{
        const canvas=r._canvas, w=canvas.width, h=canvas.height;
        const c=document.createElement('canvas'); c.width=192; c.height=h;
        const g=c.getContext('2d',{willReadFrequently:true});
        g.drawImage(canvas,w-216,0,192,h,0,0,192,h);
        const rgba=g.getImageData(0,0,192,h).data;
        const rows=Array.from({length:h},(_,y)=>{
            let gray=0;
            for(let i=0;i<12;i++)if(rgba[(y*192+i*16+7)*4]>147)gray|=1<<i;
            let n=0;for(;gray;gray>>=1)n^=gray;return n;
        });
        g.drawImage(canvas,500,12,1,1,0,0,1,1);
        const [mr,mg,mb]=g.getImageData(0,0,1,1).data;
        if(mr<185 || mb<100 || mr-mg<70 || mb-mg<48 || rows[h-15]!==h-15) return null;
        const sample=(x,y)=>{
            g.drawImage(canvas,x,y,1,1,0,0,1,1);
            return Array.from(g.getImageData(0,0,1,1).data).slice(0,3);
        };
        const zones=[w-700,w-310,...Array.from({length:4},(_,i)=>w-609+i*62)];
        const seams=[.25,.5,.75].map(ratio=>{
            const y=Math.floor(ratio*h);
            return {y,sourceRows:rows.slice(y-4,y+5),colors:zones.map(x=>[sample(x,y-1),sample(x,y)])};
        });
        return {onlyRead:true,sessionType:r._ardSessionType,preset:r.ardQualityPreset,
            framebuffer:[r._fbWidth,r._fbHeight],targetCanvas:[w,h],
            displays:r._ardDisplays?.map(({w,h,scale})=>[w,h,scale]),encodings,
            incorrectRows:rows.filter((row,y)=>row!==y).length,seams};
    };
    window.qaLosslessVirtual=readback;
    return {...mode,isolated:true,preset:r.ardQualityPreset};
})()"""


def run(exe):
    report = {'sha256':studio_release_hash(exe), 'clipboardSync':False, 'systemPixelsSaved':False}
    with viewer('virtual','4k',mute_audio=True,executable=exe) as (dev, _):
        try:
            report['connectedMode'] = wait_for(lambda:dev.js(SETUP),20,
                                               'The Standard virtual session did not connect')
        except RuntimeError:
            report['reason'] = 'Unable to confirm an encrypted, isolated Standard virtual session; no Mac fixture sent.'
            return report
        if not report['connectedMode']['isolated']:
            report['reason'] = 'The server did not confirm isolated Standard virtual mode; no Mac fixture or input sent.'
            return report
        try:
            with mac_native_fixture(lifetime=22,workload='seam-probe',dev=dev) as fixture:
                report['actualMacDisplay'] = fixture.scale_screen()
                report['static'] = wait_for(lambda:dev.js('qaLosslessVirtual()'),7,
                                            'The virtual framebuffer did not contain the synthetic guard')
                fixture.seam_motion(True)
                report['motion'] = wait_for(lambda:dev.js('qaLosslessVirtual()'),4,
                                            'The virtual framebuffer did not retain the synthetic guard')
        except RuntimeError as error:
            report['reason'] = str(error)
        else:
            report['passed'] = (report['static']['incorrectRows']==0 and report['motion']['incorrectRows']==0 and
                                report['static']['preset']=='millions' and bool(report['static']['encodings'].get('16')))
    return report


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe',type=Path,required=True)
    parser.add_argument('--report',type=Path,required=True)
    args=parser.parse_args()
    output=json.dumps(run(args.exe),indent=2)+'\n'
    args.report.write_text(output,encoding='utf-8')
    print(output)
