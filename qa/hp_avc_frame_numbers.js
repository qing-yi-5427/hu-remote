// Only picture identifiers and parameter-set metadata leave the test viewer.
async ({config, chunks, media, sourceIsVisible}) => {
    const {splitAnnexB}=await import('./ard/hp/hevc.js');
    const sps=new Map(), pps=new Map(), pictures=[];
    function reader(nal) {
        const bytes=[];
        let zeroes=0, offset=0;
        for(const value of nal.subarray(1,4096)) {
            if(zeroes===2 && value===3) {zeroes=0; continue;}
            bytes.push(value);
            zeroes=value===0 ? zeroes+1 : 0;
        }
        function bits(n) {
            if(offset+n>bytes.length*8) throw Error('Insufficient slice header');
            let value=0;
            while(n-- > 0) {
                value=2*value+((bytes[offset>>3]>>(7-offset%8))&1);
                offset++;
            }
            return value;
        }
        function ue() {
            let n=0;
            while(!bits(1)) if(++n>30) throw Error('Invalid header');
            return 2**n-1+bits(n);
        }
        function se() {const u=ue();return u%2?(u+1)/2:-u/2;}
        return {bits,ue,se};
    }
    for(const c of chunks) {
        let firstSlice;
        for(const n of splitAnnexB(c.data)) {
            const type=n[0]&31, r=reader(n);
            if(type===7) {
                const profile=r.bits(8);
                r.bits(16);
                const id=r.ue();
                let separatePlanes=false;
                if([44,83,86,100,110,118,122,128,134,135,138,139,144,244].includes(profile)) {
                    const chroma=r.ue();
                    separatePlanes=chroma===3 && !!r.bits(1);
                    r.ue(); r.ue(); r.bits(1);
                    if(r.bits(1)) {
                        for(let i=0;i<(chroma===3?12:8);i++) if(r.bits(1)) {
                            let last=8,next=8;
                            for(let j=0;j<(i<6?16:64);j++) {
                                if(next) next=(last+r.se()+256)%256;
                                last=next||last;
                            }
                        }
                    }
                }
                const frameNumBits=r.ue()+4, pocType=r.ue();
                if(pocType===0) r.ue();
                if(pocType===1) {
                    r.bits(1); r.se(); r.se();
                    const cycle=r.ue();
                    for(let i=0;i<cycle;i++) r.se();
                }
                const maxReferences=r.ue(), allowsGaps=Boolean(r.bits(1));
                if(frameNumBits>16) throw Error('Unsupported frame number width');
                sps.set(id,{id,profile,separatePlanes,frameNumBits,pocType,maxReferences,allowsGaps});
            } else if(type===8) {
                const ppsId=r.ue(); pps.set(ppsId,r.ue());
            } else if(!firstSlice && (type===5 || type===1)) {
                r.ue();
                const kind=['P','B','I','SP','SI'][r.ue()%5], ppsId=r.ue(), spsId=pps.get(ppsId);
                const meta=sps.get(spsId);
                if(!meta) throw Error('Unknown parameter set');
                if(meta.separatePlanes) r.bits(2);
                firstSlice={kind,ppsId,spsId,reference:(n[0]>>5)&3,idr:type===5,frameNum:r.bits(meta.frameNumBits)};
            }
        }
        if(firstSlice) pictures.push({capture:c.captureId,stripe:c.stripe,don:c.timestamp,...firstSlice});
    }
    if(!sourceIsVisible()) throw Error('Fixture changed during frame inspection');
    return {state:'compared',codec:config.codec,media,sps:[...sps.values()],pictures};
}
