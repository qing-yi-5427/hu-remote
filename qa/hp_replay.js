(async ({packets, seconds, sparseCount}) => {
    const {VideoSink} = await import('./ard/hp/video-sink.js');
    const supportedCodecs = await VideoSink.supportedCodecs();
    if (!supportedCodecs.includes('h264')) throw new Error('The release WebView2 did not advertise H.264');
    const bytes = new Uint8Array(window.qaReplayBytes.reduce((size, part) => size + part.length, 0));
    let offset = 0;
    for (const part of window.qaReplayBytes) {
        bytes.set(part, offset);
        offset += part.length;
    }
    delete window.qaReplayBytes;

    const width = 3840, height = 2160, stripeHeight = 544, stripeCount = 4;
    const period = 1000/60, captures = seconds*60, densePackets = captures*stripeCount;
    const root = document.createElement('main'), target = document.createElement('canvas');
    Object.assign(root.style, {position:'relative', width:'min(100vw, 177.78vh)', aspectRatio:'16 / 9',
                              margin:'auto', background:'#12181c'});
    Object.assign(target, {width, height});
    Object.assign(target.style, {display:'block', width:'100%', height:'100%'});
    root.append(target);
    document.body.replaceChildren(root);
    document.body.style.margin = '0';
    const box = target.getBoundingClientRect();
    const viewport = {css:[box.width,box.height],dpr:devicePixelRatio,visibility:document.visibilityState};
    const timeline = new Map(), errors = [];
    let maxBacklog = 0, maxDecodeQueue = 0, firstPicture = null, raf, observed = 0;
    let rafUpdates = 0, lastCommit = 0, rafEqualCapture = -1, lastDenseSample;
    let mixedVisible = 0, unreadable = 0;
    const denseSource = new Set(), denseVisible = new Set();
    const decodedFormats = new Set();
    const extra = new Map();
    const sink = new VideoSink({target, width, height, stripes:stripeCount, waitForFullPicture:true,
        onFirstPicture:() => { firstPicture = performance.now(); }, onError:error => errors.push(String(error))});
    const present = sink._present.bind(sink), paint = sink._paint.bind(sink);
    sink._paint = frame => {
        decodedFormats.add(frame.format??'unknown');
        const info = timeline.get(frame.timestamp);
        if (info) info.decoded = performance.now();
        return paint(frame);
    };
    sink._present = () => {
        const before = sink.stats.commits, source = sink._pendingSource, stripes = [...sink._pending.keys()];
        present();
        if (sink.stats.commits === before) return;
        const now = performance.now();
        if (source < captures && stripes.length === stripeCount) denseSource.add(source);
        if (extra.has(source)) Object.assign(extra.get(source), {committed:now, paintedStripes:stripes});
    };

    const strip = Object.assign(document.createElement('canvas'), {width:432, height:4});
    const read = strip.getContext('2d',{willReadFrequently:true});
    function markRows() {
        for (let stripe=0; stripe<stripeCount; stripe++) {
            read.drawImage(sink._canvas,0,stripeHeight*stripe+42,432,1,0,stripe,432,1);
        }
        const data = read.getImageData(0,0,432,4).data;
        return Array.from({length:4}, (_,stripe) => {
            let word=0;
            for (let bit=0;bit<13;bit++) {
                const i=(stripe*432+20+bit*32)*4;
                if (data[i]+data[i+1]+data[i+2]>400) word |= 1<<bit;
            }
            return word;
        });
    }
    function observe() {
        observed++;
        if (sink.stats.commits !== lastCommit && sink._painted) {
            rafUpdates++;
            lastCommit=sink.stats.commits;
            const rows=markRows();
            const frame=rows[0]>>2;
            const complete=rows.every((value, stripe) => value===frame*stripeCount+stripe);
            if (frame < captures && extra.size === 0) {
                if (complete && frame !== rafEqualCapture) {
                    rafEqualCapture=frame;
                    denseVisible.add(frame);
                    lastDenseSample=rows;
                } else if (!complete) mixedVisible++;
            }
            for (const info of extra.values()) {
                if (info.raf===undefined && info.committed!==undefined && rows[info.stripe]===info.index) {
                    info.raf=performance.now();
                    info.otherStripesUnchanged=rows.every((value,stripe) => stripe===info.stripe || value===info.before[stripe]);
                }
            }
        } else if (sink.stats.commits && !sink._painted) unreadable++;
        raf=requestAnimationFrame(observe);
    }
    const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
    function push(index, frame, stripe) {
        const packet=packets[index];
        const info={index, stripe, submitted:performance.now()};
        timeline.set(index, info);
        if (index>=densePackets) extra.set(frame,info);
        sink.push({codec:'h264',don:index,frame,stripe,key:packet[2],data:bytes.subarray(packet[0], packet[0]+packet[1])});
        maxBacklog=Math.max(maxBacklog,sink.backlog);
        maxDecodeQueue=Math.max(maxDecodeQueue,sink._decoder?.decodeQueueSize??0);
        return info;
    }
    const elapsed = value => Number(value.toFixed(2));
    const percentile = (values,p) => {
        if (!values.length) return null;
        const sorted=[...values].sort((a,b)=>a-b);
        return elapsed(sorted[Math.max(0,Math.ceil(sorted.length*p)-1)]);
    };
    const start=performance.now();
    let maxTickerOverrun=0;
    observe();
    try {
        for(let frame=0;frame<captures;frame++) {
            const expected=start+frame*period;
            const wait=expected-performance.now();
            if(wait>0) await sleep(wait);
            maxTickerOverrun=Math.max(maxTickerOverrun,performance.now()-expected);
            if (errors.length) break;
            for(let stripe=0;stripe<stripeCount;stripe++)push(frame*stripeCount+stripe,frame,stripe);
        }
        await sleep(300);
        const history=[...timeline.values()].map(info=>info.decoded-info.submitted).filter(Number.isFinite);
        const dense={expectedCaptures:captures,submitted:sink.stats.submitted,decoded:sink.stats.decoded,
            dropped:sink.stats.dropped,lateStripes:sink.stats.lateStripes,decoder:sink.stats.decoder,
            decodedFormats:[...decodedFormats],
            decodedStripeSizes:sink.stats.stripeSizes,fullCanvasCommits:denseSource.size,
            totalCanvasCommits:sink.stats.commits,rafCallbacks:observed,rafSawNewCanvas:rafUpdates,
            rafReadbackMatchedCompleteCaptures:denseVisible.size,rafReadbackMixedCaptureStates:mixedVisible,
            lastDenseSample,hiddenBeforeAllStripesCallbacks:unreadable,configuredDurationSeconds:seconds,
            elapsedWithDrainMs:elapsed(performance.now()-start),firstFullPictureMs:firstPicture===null?null:elapsed(firstPicture-start),
            maxTickOverrunMs:elapsed(maxTickerOverrun),maxOutstandingPictures:maxBacklog,maxBrowserDecodeQueue:maxDecodeQueue,
            decodeLatencyP95Ms:percentile(history,.95),decodeLatencyMaxMs:percentile(history,1),
            backlogAfterDrain:sink.backlog, visibilityAfterRun:document.visibilityState};
        const sparse=[];
        if (!errors.length && dense.decoded === densePackets && dense.backlogAfterDrain===0) {
            for (let c=0;c<sparseCount;c++) {
                const index=densePackets+c, stripe=index%stripeCount, before=markRows();
                const info=push(index,captures+c,stripe);
                info.before=before;
                await sleep(125);
                const lag=(a,b) => typeof info[a]==='number'&&typeof info[b]==='number'?elapsed(info[a]-info[b]):null;
                sparse.push({stripe,index,paintedStripes:info.paintedStripes??null,
                    decodeMs:lag('decoded','submitted'),decodedToCommitMs:lag('committed','decoded'),
                    inputToCanvasCommitMs:lag('committed','submitted'),inputToRafReadbackMs:lag('raf','submitted'),
                    otherStripesUnchanged:info.otherStripesUnchanged??null});
            }
        }
        return {viewport,supportedCodecs,dense,sparse,errors,sparseP95CanvasMs:percentile(sparse.map(s=>s.inputToCanvasCommitMs).filter(Number.isFinite),.95),
            sparseP95RafMs:percentile(sparse.map(s=>s.inputToRafReadbackMs).filter(Number.isFinite),.95),
            sparseAllConfirmed:sparse.length===sparseCount&&sparse.every(s=>
                s.paintedStripes?.length===1&&s.paintedStripes[0]===s.stripe&&s.otherStripesUnchanged),
            maxOutstandingPictures:maxBacklog,maxBrowserDecodeQueue:maxDecodeQueue};
    } finally {
        sink.close();
        cancelAnimationFrame(raf);
    }
})
