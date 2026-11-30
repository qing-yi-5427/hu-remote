async () => {
    const { default: ui } = await import('./noVNC/app/ui.js');
    const audio = ui.rfb?._ardHp?._audio;
    const sink = audio?._sink;
    const context = sink?._context;
    if (!context || !sink._node || !sink._gain) return false;

    // Keep the real AudioWorklet → playback gain → destination path. The
    // isolated WebView starts with OS audio output disabled, and the app's
    // output gain is pinned to zero as a second independent mute.
    sink._gain.gain.cancelScheduledValues(0);
    sink._gain.gain.value = 0;
    const analyser = context.createAnalyser();
    analyser.fftSize = 4096;
    analyser.smoothingTimeConstant = 0;
    sink._node.disconnect(sink._gain);
    sink._node.connect(analyser);
    analyser.connect(sink._gain);
    await context.resume();
    if (context.state !== 'running' || sink._gain.gain.value !== 0) return false;

    const bins = new Float32Array(analyser.frequencyBinCount);
    const index = (frequency) => Math.round(frequency * analyser.fftSize / context.sampleRate);
    function matches(frequency) {
        const bin = index(frequency);
        const peak = Math.max(bins[bin - 1], bins[bin], bins[bin + 1]);
        const adjacent = Math.max(bins[bin - 7], bins[bin - 6], bins[bin - 5],
                                  bins[bin + 5], bins[bin + 6], bins[bin + 7]);
        return peak > -58 && peak >= adjacent + 14;
    }
    window.__qaArdAudioStart = () => {
        const start = performance.now();
        const decoded = audio.stats.frames;
        let firstSamples = 0;
        let secondSamples = 0;
        let scheduleMatches = 0;
        window.__qaArdAudioResult = null;
        const poll = setInterval(() => {
            const elapsed = performance.now() - start;
            if (elapsed > 3750) {
                clearInterval(poll);
                const bothFrequenciesMatched = firstSamples >= 5 && secondSamples >= 5;
                window.__qaArdAudioResult = { bothFrequenciesMatched,
                    timingMatched: bothFrequenciesMatched && scheduleMatches === 0,
                    firstFrequencyMatches: firstSamples, secondFrequencyMatches: secondSamples,
                    outOfScheduleMatches: scheduleMatches, aacFramesDecoded: audio.stats.frames - decoded,
                    localPlaybackMuted: sink._gain.gain.value === 0,
                    playbackContextRunning: context.state === 'running' };
                bins.fill(0);
            } else if (elapsed >= 450 && elapsed <= 3200) {
                // Never export a spectrum, PCM, or level. Only classify
                // the two fixture frequencies in the scheduled test window.
                analyser.getFloatFrequencyData(bins);
                const first = matches(997);
                const second = matches(1739);
                if (first && !second && elapsed >= 525 && elapsed <= 1525) firstSamples++;
                if (second && !first && elapsed >= 1575 && elapsed <= 2575) secondSamples++;
                if ((first && elapsed >= 1575 && elapsed <= 2400) ||
                    (second && elapsed >= 525 && elapsed <= 1350) || (first && second)) scheduleMatches++;
            }
        }, 40);
    };
    return true;
}
