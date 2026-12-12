/* C4/C5: H.264 RTP packetization and Apple parameter-set handling adapted from
 * Mirra 0.21 HpVideoAssembler.kt, https://mirra.qust.me/licenses/HpVideoAssembler.kt
 * This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
 * If a copy of the MPL was not distributed with this file, see https://mozilla.org/MPL/2.0/.
 */
export const AVC_PROBE_CODEC = 'avc1.640033';
const u16 = (p,i) => p[i]*256 + p[i+1];

export function avcParameterPacket(p) {
    return (p[0] & 0x9f) === 0x92;
}
export function avcParameterUnits(p) {
    let i = 0;
    while (i+4 <= p.length && !(p[i]===97 && p[i+1]===118 && p[i+2]===99 && p[i+3]===67)) i++;
    let o = i+9;
    if (o>=p.length || p[i+4]!==1) return null;
    const units = [];
    function sets(n, type) {
        for (let j=0;j<n;j++) {
            if (o+2>p.length) return false;
            const len = u16(p,o); o+=2;
            if (!len || o+len>p.length || (p[o]&31)!==type) return false;
            units.push([p.subarray(o,o+len)]); o+=len;
        }
        return true;
    }
    if (!sets(p[o++] & 31, 7) || o>=p.length || !sets(p[o++],8) || !units.length) return null;
    return {units};
}
export function parseAvcPayload(p) {
    if (!(p instanceof Uint8Array) || p.length<2 || (p[0]&0x80)) return null;
    const type=p[0]&31;
    if (type>=1 && type<=23) return {don:null, units:[[p]]};
    if (type===24 || type===25) {
        let o=type===24?1:3;
        const don=type===24?null:u16(p,1), units=[];
        while (o<p.length) {
            if(o+2>p.length) return null;
            const len=u16(p,o); o+=2;
            if (!len || o+len>p.length) return null;
            const unit = p.subarray(o, o + len);
            o += len;
            // For a small stripe the Mac can include its avcC envelope
            // alongside a complete slice inside the aggregation packet.
            // Only its SPS/PPS are NAL units. Copying the whole envelope
            // would let metadata bytes masquerade as Annex B start codes.
            if (avcParameterPacket(unit)) {
                const params = avcParameterUnits(unit);
                if (!params) return null;
                units.push(...params.units);
            } else {
                units.push([unit]);
            }
        }
        return units.length?{don,units}:null;
    }
    if (type===28 && p.length>=3) return {don:null,fragment:p};
    if (type===29 && p.length>=5) return {don:u16(p,2),fragment:p};
    return null;
}
export function avcCodecFromAnnexB(data) {
    for(let i=0;i+6<data.length;i++) {
        if (data[i]!==0 || data[i+1]!==0 || data[i+2]!==1 || (data[i+3]&31)!==7) continue;
        return 'avc1.'+[data[i+4],data[i+5],data[i+6]].map(v=>v.toString(16).padStart(2,'0')).join('');
    }
    return null;
}
