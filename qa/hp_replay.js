(async ({packets, seconds, sparseCount, codec = 'h264', denseReadbackPeriodMs = 0, denseReadbackStartMs = 0,
         warmFirstCapture = false, prepareOffer = false, burstCaptures = 0, fps = 60}) => {
    const benchmarkStarted = performance.now();
    const {VideoSink} = await import('./ard/hp/video-sink.js');
    const supportedCodecs = await VideoSink.supportedCodecs();
    if (!supportedCodecs.includes(codec)) throw new Error('The packaged viewer did not advertise ' + codec);
    const codecTag = codec === 'h264' ? {codec} : {};
    const bytes = new Uint8Array(window.qaReplayBytes.reduce((size, part) => size + part.length, 0));
    let offset = 0;
    for (const part of window.qaReplayBytes) {
        bytes.set(part, offset);
        offset += part.length;
    }
    delete window.qaReplayBytes;

    const width = 3840, height = 2160, stripeHeight = 544, stripeCount = 4;
    const period = 1000/fps, captures = seconds*fps, densePackets = captures*stripeCount;
    const burstStart = 2*fps, burstEnd = burstStart + burstCaptures - 1;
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
    let denseSamplingAt = -Infinity;
    const denseReadbacks = [];
    let mixedVisible = 0, unreadable = 0;
    const denseSource = new Set(), denseVisible = new Set();
    const fullCommitTimes = [];
    const decodedFormats = new Set();
    let firstColorSpace, nativeChroma, nativeChromaTask, lastSharedCount = 0, sharedChroma, sharedChromaTask;
    let decoderUsed, sink;
    const nativeStartup = {};
    let NativeSocket, firstDecoderSocket, firstDecoderClose;
    const extra = new Map();
    function markStartup(phase) {
        nativeStartup[phase] ??= { timeMs: +(performance.now()-benchmarkStarted).toFixed(2),
            submitted: sink?.stats.submitted ?? 0, decoded: sink?.stats.decoded ?? 0,
            pending: sink?._decoder?.decodeQueueSize ?? null };
    }
    if (codec === 'hevc') {
        markStartup('canvasReady');
        NativeSocket = WebSocket;
        window.WebSocket = new Proxy(NativeSocket, { construct(Target, args) {
            const socket = Reflect.construct(Target, args);
            const endpoint = new URL(args[0], location.href);
            if (firstDecoderSocket || !endpoint.pathname.endsWith('/hevc') || endpoint.searchParams.has('probe')) return socket;
            firstDecoderSocket = socket;
            markStartup('decoderSocketCreated');
            const send = socket.send.bind(socket);
            socket.send = payload => {
                if (typeof payload === 'string') {
                    if (payload.startsWith('shared-ready:')) markStartup('sharedReadySent');
                } else if (payload.byteLength > 8) markStartup('firstAccessUnitSent');
                return send(payload);
            };
            socket.addEventListener('open', () => markStartup('decoderSocketOpen'));
            socket.addEventListener('message', ({data}) => {
                if (data === 'ready') markStartup('nativeDecoderReady');
                else if (typeof data === 'string' && data.startsWith('shared:')) markStartup('sharedAnnounced');
                else if (data.byteLength >= 16) markStartup('firstNativePictureMessage');
            });
            socket.addEventListener('close', ({code}) => { firstDecoderClose = code; markStartup('decoderSocketClosed'); });
            return socket;
        }});
    }
    let preparedHevc = null, prepareOfferMs = null;
    try {
        if (prepareOffer) {
            const before = performance.now();
            markStartup('prepareOfferStarted');
            preparedHevc = await VideoSink.prepareHevc?.();
            if (!preparedHevc) throw new Error('The packaged viewer did not prepare a native HEVC socket');
            prepareOfferMs = performance.now() - before;
            markStartup('prepareOfferReady');
        }
        sink = new VideoSink({target, width, height, stripes:stripeCount, waitForFullPicture:true, preparedHevc,
            onFirstPicture:() => { firstPicture = performance.now(); }, onError:error => {
                if (codec === 'hevc') markStartup('firstFailure');
                errors.push(String(error));
            }});
    } catch (error) {
        preparedHevc?.close();
        if (NativeSocket) window.WebSocket = NativeSocket;
        throw error;
    }
    const present = sink._present.bind(sink), paint = sink._paint.bind(sink);
    if (sink._stageHevc) {
        const stage = sink._stageHevc.bind(sink);
        sink._stageHevc = sample => {
            firstColorSpace ??= {...sample.colorSpace};
            return stage(sample);
        };
    }
    function readChroma(frame, store) {
        const sample = frame.clone();
        const options = {rect:{x:516,y:84,width:16,height:4}};
        const bytes = new Uint8Array(sample.allocationSize(options));
        return sample.copyTo(bytes, options).then(layout => {
            const row = index => Array.from(bytes.slice(layout[index].offset, layout[index].offset + 16));
            store({Cb:row(1), Cr:row(2)});
        }).catch(error => errors.push('HEVC sample: ' + error.name)).finally(() => sample.close());
    }
    sink._paint = frame => {
        if (codec === 'hevc') markStartup('firstDecodedStripe');
        decodedFormats.add(frame.planar ? 'I444 GPU' : frame.format??'unknown');
        if (codec === 'hevc' && frame.format === 'I444' && !nativeChromaTask) {
            firstColorSpace ??= frame.colorSpace.toJSON();
            nativeChromaTask = readChroma(frame, chroma => { nativeChroma=chroma; });
        }
        const sharedCount = sink._decoder?.transportStats?.sharedFrames ?? 0;
        if (codec === 'hevc' && frame.format === 'I444' && sharedCount > lastSharedCount && !sharedChromaTask) {
            const colorSpace = frame.colorSpace.toJSON(), timestamp = frame.timestamp;
            sharedChromaTask = readChroma(frame, chroma => { sharedChroma={colorSpace,timestamp,...chroma}; });
        }
        lastSharedCount = sharedCount;
        const info = timeline.get(frame.timestamp);
        if (info) info.decoded = performance.now();
        return paint(frame);
    };
    sink._present = () => {
        const before = sink.stats.commits, source = sink._pendingSource, stripes = [...sink._pending.keys()];
        present();
        if (sink.stats.commits === before) return;
        const now = performance.now();
        if (codec === 'hevc' && firstPicture !== null) markStartup('firstFullCanvas');
        if (source < captures && stripes.length === stripeCount && !denseSource.has(source)) {
            denseSource.add(source);
            fullCommitTimes.push(now);
        }
        if (extra.has(source)) Object.assign(extra.get(source), {committed:now, paintedStripes:stripes});
    };

    const strip = Object.assign(document.createElement('canvas'), {width:432, height:4});
    const read = strip.getContext('2d',{willReadFrequently:true});
    function markRows(canvas = sink._canvas) {
        for (let stripe=0; stripe<stripeCount; stripe++) {
            read.drawImage(canvas,0,stripeHeight*stripe+42,432,1,0,stripe,432,1);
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
    function canvasChroma() {
        return Array.from({length:stripeCount}, (_,stripe) => {
            read.drawImage(sink._canvas,516,stripeHeight*stripe+84,16,1,0,0,16,1);
            const rgb=read.getImageData(0,0,16,1).data;
            return Array.from({length:16}, (_,i) => Array.from(rgb.slice(i*4,i*4+3)));
        });
    }
    function observe() {
        observed++;
        if (sink.stats.commits !== lastCommit && sink._painted) {
            rafUpdates++;
            if (!extra.size && (performance.now() - launch < denseReadbackStartMs ||
                (denseReadbackPeriodMs && performance.now() - denseSamplingAt < denseReadbackPeriodMs))) {
                lastCommit = sink.stats.commits;
                raf = requestAnimationFrame(observe);
                return;
            }
            denseSamplingAt = performance.now();
            lastCommit=sink.stats.commits;
            const rows=markRows();
            if (codec === 'hevc' && !extra.size) {
                denseReadbacks.push({ timeMs: +(denseSamplingAt-launch).toFixed(2),
                    readMs: +(performance.now()-denseSamplingAt).toFixed(2), pending: sink._decoder?.decodeQueueSize ?? null });
            }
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
    async function interleavedOutput() {
        const faults=[], order=[];
        const check=new VideoSink({target,width,height,stripes:stripeCount,waitForFullPicture:true,
            onError:reason=>faults.push(String(reason))});
        const held=new Map();
        function release(don) {
            const frame=held.get(don);
            held.delete(don);
            order.push(don);
            paint(frame);
        }
        const paint=check._paint.bind(check);
        check._paint=frame=>{
            if(frame.timestamp===7 || frame.timestamp>=9) held.set(frame.timestamp,frame);
            else { order.push(frame.timestamp); paint(frame); }
        };
        function send(start,end) {
            for(let i=start;i<end;i++){
                const [offset,size,key]=packets[i];
                check.push({...codecTag,don:i,frame:i>>2,stripe:i%4,key,data:bytes.subarray(offset,offset+size)});
            }
        }
        async function until(predicate) {
            const end=performance.now()+2500;
            while (!faults.length && !predicate() && performance.now()<end) await sleep(5);
            return predicate();
        }
        try {
            send(0,4);
            if(!await until(()=>check._fullShown)) throw Error('No initial decoded test picture');
            const initial=markRows(check._canvas);
            // Submit two complete source captures. Even if newer callbacks
            // arrive slowly, the second capture is a known four-stripe update.
            send(4,12);
            if(!await until(()=>held.has(7) && order.includes(8))) throw Error('No interleaved decoder output');
            // A GPU output from capture 1 remains outstanding after capture 2
            // has begun. Give the viewer more than either presentation timer.
            await sleep(80);
            const waiting=markRows(check._canvas);
            release(7);
            const released=markRows(check._canvas);
            for(let i=9;i<12;i++){
                if(!await until(()=>held.has(i))) throw Error('Missing later decoded stripe '+i);
                release(i);
            }
            const expected=[8,9,10,11];
            await until(()=>check.stats.decoded===12 && markRows(check._canvas).every((v,i)=>v===expected[i]));
            const final=markRows(check._canvas);
            const complete=rows=>rows.every((n,i)=>n===(rows[0]&~3)+i);
            const passed=initial.every((n,i)=>n===i) && waiting.every((n,i)=>n===i) &&
                complete(released) && final.every((n,i)=>n===expected[i]) && !faults.length;
            return {passed,initial,waiting,released,final,callbackOrder:order,faults,
                transport:check._decoder?.transportStats??null};
        } catch (error) {
            return {passed:false,callbackOrder:order,faults:[...faults,String(error)],
                transport:check._decoder?.transportStats??null};
        } finally { for(const frame of held.values()) frame.close(); check.close(); }
    }
    function push(index, frame, stripe) {
        const packet=packets[index];
        const info={index, stripe, submitted:performance.now()};
        timeline.set(index, info);
        if (index === 0 && codec === 'hevc') markStartup('firstAccessUnitSubmitted');
        if (index>=densePackets) extra.set(frame,info);
        sink.push({...codecTag,don:index,frame,stripe,key:packet[2],data:bytes.subarray(packet[0], packet[0]+packet[1])});
        decoderUsed ??= sink._decoder;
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
    const launch=performance.now();
    if (codec === 'hevc') markStartup('scheduleStart');
    let start=launch;
    let maxTickerOverrun=0, injectedBurst=null;
    observe();
    try {
        if (warmFirstCapture) {
            for (let stripe=0; stripe<stripeCount; stripe++) push(stripe,0,stripe);
            const deadline = performance.now() + 2000;
            while (!sink._fullShown && !errors.length && performance.now() < deadline) await sleep(10);
            if (!sink._fullShown && !errors.length) errors.push('No warm-up capture');
            if (!errors.length) await sleep(150);
            start = performance.now();
        }
        const firstTimedCapture=warmFirstCapture?1:0;
        window.qaHevcResourcePhase?.('begin');
        for(let frame=firstTimedCapture;frame<captures;frame++) {
            if (burstCaptures && frame >= burstStart && frame < burstEnd) continue;
            const expected=start+(frame-firstTimedCapture)*period;
            const wait=expected-performance.now();
            if(wait>0) await sleep(wait);
            maxTickerOverrun=Math.max(maxTickerOverrun,performance.now()-expected);
            if (errors.length) break;
            const releaseBurst = burstCaptures && frame === burstEnd;
            const releaseTime = releaseBurst ? performance.now() : 0;
            if (releaseBurst) injectedBurst = {firstCapture:burstStart,lastCapture:burstEnd,
                imposedHoldMs:elapsed((burstEnd-burstStart)*period),releasedAtMs:elapsed(releaseTime-start),
                pendingBefore:decoderUsed?.decodeQueueSize??0,submittedBefore:sink.stats.submitted};
            for (let capture = releaseBurst ? burstStart : frame; capture <= frame; capture++) {
                for (let stripe=0;stripe<stripeCount;stripe++) push(capture*stripeCount+stripe,capture,stripe);
            }
            if (releaseBurst) Object.assign(injectedBurst, {submitted:sink.stats.submitted-injectedBurst.submittedBefore,
                submitElapsedMs:elapsed(performance.now()-releaseTime),
                pendingAfter:decoderUsed?.decodeQueueSize??0,transport:decoderUsed?.transportStats??null});
        }
        await sleep(300);
        window.qaHevcResourcePhase?.('end');
        if (denseReadbackPeriodMs && !errors.length && sink._painted) lastDenseSample = markRows();
        await Promise.all([nativeChromaTask, sharedChromaTask]);
        const history=[...timeline.values()].filter(info=>info.index>=firstTimedCapture*stripeCount)
            .map(info=>info.decoded-info.submitted).filter(Number.isFinite);
        const timedCommits=fullCommitTimes.slice(firstTimedCapture);
        const gaps=timedCommits.slice(1).map((time,i)=>time-timedCommits[i]);
        const observedFps=gaps.length?elapsed(1000*gaps.length/(timedCommits.at(-1)-timedCommits[0])):null;
        if (injectedBurst) {
            const commitIndex = [...denseSource];
            const firstBurst = fullCommitTimes[commitIndex.findIndex(source=>source>=burstStart)];
            const prior = fullCommitTimes[commitIndex.indexOf(burstStart-1)];
            const resumed = fullCommitTimes[commitIndex.findIndex(source=>source>=burstEnd)];
            const settledIndex = fullCommitTimes.findIndex(time=>time>=start+injectedBurst.releasedAtMs+500);
            const settled = settledIndex<0 ? [] : fullCommitTimes.slice(settledIndex);
            const settledGaps = settled.slice(1).map((time,i)=>time-settled[i]);
            Object.assign(injectedBurst, {
                previousToFirstBurstCommitMs: firstBurst && prior ? elapsed(firstBurst-prior) : null,
                releaseToResumedSourceCommitMs: resumed ? elapsed(resumed-start-injectedBurst.releasedAtMs) : null,
                laterExpectedCommits: settled.length ? captures - commitIndex[settledIndex] : null,
                laterCommits: settled.length, laterGapP95Ms: percentile(settledGaps,.95),
                laterGapMaxMs: percentile(settledGaps,1),
            });
        }
        const dense={expectedCaptures:captures,submitted:sink.stats.submitted,decoded:sink.stats.decoded,
            dropped:sink.stats.dropped,lateStripes:sink.stats.lateStripes,decoder:sink.stats.decoder,
            decodedFormats:[...decodedFormats],
            decodedStripeSizes:sink.stats.stripeSizes,fullCanvasCommits:denseSource.size,
            totalCanvasCommits:sink.stats.commits,rafCallbacks:observed,rafSawNewCanvas:rafUpdates,
            rafReadbackMatchedCompleteCaptures:denseVisible.size,rafReadbackMixedCaptureStates:mixedVisible,
            lastDenseSample,hiddenBeforeAllStripesCallbacks:unreadable,configuredDurationSeconds:seconds,targetFps:fps,
            measuredFullCommitFps:observedFps,fullCommitGapP95Ms:percentile(gaps,.95),fullCommitGapMaxMs:percentile(gaps,1),
            elapsedWithDrainMs:elapsed(performance.now()-start),firstFullPictureMs:firstPicture===null?null:elapsed(firstPicture-launch),
            warmFirstCapture, measuredRunSubmittedFirstCapture:firstTimedCapture,
            maxTickOverrunMs:elapsed(maxTickerOverrun),maxOutstandingPictures:maxBacklog,maxBrowserDecodeQueue:maxDecodeQueue,
            decodeLatencyP95Ms:percentile(history,.95),decodeLatencyMaxMs:percentile(history,1),
            backlogAfterDrain:sink.backlog, visibilityAfterRun:document.visibilityState};
        if (codec === 'hevc') Object.assign(dense, {firstColorSpace, nativeChroma, sharedChroma,
            renderer: sink.stats.renderer ?? (sink.stats.decoder === 'NVDEC' ? 'Canvas 2D' : null),
            transport: decoderUsed?.transportStats ?? null,
            referenceOnlyFrames: sink.stats.referenceOnly ?? 0,
            decodedPixelFrames: sink.stats.decoded - (sink.stats.referenceOnly ?? 0),
            catchUps: sink.stats.catchUps ?? 0,
            unpresentedSourceCaptures: captures - denseSource.size,
            prepareOffer, prepareOfferMs: prepareOfferMs===null?null:elapsed(prepareOfferMs),
            firstFullPictureFromReplayStartMs:firstPicture===null?null:elapsed(firstPicture-benchmarkStarted),
            startupTrace: structuredClone(nativeStartup), firstDecoderClose, denseReadbacks, injectedBurst,
            canvasChromaComb: sink._painted ? canvasChroma() : null});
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
        const interleaved=await interleavedOutput();
        return {viewport,supportedCodecs,dense,sparse,interleaved,errors,sparseP95CanvasMs:percentile(sparse.map(s=>s.inputToCanvasCommitMs).filter(Number.isFinite),.95),
            sparseP95RafMs:percentile(sparse.map(s=>s.inputToRafReadbackMs).filter(Number.isFinite),.95),
            sparseAllConfirmed:sparse.length===sparseCount&&sparse.every(s=>
                s.paintedStripes?.length===1&&s.paintedStripes[0]===s.stripe&&s.otherStripesUnchanged),
            maxOutstandingPictures:maxBacklog,maxBrowserDecodeQueue:maxDecodeQueue};
    } finally {
        sink.close();
        if (NativeSocket) window.WebSocket = NativeSocket;
        cancelAnimationFrame(raf);
    }
})
