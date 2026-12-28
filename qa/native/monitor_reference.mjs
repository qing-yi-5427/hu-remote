// Use v0.3.5's untouched display decisions and wire encoding as the oracle.
// Loaded by the offline differential test only.
import { strict as assert } from "node:assert";
import { readFileSync } from "node:fs";
import {
    displayMenuEntries,
    displayRole,
    parseDisplayInfo2,
    reconcileSelection,
    setDisplayBytes,
} from "../../vendor/viewer/ard/display-info.js";

const requests = [];
const snapshots = [];
let screens = [];
let choice = { selected: null, role: null, decided: false };

function apply(next) {
    if (choice.selected !== next.selected) {
        requests.push(Buffer.from(setDisplayBytes(next.selected)).toString("hex"));
    }
    choice = next;
}

for (const action of JSON.parse(readFileSync(0, "utf8"))) {
    if (action.report) {
        const buf = Buffer.from(action.report, "hex");
        const offset = buf[0] === 0x51 ? 3 : 18;
        if (offset === 18) assert.equal(buf.readInt32BE(12), 1105);
        assert.equal(buf.readUInt16BE(offset - 2), buf.length - offset);
        const info = parseDisplayInfo2(buf.subarray(offset));
        if (!info.displays.length) continue;
        screens = info.displays;
        apply(reconcileSelection(screens, choice.selected, choice.role, choice.decided, true));
    } else if ("click" in action) {
        const id = displayMenuEntries(screens)[action.click].id;
        apply({ ...choice, selected: id, role: id === null ? null : displayRole(screens, id) });
    } else {
        assert(action.inspect);
        snapshots.push({
            selected: choice.selected,
            menu: displayMenuEntries(screens).map(item => item.id),
        });
    }
}
process.stdout.write(JSON.stringify({requests, snapshots}));
