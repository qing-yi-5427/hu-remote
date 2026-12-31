// SPDX-License-Identifier: MPL-2.0
// The v0.3.5 viewer runs unmodified uploadFile/downloadFile over the same
// disposable encrypted ARD peer as the native Windows test process.
import assert from 'node:assert/strict';
import {createWriteStream, openAsBlob, statSync} from 'node:fs';
import {basename,dirname,join} from 'node:path';
import {pipeline} from 'node:stream/promises';
import {uploadFile,downloadFile} from '../../../vendor/viewer/ard/mirra-transfer.js';

const folder = '/Users/fixture/Downloads';

export async function run(rfb,{kind,jobs}) {
    const root=dirname(process.env.HU_INPUT_TRACE);
    assert(basename(root).startsWith('hu-files-'));
    const started=process.hrtime.bigint();
    let saving=0n;
    for (const [index,job] of jobs.entries()) {
        const {name,size,result}=job;
        assert(name === basename(name) && !name.includes(':'));
        const cancel=result==='cancel';
        const controller = new AbortController();
        let last=0;
        const opts={signal:controller.signal,onProgress(done,total) {
            assert(done>=last && done<=total);
            last=done;
            if (cancel) controller.abort();
        }};
        if (kind==='short-up') {
            const file=new File([Uint8Array.of(42)],name,{lastModified:1733333333000});
            file.slice=()=>new Blob([]);
            await assert.rejects(uploadFile(rfb,file,folder,opts));
        } else if (['upload','multi','cancel-up'].includes(kind)) {
            // Node keeps the source file on disk, as File.slice in the viewer does.
            const path=join(root,String(index),name);
            const file=await openAsBlob(path);
            Object.assign(file,{name,lastModified:statSync(path).mtimeMs});
            assert.equal(file.size,size);
            const upload=uploadFile(rfb,file,folder,opts);
            if (cancel) await assert.rejects(upload);
            else {
                assert.equal(await upload,result);
                assert.equal(last,size);
            }
        } else {
            for (const path of job.invalid || []) await assert.rejects(downloadFile(rfb,path));
            const read=downloadFile(rfb,job.remote??(folder+'/'+name),opts);
            if (cancel || result==='error') await assert.rejects(read);
            else {
                const received=await read;
                assert.equal(received.name,result);
                assert.equal(received.blob.size,size);
                // No browser save dialog. Save only this private output.
                const savingAt=process.hrtime.bigint();
                await pipeline(received.blob.stream(),createWriteStream(join(root,'js-'+index+'.bin'),{flags:'wx'}));
                saving+=process.hrtime.bigint()-savingAt;
            }
        }
        if (cancel) assert(controller.signal.aborted && last>0);
    }
    const end=process.hrtime.bigint();
    rfb.viewOnly = true;
    await assert.rejects(uploadFile(rfb,new File([],'blocked.bin'),folder));
    rfb.viewOnly = false;
    console.log('SAVE_NS='+String(saving));
    console.log('FILE_NS='+String(end-started));
}
