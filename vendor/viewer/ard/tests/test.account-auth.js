import { describe, it } from 'node:test';
import { deepStrictEqual, equal } from 'node:assert/strict';
import { accountFields, rsaKeyLength, rsaPayloadLength } from '../account-auth.js';

const utf8 = new TextEncoder();

describe('Mac account sign-in fields', () => {
    it('packs the exact UTF-8 bytes and reserves a terminator per field', () => {
        const username = '界'.repeat(21);
        const password = 'aö';
        const output = new Uint8Array(128).fill(0xfe);
        equal(accountFields({ username, password }), true);
        equal(accountFields({ username, password }, output), true);
        deepStrictEqual(output.slice(0, 63), utf8.encode(username));
        equal(output[63], 0);
        deepStrictEqual(output.slice(64, 67), utf8.encode(password));
        equal(output[67], 0);
        equal(output[68], 0xfe);
    });

    it('rejects invalid fields before writing any bytes', () => {
        const original = new Uint8Array(128).fill(0xfe);
        const output = original.slice();
        for (const invalid of ['', 'a'.repeat(64), '界'.repeat(22), 'a\0b', '\ud800', undefined]) {
            equal(accountFields({ username: 'fixture', password: invalid }, output), false);
            equal(accountFields({ username: invalid, password: 'fixture' }, output), false);
            deepStrictEqual(output, original);
        }
    });
});

describe('RSA sign-in record boundaries', () => {
    function header(payload, key = 0) {
        const bytes = new Uint8Array(16).subarray(3, 13);
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        view.setUint32(0, payload);
        view.setUint16(8, key);
        return bytes;
    }

    it('requires the public key header and keeps the unsigned payload within eight KiB', () => {
        equal(rsaPayloadLength(header(257), true), 257);
        equal(rsaPayloadLength(header(6), true), null);
        equal(rsaPayloadLength(header(8192), true), 8192);
        equal(rsaPayloadLength(header(8193), true), null);
        equal(rsaPayloadLength(header(0x80000000), true), null);
        equal(rsaPayloadLength(header(0), false), 0);
        equal(rsaPayloadLength(header(8193), false), null);
    });

    it('allows optional trailing bytes and rejects keys outside the record', () => {
        equal(rsaKeyLength(header(262, 256), 262), 256);
        equal(rsaKeyLength(header(263, 256), 263), 256);
        equal(rsaKeyLength(header(261, 256), 261), null);
        equal(rsaKeyLength(header(263), 263), null);
    });
});
