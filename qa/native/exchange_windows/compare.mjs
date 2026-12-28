// SPDX-License-Identifier: MPL-2.0
// Run v0.3.5's systemImages state machine with a fake bridge and socket.
// Only the WS payload count and the number of local writes are observed.
import assert from 'node:assert/strict';
import {mkdtempSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {spawnSync} from 'node:child_process';
import {systemImages} from '../../../vendor/viewer/ard/studio-images.js';
import {copyRechecks} from './recheck.mjs';

const rows=[];
const blobs=Array.from({length:3},(_,i)=>new Blob([Buffer.from('89504e470d0a1a0a'+('0'+i),'hex')],{type:'image/png'}));
const realFetch=globalThis.fetch;
try {
    for(const base of [1,2])for(const explicit of [false,true])
    for(const allowed of [false,true])for(const offered of [false,true])
    for(const change of ['none','newer','text','focus'])for(const remote of [0,1,2]) {
        let writable=allowed,reads=0,uploads=0,writes=0;
        const session={_rfbAppleARD:true,_rfbConnectionState:'connected',_viewOnly:false,
            _sock:{sQpushBytes(bytes){assert.equal(bytes[0],31);uploads++;},flush(){}}};
        const imgs=systemImages(()=>writable);
        globalThis.fetch=async (url,{body})=>{
            assert.equal(url,'clipboard-image');
            if(body){writes++;return new Response(null,{status:204});}
            reads++;
            if(change==='newer')imgs.observe(session,3,3,base);
            if(change==='text'){imgs.observe(session,3,null,base);imgs.textChanged();}
            if(change==='focus')writable=false;
            return new Response(blobs[0]);
        };
        imgs.observe(session,2,offered?2:null,base);
        const sent=await imgs.send(session,2,explicit);
        await imgs.receive(session,blobs[remote]);
        await imgs.receive(session,blobs[remote]);
        rows.push(JSON.stringify({base,explicit,allowed,offered,change,remote,reads,uploads,writes,sent}));
    }
} finally {
    globalThis.fetch=realFetch;
}
const root=fileURLToPath(new URL('../../../',import.meta.url));
const temp=mkdtempSync(join(tmpdir(),'hu-exchange-'));
try {
    const file=join(temp,'vectors.ndjson');
    const copies=join(temp,'copies.json');
    writeFileSync(copies,JSON.stringify(copyRechecks()));
    writeFileSync(file,rows.join('\n')+'\n');
    const run=spawnSync('cargo',['test','--locked','-p','ard-desktop','--no-default-features',
        'studio::exchange::tests::js_v035','--','--ignored','--exact','--nocapture'],{
        cwd:root,env:{...process.env,HU_EXCHANGE_VECTORS:file,HU_COPY_VECTORS:copies},encoding:'utf8',stdio:['ignore','pipe','inherit'],
    });
    if(run.error)throw run.error;
    process.stdout.write(run.stdout);
    assert.equal(run.status,0);
    assert.match(run.stdout,/1 passed/);
} finally {
    rmSync(temp,{recursive:true,force:true});
}
