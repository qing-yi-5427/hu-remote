// Timing is local to one test. Callback cadence excludes WebMessage batching,
// and measures the decoder or texture listener, never panel scanout.
export const round = value => Math.round(value * 10) / 10;

export function percentile(samples, fraction) {
    if (!samples.length) return undefined;
    const sorted = samples.slice().sort((a, b) => a - b);
    return round(sorted[Math.ceil(sorted.length * fraction) - 1]);
}

export function outputCadence(intervalsUs) {
    if (!intervalsUs.length) return undefined;
    const ms = intervalsUs.map(interval => interval / 1000);
    const duration = ms.reduce((a, b) => a + b, 0);
    if (!duration) return undefined;
    return {
        intervals:ms.length,
        durationMs:round(duration),
        hz:round(1000 * ms.length / duration),
        p50Ms:percentile(ms, .5),
        p95Ms:percentile(ms, .95),
        p99Ms:percentile(ms, .99),
        maxMs:percentile(ms, 1),
        jitterP95Ms:percentile(ms.map(interval => Math.abs(interval - 1000 / 60)), .95),
        over25ms:ms.filter(interval => interval > 25).length,
        over50ms:ms.filter(interval => interval > 50).length,
    };
}

export function steadyState(sample, end, measure) {
    const cadence = outputCadence(measure.intervalsUs.slice(sample.intervals));
    const commits = measure.commitMs.slice(sample.commitSamples);
    const steps = measure.pipeline?.slice(sample.commitSamples);
    // Native stages are the slowest band of each committed set. They
    // overlap the JS round trips and must not be added to those values.
    const pipelineP95Ms = steps?.length ? Object.fromEntries(Object.keys(steps[0]).map(key =>
        [key, percentile(steps.map(step => step[key]), .95)])) : undefined;
    // Synthetic captures are contiguous, each carrying every band. Count
    // source IDs skipped between completed commits, excluding the queued tail.
    const sourceGap = sample.source != null && end.source != null ?
        Math.max(0, end.source - sample.source - (end.commits - sample.commits)) : undefined;
    return {
        cadence, pipelineP95Ms,
        skippedCaptures:sourceGap,
        droppedUnits:end.dropped - sample.dropped,
        referenceOnlyUnits:end.referenceOnly - sample.referenceOnly,
        submitToCommitP50Ms:percentile(commits, .5),
        submitToCommitP95Ms:percentile(commits, .95),
        audio:sample.playback && end.playback ? {
            reports:measure.audioMs.length,
            queuedP50Ms:percentile(measure.audioMs, .5),
            queuedP95Ms:percentile(measure.audioMs, .95),
            workerP95Ms:percentile(measure.workerMs || [], .95),
            correctingReports:measure.corrections,
            startupTrimMs:(end.playback.startupTrimMs ?? 0) - (sample.playback.startupTrimMs ?? 0),
            clockAdjustedMs:(end.playback.clockAdjustedMs ?? 0) - (sample.playback.clockAdjustedMs ?? 0),
            underruns:end.playback.underruns - sample.playback.underruns,
            droppedSamples:end.playback.droppedSamples - sample.playback.droppedSamples,
            decodedFrames:end.audioFrames - sample.audioFrames,
            concealedFrames:end.concealed - sample.concealed,
        } : undefined,
    };
}
