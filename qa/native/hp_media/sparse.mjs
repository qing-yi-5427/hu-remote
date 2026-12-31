// Virtual-clock oracle using the actual v0.3.5 native video sink.
// No real timer waits, frames or GPU. Output goes to the test's temporary file.
import { it } from 'node:test';
import { writeFileSync } from 'node:fs';
import { nativeSparseFixture } from '../../../vendor/viewer/ard/tests/video-fixture.mjs';

const path = process.argv[2];
let output = '';
function row(...fields) { output += fields.join(' ') + '\n'; }
function scenario(name,avc,body) {
    it(name + ' ' + (avc ? 'AVC' : 'HEVC'),t => {
        row('run',avc ? 'avc':'hevc',name);
        const q = nativeSparseFixture(t);
        q.sink._gpuAvc = avc;
        const check = () => {
            const last = q.batches.at(-1);
            const mask = last.stripes.reduce((m,s) => m | (1 << s),0);
            return [q.batches.length,last.source,mask,last.clock];
        };
        let don = 4;
        const pending = new Map();
        const test = {
            submit(frame,stripe) {
                const token = don++;
                pending.set(token,q.submit(frame,stripe));
                row('submit',token,frame,stripe,...check());
                return token;
            },
            decoded(token) {
                pending.get(token)();
                pending.delete(token);
                row('decoded',token,...check());
            },
            paint(frame,...stripes) {
                for (const stripe of stripes) this.decoded(this.submit(frame,stripe));
            },
            wait(ms) {
                q.wait(ms);
                row('wait',ms,...check());
            },
            input() {
                q.sink.noteInput();
                row('input',...check());
            },
            ack() {
                const source = q.sink._gpuAcks.at(0)?.source;
                if (source === undefined) throw new Error('no FIFO ack');
                q.accept();
                row('ack',source,...check());
            },
            train() {
                for (let frame=1;frame<=6;frame++) {
                    this.paint(frame,0,1,2,3);
                    this.ack();
                    this.wait(16);
                }
            },
        };
        try { body(test); } finally { q.sink.close(); }
    });
}

for (const avc of [false,true]) {
    for (const delay of [4,8,12,16,19,21,36,86,119,120,121]) {
        scenario('tail-'+delay,avc,q => {
            q.train();
            q.input();
            q.paint(7,0,1,2);
            q.wait(delay);
            q.paint(7,3);
            q.wait(120);
        });
    }
    scenario('repeating',avc,q => {
        for (let n=1;n<=3;n++) {
            q.paint(n,3);
            q.wait(36);
            q.ack();
        }
        q.paint(4,3);
        q.wait(7);
        q.wait(1);
        q.ack();
        q.paint(5,2);
        q.wait(8);
        q.wait(28);
        q.ack();
        q.wait(150);
        q.paint(6,2);
        q.wait(8);
        q.wait(4);
    });
    scenario('disjoint-during-input',avc,q => {
        q.train();
        for (let n=7;n<=9;n++) {
            q.paint(n,0,2);
            q.wait(n===7?36:16);
            q.ack();
        }
        q.input();
        q.paint(10,0,2);
        q.wait(3);
        q.wait(1);
        q.ack();
        q.paint(11,0);
        q.wait(6);
        q.wait(18);
        q.wait(62);
        q.paint(11,2);
        q.wait(36);
    });
    scenario('later-capture',avc,q => {
        q.train();
        q.paint(7,0);
        q.wait(42);
        q.paint(8,0);
        q.ack();
        q.paint(8,1,2,3);
        q.ack();
        q.paint(9,0,1);
        q.wait(119);
        q.wait(1);
    });
    scenario('pending-decode',avc,q => {
        q.train();
        const don = q.submit(7,1);
        q.paint(7,0);
        q.wait(120);
        q.paint(8,3);
        q.wait(36);
        q.decoded(don);
    });
    scenario('coverage',avc,q => {
        q.train();
        const don = q.submit(7,1);
        q.paint(7,0);
        q.paint(8,3,1,0,2);
        q.ack();
        q.decoded(don);
        q.wait(120);
    });
    scenario('tail-origin',avc,q => {
        q.train();
        q.paint(7,0);
        q.wait(41);
        q.paint(7,1);
        q.wait(43);
        q.paint(7,2);
        q.wait(35);
        q.wait(1);
    });
}
it('exports native scheduler expectations',() => {
    writeFileSync(path,output);
});
