package top.qyvega.hu

internal fun configureTestPlayback(software: Boolean, startMs: Int = 100, panelVote: Boolean = false) {
    require(!software && startMs == 100 && !panelVote)
}

internal fun readHpStats(session: RemoteSession, tail: Boolean, reply: (String) -> Unit) {
    session.web?.evaluateJavascript(if (tail) "window.huHpRead?.(true)" else INSTALL, reply)
}

private const val INSTALL = """
        (() => {
        if (window.huHpRead) return window.huHpRead();
        if (!location.href.startsWith('http://127.0.0.1:')) return {stage:'document'};
        window.huHpRead = () => ({stage:'importing'});
        const moduleUrl = new URL('noVNC/app/ui.js', location.href).href;
        import(moduleUrl).then(({default:UI}) => {
            let latest, pending = false, statsFailed = false, relaySample = 0, relayAt;
            let peer, sink, audio, hpGeneration = 0, sinkGeneration = 0, audioGeneration = 0;
            let previousDecoder, previousTrack, videoChanges = 0, audioChanges = 0;
            const optional = ['peakBatchFeedUs','peakBatchFlushUs','peakBatchChannel','peakBatchAccepted',
                              'audioBurstHits','videoBurstHits',
                              'audioRejected','videoRejected','rejectedOtherPort','configurations',
                              'audioBatches','videoBatches','singleVideoBatches',
                              'audioReceiveGaps','videoReceiveGaps','audioReceiveGapPeakUs','videoReceiveGapPeakUs',
                              'audioReceiveGapsBlocked','videoReceiveGapsBlocked',
                              'audioQueuePeakBytes','videoQueuePeakBytes'];
            // Debug observers only. Measure each native channel at delivery and
            // each complete access unit on entry to the Android decoder bridge.
            const probes = new WeakMap();
            function probe(owner, method) {
                if (!owner || probes.has(owner)) return probes.get(owner);
                const original = owner[method];
                if (typeof original !== 'function') return;
                const submit = method === 'submit';
                const lanes = Array.from({length:submit ? 1 : 2}, () => ({count:0, peak:0}));
                function timed() {
                    try {
                        const hp = UI.rfb?._ardHp;
                        const index = submit ? 0 : arguments[0];
                        if (this === owner && (index === 0 || index === 1) &&
                            hp?._ws?.protocol === 'ard-media-native-v2' &&
                            owner === (submit ? hp._sink?._decoder : hp)) {
                            // Compare integer microseconds so e.g. 128.3 - 78.3
                            // cannot turn exactly 50 ms into a long interval.
                            const lane = lanes[index], now = Math.round(performance.now() * 1000);
                            const source = !submit && index === 0 ? hp._audio : hp._sink;
                            if (lane.peer === hp && lane.socket === hp._ws &&
                                lane.source === source && lane.offer === hp._reofferGen) {
                                const gap = now - lane.at;
                                if (gap > 50000) lane.count++;
                                if (gap > lane.peak) lane.peak = gap;
                            } else {
                                lane.peer = hp;
                                lane.socket = hp._ws;
                                lane.source = source;
                                lane.offer = hp._reofferGen;
                            }
                            lane.at = now;
                        }
                    } catch { /* Diagnostics must never prevent delivery. */ }
                    return Reflect.apply(original, this, arguments);
                }
                if (!Reflect.set(owner, method, timed)) return;
                probes.set(owner, lanes);
                return lanes;
            }
            window.huHpRead = (tail = false) => {
                if (statsFailed) return {stage:'stats-failed'};
                // A slow request cannot certify multiple windows with the
                // same response. Continue observing decoder changes meanwhile.
                const network = latest ?? {};
                latest = undefined;
                if (!tail && !pending) {
                    pending = true;
                    // Read after the synchronous picture snapshot. The last poll
                    // waits for this response without launching yet another POST.
                    void Promise.resolve().then(async () => {
                        const requested = performance.now();
                        const r = await fetch('media-stats', {method:'POST'});
                        if (!r.ok) throw new Error();
                        latest = await r.json(); relayAt = requested; relaySample++;
                    }).catch(() => { statsFailed = true; }).finally(() => pending = false);
                }
                const r = UI.rfb, h = r?._ardHp, p = h?._sink?.stats, a = h?._audio;
                const decoder = h?._sink?._decoder;
                if (h && h !== peer) { hpGeneration++; peer = h; }
                if (h?._sink && h._sink !== sink) { sinkGeneration++; sink = h._sink; }
                if (a && a !== audio) { audioGeneration++; audio = a; }
                if (decoder && previousDecoder && previousDecoder !== decoder) videoChanges++;
                if (a?._sink && previousTrack && previousTrack !== a._sink) audioChanges++;
                if (decoder) previousDecoder = decoder;
                if (a?._sink) previousTrack = a._sink;
                const observation = {
                    hpGeneration, sinkGeneration, audioGeneration, videoChanges, audioChanges,
                    assemblyStalls:h?.stats?.assemblyStalls ?? 0,
                    reofferGeneration:h?._reofferGen, reoffering:!!h?.reoffering?.(),
                    relaySample, relayAgeMs:relaySample ? Math.round(performance.now()-relayAt) : undefined,
                    relayRequestedAt:relaySample ? Math.round(relayAt) : undefined,
                    relayVideoPackets:network.videoPackets, relayAudioPackets:network.audioPackets,
                    batches:network.batches, feedback:network.feedbackReports, rejected:network.rejected,
                    relayErrors:network.errors, receiveRetries:network.receiveRetries,
                    peakBatchPackets:network.peakBatchPackets, peakBatchUs:network.peakBatchUs,
                    peakFlushUs:network.peakFlushUs,
                };
                if (Number.isFinite(network.commits)) observation.relayCommits = network.commits;
                for (const key of optional) if (Number.isFinite(network[key])) observation[key] = network[key];
                if (h?._ws?.protocol === 'ard-media-native-v2') {
                    const delivery = probe(h, '_onNativePacket');
                    const submit = p?.decoder === 'MediaCodec' && probe(decoder, 'submit');
                    if (delivery) {
                        observation.audioDeliveryGaps = delivery[0].count;
                        observation.videoDeliveryGaps = delivery[1].count;
                        observation.audioDeliveryGapPeakUs = delivery[0].peak;
                        observation.videoDeliveryGapPeakUs = delivery[1].peak;
                    }
                    if (submit) {
                        observation.submitGaps = submit[0].count;
                        observation.submitGapPeakUs = submit[0].peak;
                    }
                }
                if (!h || !p) return {...observation, stage:'waiting', hasRfb:!!r, hasMedia:!!h};
                // VideoSink seeds renderer with TextureView. Only the native
                // startup reply (op 1) also sets hardware, including false.
                const rendererConfirmed = typeof p.hardware === 'boolean' &&
                    ['SurfaceView','TextureView','OpenGL ES · TextureView'].includes(p.renderer);
                const sampleVisible = h._sink._fullShown === true && (!p.nativeLayout ||
                    (rendererConfirmed && !!p.nativeLayout.firstVisibleAcknowledgement && p.surfaceUpdates > 0));
                return {
                    ...observation,
                    stage:'measuring',
                    at:Math.round(performance.now()), streaming:h.state==='streaming',
                    encrypted:!!r._ardEncryptionEnabled, virtual:r._ardReportedVirtual===true,
                    nativeSrtp:h._ws?.protocol==='ard-media-native-v2',
                    width:h.video?.width, height:h.video?.height, stripes:h.video?.stripes,
                    decoder:p.decoder, audioOutput:a?._sink?.playbackStats?.output,
                    rendererConfirmed, sampleVisible, renderer:rendererConfirmed ? p.renderer : undefined,
                    decoded:p.decoded, commits:p.commits,
                    submitted:p.submitted, referenceOnly:p.referenceOnly ?? 0, catchUps:p.catchUps ?? 0,
                    supersededOutputs:p.supersededOutputs ?? 0, processingQueueSize:decoder?.processingQueueSize,
                    oldestQueuedAgeMs:decoder?.transportStats?.oldestQueuedAgeMs,
                    pendingCommits:Number.isFinite(decoder?.sent) && Number.isFinite(decoder?.acked)
                        ? decoder.sent - decoder.acked : undefined,
                    dropped:p.dropped, updates:p.nativeLayout ? p.surfaceUpdates : p.paintedRefreshes,
                    surfaceP95Ms:p.surfaceP95Ms, pictures:h.stats.pictures,
                    inputP95Ms:p.inputP95Ms, submitToCommitP95Ms:p.submitToCommitP95Ms,
                    audioQueueMs:a?._sink?.playbackStats?.queuedMs,
                    audioWorkerMs:a?._sink?.playbackStats?.workerMs,
                    audioStartupTrimMs:a?._sink?.playbackStats?.startupTrimMs,
                    audioClockAdjustedMs:a?._sink?.playbackStats?.clockAdjustedMs,
                    audioCorrecting:a?._sink?.playbackStats?.correcting,
                    audioUnderruns:a?._sink?.playbackStats?.underruns,
                    audioDroppedSamples:a?._sink?.playbackStats?.droppedSamples,
                    videoPackets:h.stats.videoPackets, audioPackets:h.stats.audioPackets,
                    audioFrames:a?.stats.frames, audioConcealed:a?.stats.concealed,
                    audioRunning:!!a?._sink?.running,
                    // Include unexpected pipeline and native sink failures even
                    // if the replacement output is already producing sound.
                    audioErrors:Number.isFinite(a?._decoder?.stats?.errors) ?
                        a._decoder.stats.errors + (a.stats?.errors ?? 0) + (a._sink?.outputFailures ?? 0) : undefined,
                };
            };
        }).catch(() => { window.huHpRead = () => ({stage:'import-failed'}); });
        return {stage:'requested'};
        })()
    """
