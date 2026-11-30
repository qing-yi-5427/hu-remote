import { t } from '../locale/studio.js';
import { AES128ECB } from './crypto/aes128.js';
import { MD5 } from '../noVNC/core/crypto/md5.js';
import { modPow, bigIntToU8Array, u8ArrayToBigInt } from '../noVNC/core/crypto/bigint.js';

// C5: Mirra 0.21 asks the person at the Mac through 31/32; this is not a login with an empty account password.
async function answer(challenge, size, label) {
    const prime = u8ArrayToBigInt(challenge.subarray(4, 4 + size));
    const peer = u8ArrayToBigInt(challenge.subarray(4 + size));
    const g = BigInt(challenge[0] * 256 + challenge[1]);
    if (g < 2n || g >= prime - 1n || peer < 2n || peer >= prime - 1n || (prime & 1n) === 0n) {
        throw new Error(t('Mac 返回了无效的共享请求参数。'));
    }
    let privateKey;
    do { privateKey = u8ArrayToBigInt(crypto.getRandomValues(new Uint8Array(Math.min(64, size - 1)))); } while (privateKey < 2n);
    const ours = bigIntToU8Array(modPow(g, privateKey, prime), size);
    const shared = bigIntToU8Array(modPow(peer, privateKey, prime), size);
    const key = new Uint8Array(await MD5(shared));
    shared.fill(0);
    const fields = crypto.getRandomValues(new Uint8Array(128));
    fields.set(label); fields[label.length] = 0; fields[64] = 0;
    const encrypted = new AES128ECB(key).encrypt(fields);
    fields.fill(0);
    return {key, encrypted, ours};
}

export function configureConsent(rfb, {mode, name}) {
    if (mode !== 'observe' && mode !== 'control') throw new Error(t('无效的 Mac 共享请求模式。'));
    const label = new TextEncoder().encode(typeof name === 'string' ? name.trim() : '');
    if (!label.length || label.length > 63 || /[\x00-\x1f\x7f]/u.test(name)) throw new Error(t('请填写请求者名称，最多 63 个 UTF-8 字节，不含控制字符。'));
    const type = mode === 'observe' ? 31 : 32;
    const sock = rfb._sock;
    let phase = 'select';
    let response;
    rfb._rfbCredentials = {};
    if (mode === 'observe') rfb.viewOnly = true;
    rfb._ardControlMode = mode === 'observe' ? 0 : 1;
    rfb._ardVirtualLogin = 0;
    function emit(state) { rfb.dispatchEvent(new CustomEvent('mirraconsent', {detail:{state, mode}})); }
    function fail(state, reason, status = 1) {
        phase = 'failed';
        emit(state);
        rfb.dispatchEvent(new CustomEvent('securityfailure', {detail:{status, reason}}));
        return rfb._fail(reason);
    }
    rfb._negotiateSecurity = function () {
        if (phase !== 'select') return false;
        if (!rfb._rfbAppleARD || rfb._rfbVersion < 3.7) return fail('unsupported', t('这台设备未提供 Mac 原生共享请求。'));
        rfb._ardEncryptionMode = 2;
        if (sock.rQwait('consent count', 1)) return false;
        const count = sock.rQpeek8();
        if (sock.rQwait('consent choices', count + 1)) return false;
        sock.rQshift8();
        if (!sock.rQshiftBytes(count).includes(type)) return fail('unsupported', t('Mac 不接受此请求。可以改用获准的 Mac 账户登录。'));
        sock.sQpush8(type); sock.flush();
        rfb._rfbAuthScheme = type;
        rfb._rfbInitState = 'Authentication';
        phase = 'challenge';
        return true;
    };
    rfb._negotiateAuthentication = function () {
        if (phase === 'reply') {
            sock.sQpushBytes(response.encrypted); sock.sQpushBytes(response.ours); sock.flush();
            rfb._ardAuthKey = response.key; response = null;
            rfb._rfbInitState = 'SecurityResult';
            phase = 'result'; emit('waiting');
            return true;
        }
        if (phase !== 'challenge' || sock.rQwait('consent key header', 4)) return false;
        const header = sock.rQpeekBytes(4);
        const size = header[2] * 256 + header[3];
        if (size < 2 || size > 1024) return fail('error', t('Mac 返回了无效的密钥长度。'));
        if (sock.rQwait('consent challenge', 4 + 2 * size)) return false;
        phase = 'computing';
        answer(sock.rQshiftBytes(4 + 2 * size), size, label).then(value => {
            if (phase !== 'computing' || rfb._rfbConnectionState !== 'connecting') { value.key.fill(0); return; }
            response = value; phase = 'reply'; rfb._resumeAuthentication();
        }).catch(() => { if (rfb._rfbConnectionState === 'connecting') fail('error', t('无法与这台 Mac 建立共享请求。')); });
        return false;
    };
    rfb._handleSecurityResult = function () {
        if (phase !== 'result' || sock.rQwait('Mac permission', 4)) return false;
        const status = sock.rQshift32();
        if (status !== 0) {
            rfb._ardAuthKey.fill(0); rfb._ardAuthKey = null;
            return fail('denied', t('Mac 未批准这次屏幕共享请求。'), status);
        }
        phase = 'accepted'; emit('accepted');
        rfb._rfbInitState = 'ClientInitialisation';
        return true;
    };
}
