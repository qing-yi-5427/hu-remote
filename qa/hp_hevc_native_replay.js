(async ({packets, captures, nativeGpu, prepareNative, heartbeatRates = []}) => {
    const {VideoSink} = await import('./ard/hp/video-sink.js');
    if (!(await VideoSink.supportedCodecs()).includes('hevc')) throw Error('Packaged HEVC bridge unavailable');
    if (nativeGpu && window.perchDeskNativePresentation !== true) throw Error('Native presentation opt-in is not active');
    const bytes = new Uint8Array(window.qaReplayBytes.reduce((size, part) => size + part.length, 0));
    let offset = 0;
    for (const part of window.qaReplayBytes) {
        bytes.set(part, offset);
        offset += part.length;
    }
    delete window.qaReplayBytes;
    const root = document.createElement('main'), target = document.createElement('canvas');
    Object.assign(root.style, {position:'fixed', inset:'0', margin:'0', border:'0', background:'#12181c'});
    Object.assign(target, {width:3840, height:2160});
    Object.assign(target.style, {display:'block', width:'100%', height:'100%'});
    root.append(target);
    const indicator = heartbeatRates.length ? document.createElement('div') : null;
    if (indicator) {
        Object.assign(indicator.style, {position:'absolute', left:`${19/devicePixelRatio}px`, top:`${19/devicePixelRatio}px`,
            width:`${2/devicePixelRatio}px`, height:`${2/devicePixelRatio}px`, backgroundColor:'#1462a0', pointerEvents:'none'});
        root.append(indicator);
    }
    document.body.classList.remove('launcher');
    document.body.style.margin = '0';
    document.body.replaceChildren(root);
    const box = target.getBoundingClientRect();
    const viewport = [box.left, box.top, box.width, box.height].map(value=>Math.round(value*devicePixelRatio));
    if (viewport.join() !== '0,0,3840,2160') throw Error('Unexpected synthetic viewport in physical pixels: ' + viewport.join());

    const wide = matchMedia('(color-gamut: p3)').matches;
    const beforePrepare = performance.now();
    const preparedHevc = nativeGpu ? (prepareNative ? await VideoSink.prepareHevc({width:3840,height:2160,stripes:4,wide}) : null)
        : await VideoSink.prepareHevc();
    const prepareMs = performance.now() - beforePrepare;
    if (nativeGpu && prepareNative && new URL(preparedHevc?.url ?? location.href).searchParams.get('gpu') !== '1') {
        preparedHevc?.close();
        throw Error('Native decoder warmup did not prepare the exact GPU route');
    }
    let first = null, decoder, launch, tickerOverrun = 0;
    let heartbeatAnimation = 0, heartbeatPhase;
    const heartbeatPhases = [];
    const errors = [], commits = [];
    const sink = new VideoSink({target,width:3840,height:2160,stripes:4,waitForFullPicture:true,preparedHevc,
        allowNativePresentation:nativeGpu,onError:error=>errors.push(String(error)),onFirstPicture:()=>{
            first=performance.now();
            window.qaHevcResourcePhase?.('first-picture');
        }});
    const present = sink._present.bind(sink), picturePresented = sink._picturePresented.bind(sink);
    function note(source, stripes) {
        commits.push({source,stripes,timeMs:Math.round((performance.now()-launch)*100)/100});
    }
    sink._picturePresented = (source, full, stripes) => {
        picturePresented(source,full,stripes);
        if (stripes) note(source,stripes);
    };
    sink._present = () => {
        const before = sink.stats.commits, source = sink._pendingSource, stripes = [...sink._pending.keys()];
        present();
        if (sink.stats.commits > before) note(source,stripes);
    };
    const delay = ms => new Promise(resolve=>setTimeout(resolve,ms));
    async function until(predicate, timeout=700) {
        const end = performance.now()+timeout;
        while (!predicate() && !errors.length && performance.now()<end) await delay(10);
        return Boolean(predicate());
    }
    function placementAcknowledged(after, visible) {
        const transport = decoder?.transportStats;
        // Old archived builds report only the placement count.
        return transport?.gpuPlaced > after && (transport.gpuVisible === undefined || transport.gpuVisible === visible);
    }
    function feed(don, source, stripe) {
        const [position, size, key] = packets[don];
        sink.push({don, frame:source, stripe, key, data:bytes.subarray(position,position+size)});
        decoder ??= sink._decoder;
    }
    function changeHeartbeat(index) {
        cancelAnimationFrame(heartbeatAnimation);
        const now = performance.now();
        if (heartbeatPhase) heartbeatPhase.endMs = now-launch;
        window.qaHevcResourcePhase?.(`heartbeat:${index}`);
        if (index >= heartbeatRates.length) return;
        const rateHz = heartbeatRates[index];
        heartbeatPhase = {rateHz,startMs:now-launch,changesMs:[]};
        heartbeatPhases.push(heartbeatPhase);
        if (!rateHz) return;
        const interval = 1000/rateHz;
        let due = now;
        function tick(time) {
            if (time >= due) {
                due += interval * (Math.floor((time-due)/interval)+1);
                indicator.style.backgroundColor = indicator.style.backgroundColor === 'rgb(20, 98, 160)' ? '#e15a76' : '#1462a0';
                heartbeatPhase.changesMs.push(time-launch);
            }
            heartbeatAnimation = requestAnimationFrame(tick);
        }
        heartbeatAnimation = requestAnimationFrame(tick);
    }
    window.qaNativeReplay = {
        async dense() {
            launch = performance.now();
            window.qaHevcResourcePhase?.('begin');
            for (let source=0; source<captures; source++) {
                const expected = launch+source*1000/60;
                const wait = expected-performance.now();
                if (wait>0) await delay(wait);
                tickerOverrun = Math.max(tickerOverrun, performance.now()-expected);
                if (errors.length) break;
                if (heartbeatRates.length && source % (captures/heartbeatRates.length) === 0) {
                    changeHeartbeat(source/(captures/heartbeatRates.length));
                }
                for (let stripe=0; stripe<4; stripe++) feed(source*4+stripe,source,stripe);
            }
            if (heartbeatRates.length) changeHeartbeat(heartbeatRates.length);
            await until(()=>sink.stats.decoded===captures*4 && !sink.backlog);
            window.qaHevcResourcePhase?.('end');
            const complete = commits.filter(commit=>commit.stripes.length===4);
            const completeGaps = complete.slice(1).map((what,i)=>what.timeMs-complete[i].timeMs);
            const span = complete.length>1 ? complete.at(-1).timeMs-complete[0].timeMs : 0;
            const cadence = {updatesPerSecond:span>0 ? 1000*(complete.length-1)/span : 0,
                largestGapMs:completeGaps.length ? Math.max(...completeGaps) : null};
            return {viewport,dpr:devicePixelRatio,wide,prepareMs,
                frameLaunchToFirstMs:first===null?null:first-launch,renderer:sink.stats.renderer,backlog:sink.backlog,
                stats:structuredClone(sink.stats),transport:decoder?.transportStats,commits,completeFrames:complete.length,
                exactCompleteSourceOrder:complete.length===captures && complete.every((entry,i)=>entry.source===i),cadence,
                unpresentedFrames:captures-complete.length,tickerOverrunMs:tickerOverrun,heartbeatPhases,errors};
        },
        async sparse() {
            const updates = [];
            for (let i=0; i<packets.length-captures*4; i++) {
                const source = captures+i, stripe = i%4, before = performance.now();
                feed(captures*4+i,source,stripe);
                const confirmed = await until(()=>commits.some(entry=>entry.source===source));
                updates.push({stripe,confirmed,actual:commits.find(entry=>entry.source===source)?.stripes,
                    waitMs:performance.now()-before});
                if (!confirmed) break;
            }
            return {updates,passed:updates.length===packets.length-captures*4 &&
                updates.every(update=>update.confirmed && update.actual.join()===String(update.stripe)),errors};
        },
        async placeControls() {
            const button = document.createElement('button');
            button.id = 'deskTools';
            button.textContent = 'Synthetic control';
            Object.assign(button.style,{position:'fixed',left:'50px',top:'70px',width:'140px',height:'35px',zIndex:5});
            let clicks = 0;
            button.onclick = () => clicks++;
            const {default:Cursor} = await import('./noVNC/core/util/cursor.js');
            const cursor = new Cursor();
            cursor.attach(target);
            const pixels = new Uint8Array(9*9*4);
            for (let i=0; i<pixels.length; i+=4) pixels.set([255,60,160,255],i);
            cursor.change(pixels,4,4,9,9);
            const before = decoder?.transportStats?.gpuPlaced ?? 0;
            root.append(button);
            const confirmed = !nativeGpu || await until(()=>placementAcknowledged(before,true) &&
                sink._gpuPlacementKey?.split(',').length===12);
            window.qaNativeReplay.controlClicks = () => clicks;
            return {confirmed,position:[105,85],placement:sink._gpuPlacementKey ?? null,
                touchPoints:navigator.maxTouchPoints,cssCursor:target.style.cursor.startsWith('url('),
                softwareCursorAttached:cursor._canvas.isConnected};
        },
        async maskTest() {
            const dialog = document.createElement('dialog');
            root.append(dialog);
            const before = decoder?.transportStats?.gpuPlaced ?? 0;
            dialog.showModal();
            const hidden = !nativeGpu || await until(()=>placementAcknowledged(before,false) && sink._gpuPlacementKey==='hidden');
            const after = decoder?.transportStats?.gpuPlaced ?? 0;
            dialog.close();
            const restored = !nativeGpu || await until(()=>placementAcknowledged(after,true) && sink._gpuPlacementKey!=='hidden');
            dialog.remove();
            return {hidden,restored};
        },
        close() { sink.close(); },
    };
    return {viewport,wide};
})
