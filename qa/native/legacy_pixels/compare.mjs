// SPDX-License-Identifier: MPL-2.0
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import { vectors } from './fixtures.mjs';

const root = fileURLToPath(new URL('../../../',import.meta.url));
const rows = [];
const row = (...values) => rows.push(values.join('\t'));
const bench = process.argv.includes('--bench');
if (bench) {
    const { benchmark } = await import('./benchmark.mjs');
    await benchmark(row);
} else {
    await vectors(row);
}

const temp = mkdtempSync(join(tmpdir(),'hu-legacy-pixels-'));
try {
    const file = join(temp,'vectors.tsv');
    writeFileSync(file,rows.join('\n') + '\n');
    const flags = ['test','--locked','-p','ard-core'];
    if (bench) flags.push('--release');
    flags.push('legacy_pixels::differential::' + (bench ? 'cpu_ab' : 'js_v035'),'--','--ignored','--exact','--nocapture');
    const run = spawnSync('cargo',flags,{
        cwd:root,env:{...process.env,HU_LEGACY_VECTORS:file},
        encoding:'utf8',stdio:['ignore','pipe','inherit'],
    });
    if (run.error) throw run.error;
    process.stdout.write(run.stdout);
    if (run.status !== 0 || !run.stdout.includes('1 passed')) process.exitCode = 1;
} finally {
    rmSync(temp,{recursive:true,force:true});
}
