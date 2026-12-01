import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { independentHevc } from './hp_office_au_probe.js';

function accessUnit(...types) {
    return Uint8Array.from(types.flatMap((type, index) => [
        ...Array(index % 2 ? 3 : 2).fill(0), 1, type << 1, 1, 0x80,
    ]));
}

test('starts only with a homogeneous independent HEVC picture and complete parameters', () => {
    assert.equal(independentHevc(accessUnit(32, 33, 34, 19, 19)), true);
    assert.equal(independentHevc(accessUnit(32, 33, 34, 17)), true);
    assert.equal(independentHevc(accessUnit(32, 33, 19)), false);
    assert.equal(independentHevc(accessUnit(32, 33, 34, 21)), false);
    assert.equal(independentHevc(accessUnit(32, 33, 34, 1)), false);
    assert.equal(independentHevc(accessUnit(32, 33, 34, 19, 1)), false);
    assert.equal(independentHevc(accessUnit(32, 33, 34)), false);
});
