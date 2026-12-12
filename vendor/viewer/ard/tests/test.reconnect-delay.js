/*
 * Unit tests for the wait before connecting again.
 *
 * Run: node --test ard/tests/test.reconnect-delay.js
 */

import { describe, it } from 'node:test';
import { strictEqual, deepStrictEqual } from 'node:assert';
import { nextReconnectAttempt, reconnectDelay, VIRTUAL_DISPLAY_MIN_MS } from '../reconnect-delay.js';

describe('Reconnect delay', () => {
    it('backs off from half a second to ten', () => {
        deepStrictEqual([1, 2, 3, 4, 5, 6, 10].map(n => reconnectDelay(n, false)),
                        [500, 1000, 2000, 5000, 10000, 10000, 10000]);
    });

    it('gives a Mac time to take a virtual display session down', () => {
        strictEqual(VIRTUAL_DISPLAY_MIN_MS, 6000);
        deepStrictEqual([1, 2, 3, 4, 5, 6].map(n => reconnectDelay(n, true)),
                        [6000, 6000, 6000, 6000, 10000, 10000]);
    });

    it('treats an attempt that is not a count as the first', () => {
        strictEqual(reconnectDelay(0, false), 500);
        strictEqual(reconnectDelay(undefined, false), 500);
        strictEqual(reconnectDelay(NaN, true), 6000);
    });
});

describe('Reconnect attempt budget', () => {
    it('keeps counting across base RFB handshakes and short virtual pictures', () => {
        let count = nextReconnectAttempt(0, undefined, 1300, 60000);
        for (let n = 2; n <= 11; n++) {
            const now = n * 10000;
            count = nextReconnectAttempt(count, n % 2 ? now - 150 : undefined, now, 60000);
            strictEqual(count, n);
        }
    });

    it('starts a fresh budget only after the established route was stable', () => {
        strictEqual(nextReconnectAttempt(9, 32539, 92538, 60000), 10);
        strictEqual(nextReconnectAttempt(9, 32539, 92539, 60000), 1);
    });
});
