import {test} from 'node:test';
import assert from 'node:assert/strict';
import {getDiffieHellman, createDecipheriv, createHash} from 'node:crypto';
import {configureConsent} from '../mirra-consent.js';

// C5: simulate only the server's advertised choices, DH challenge and human decision; validate the client's bytes independently with OpenSSL.
function fixture(mode = 'control') {
    let input = Buffer.alloc(0);
    const output = [];
    const feed = (...bytes) => { input = Buffer.concat([input, Buffer.from(bytes.flat())]); };
    const sock = {
        rQwait: (_, count) => input.length < count,
        rQpeek8: () => input[0], rQpeekBytes: count => input.subarray(0, count),
        rQshiftBytes: count => { const out = input.subarray(0, count); input = input.subarray(count); return out; },
        rQshift8() { return this.rQshiftBytes(1)[0]; },
        rQshift32() { return this.rQshiftBytes(4).readUInt32BE(0); },
        sQpush8: b => output.push(Buffer.from([b])), sQpushBytes: b => output.push(Buffer.from(b)), flush() {}
    };
    const states = [];
    const rfb = Object.assign(new EventTarget(), {_sock:sock, _rfbAppleARD:true, _rfbVersion:3.8,
        _rfbInitState:'Security', _rfbConnectionState:'connecting', _rfbCredentials:{username:'不该发送', password:'never-send-this'},
        _fail(reason) { this._rfbConnectionState = 'disconnected'; this.failure = reason; return false; }
    });
    rfb.addEventListener('mirraconsent', e => states.push(e.detail.state));
    const resumed = new Promise(resolve => { rfb._resumeAuthentication = resolve; });
    configureConsent(rfb, {mode, name:'请求者 Windows'});
    return {rfb, states, output, feed, resumed};
}
for (const [mode, wireType, accept] of [['observe',31,true],['control',32,false]]) {
    test(`C5 ${mode}: verify native 31/32 DH exchange, await real decision`, async () => {
        const {rfb, states, output, feed, resumed} = fixture(mode);
        feed(4, 33, 30); assert.equal(rfb._negotiateSecurity(), false); assert.equal(output.length, 0);
        feed(31, 32); assert.equal(rfb._negotiateSecurity(), true); assert.deepEqual(output, [Buffer.from([wireType])]);
        assert.deepEqual(rfb._rfbCredentials, {}); assert.equal(rfb._ardEncryptionMode, 2);
        assert.equal(rfb._ardControlMode, mode === 'observe' ? 0 : 1);
        if (mode === 'observe') assert.equal(rfb.viewOnly, true);
        const server = getDiffieHellman('modp14'); server.generateKeys();
        const prime = server.getPrime(), len = prime.length;
        feed(0,2,len>>>8,len&255); assert.equal(rfb._negotiateAuthentication(), false);
        // OpenSSL omits leading zero octets, while the ARD field is modulus-sized.
        const publicKey = Buffer.alloc(len);
        const encoded = server.getPublicKey();
        encoded.copy(publicKey, len - encoded.length);
        feed([...prime], [...publicKey]); assert.equal(rfb._negotiateAuthentication(), false);
        assert.equal(rfb._negotiateAuthentication(), false); await resumed;
        assert.equal(rfb._negotiateAuthentication(), true); assert.equal(output.length, 3);
        assert.equal(output[1].length,128); assert.equal(output[2].length,len);
        const key = createHash('md5').update(server.computeSecret(output[2])).digest();
        const d = createDecipheriv('aes-128-ecb',key,null); d.setAutoPadding(false);
        const fields = Buffer.concat([d.update(output[1]),d.final()]);
        assert.equal(fields.subarray(0,fields.indexOf(0)).toString('utf8'),'请求者 Windows');
        assert.equal(fields[64],0); assert.deepEqual(Buffer.from(rfb._ardAuthKey),key);
        assert.equal(rfb._rfbInitState,'SecurityResult'); assert.deepEqual(states,['waiting']);
        feed(0,0); assert.equal(rfb._handleSecurityResult(), false); assert.deepEqual(states,['waiting']);
        feed(0,accept ? 0 : 9); assert.equal(rfb._handleSecurityResult(), accept);
        assert.deepEqual(states,['waiting', accept ? 'accepted' : 'denied']);
        assert.equal(rfb._rfbInitState === 'ClientInitialisation', accept);
        if (!accept) { assert.equal(rfb._ardAuthKey,null); assert.equal(rfb._rfbConnectionState,'disconnected'); }
    });
}
test('C5 missing control offer never falls back to observe, none or account authentication', () => {
    const {rfb, states, output, feed} = fixture(); feed(4,31,33,30,1);
    assert.equal(rfb._negotiateSecurity(),false); assert.equal(output.length,0); assert.deepEqual(states,['unsupported']);
});
test('C5 unsupported peer or malformed DH fails without sending a credential', async () => {
    { const {rfb, states, output} = fixture(); rfb._rfbAppleARD = false;
      assert.equal(rfb._negotiateSecurity(),false); assert.deepEqual(states,['unsupported']); assert.equal(output.length,0); }
    for (const payload of [[0,2,4,1], [0,1,0,2,1,0,0,0]]) {
        const {rfb, states, feed, output} = fixture(); feed(1,32); rfb._negotiateSecurity();
        feed(payload); assert.equal(rfb._negotiateAuthentication(),false); await new Promise(resolve=>setImmediate(resolve));
        assert.deepEqual(states,['error']); assert.equal(output.length,1);
    }
});
test('C5 empty, control-containing and overlength requester labels rejected before connection', () => {
    for (const name of ['', ' \t ', 'X\u0000Y', '界'.repeat(22)]) assert.throws(() => configureConsent({}, {mode:'observe',name}));
});
