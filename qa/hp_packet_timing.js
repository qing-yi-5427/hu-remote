// Counters only. Capture identifiers and sequence numbers are unwrapped per SSRC.
export function packetTiming(base, count) {
    const stripes = Array.from({length:count}, () => ({
        highSeq:null, highFrame:null, unique:new Set(), frames:new Map(), duplicates:0,
        reordered:0, timestampConflicts:0,
    }));
    const unwrap = (value, previous) => previous === null ? value :
        previous + (((value - previous + 32768) & 65535) - 32768);
    function observe(rtp) {
        const stripe = stripes[(rtp.ssrc-base)>>>0];
        if (!stripe) return;
        const seq = unwrap(rtp.seq, stripe.highSeq);
        if (stripe.unique.has(seq)) {stripe.duplicates++; return;}
        if (stripe.highSeq !== null && seq < stripe.highSeq) stripe.reordered++;
        stripe.unique.add(seq);
        stripe.highSeq = Math.max(stripe.highSeq ?? seq, seq);
        const ext = rtp.extension;
        if (ext?.length !== 8) return;
        const id = unwrap((ext[6]<<8)|ext[7], stripe.highFrame);
        stripe.highFrame = Math.max(stripe.highFrame ?? id,id);
        if (!stripe.frames.has(id)) stripe.frames.set(id,rtp.timestamp);
        else if (stripe.frames.get(id) !== rtp.timestamp) stripe.timestampConflicts++;
    }
    function finish() {
        return stripes.map(s => {
            let minSeq=s.highSeq;
            for (const seq of s.unique) minSeq=Math.min(minSeq,seq);
            const frames=[...s.frames].sort(([a],[b])=>a-b);
            const steps=frames.slice(1).map(([,timestamp],i)=>(timestamp-frames[i][1])>>>0);
            const sorted=steps.slice().sort((a,b)=>a-b);
            const quantile=q=>sorted.length ? sorted[Math.ceil(q*sorted.length)-1] : null;
            return {uniquePackets:s.unique.size, missingWithinSequenceSpan:s.highSeq===null ? 0 :
                s.highSeq-minSeq+1-s.unique.size, duplicates:s.duplicates, reordered:s.reordered,
                distinctCaptureIds:frames.length, missingWithinCaptureIdSpan:frames.length ?
                    frames.at(-1)[0]-frames[0][0]+1-frames.length : 0,
                timestampConflicts:s.timestampConflicts, timestampStepTicks:{
                    p50:quantile(.5),p95:quantile(.95),p99:quantile(.99),max:quantile(1)},
                elapsedTimestampTicks:frames.length ? (frames.at(-1)[1]-frames[0][1])>>>0 : null};
        });
    }
    return {observe,finish};
}
