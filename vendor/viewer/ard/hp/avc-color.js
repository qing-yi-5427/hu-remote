// AVC SPS syntax and VUI video signal/reordering fields (H.264, Annex E).
// Values map to WebCodecs VideoColorSpaceInit as defined by H.273.
const PRIMARIES = { 1: 'bt709', 5: 'bt470bg', 6: 'smpte170m', 9: 'bt2020', 12: 'smpte432' };
const TRANSFER = { 1: 'bt709', 6: 'smpte170m', 8: 'linear', 13: 'iec61966-2-1', 16: 'pq', 18: 'hlg' };
const MATRIX = { 0: 'rgb', 1: 'bt709', 5: 'bt470bg', 6: 'smpte170m', 9: 'bt2020-ncl' };
// Chromium's H.264 software decoder uses JPEG color when only full range is signaled.
const FULL_RANGE_DEFAULT = {
    fullRange: true, primaries: 'bt709', transfer: 'iec61966-2-1', matrix: 'smpte170m',
};
const EXTENDED_PROFILES = new Set([44, 83, 86, 100, 110, 118, 122, 128, 134, 135, 138, 139, 144, 244]);
const MAX_PREFIX = 32 * 1024;
const BAD_RBSP = Symbol('invalid AVC metadata');

class Rbsp {
    constructor(bytes, start, end) {
        this.bytes = bytes;
        this.at = start;
        this.end = end;
        this.zeros = 0;
        this.left = 0;
        this.byte = 0;
    }

    bits(count = 1) {
        let value = 0;
        for (let i = 0; i < count; i++) {
            if (this.left === 0) {
                if (this.at === this.end) throw BAD_RBSP;
                let byte = this.bytes[this.at++];
                if (this.zeros === 2 && byte <= 3) {
                    // An unescaped start code or the end of a NAL may not be read as RBSP.
                    if (byte !== 3 || this.at === this.end || this.bytes[this.at] > 3) throw BAD_RBSP;
                    this.zeros = 0;
                    byte = this.bytes[this.at++];
                }
                this.zeros = byte === 0 ? this.zeros + 1 : 0;
                this.byte = byte;
                this.left = 8;
            }
            value = value * 2 + ((this.byte >> --this.left) & 1);
        }
        return value;
    }

    unsigned(max = 0xfffffffe) {
        let length = 0;
        while (!this.bits()) {
            if (++length > 31) throw BAD_RBSP;
        }
        const value = 2 ** length - 1 + this.bits(length);
        if (value > max) throw BAD_RBSP;
        return value;
    }

    signed() {
        const code = this.unsigned();
        return code % 2 ? (code + 1) / 2 : -code / 2;
    }
}

function skipScalingList(r, size) {
    let last = 8, scale = 8;
    for (let i = 0; i < size; i++) {
        if (scale !== 0) scale = (last + r.signed()) & 255;
        if (scale !== 0) last = scale;
    }
}

function skipHrd(r) {
    const count = r.unsigned(31) + 1;
    r.bits(8); // bit_rate_scale, cpb_size_scale
    for (let i = 0; i < count; i++) {
        r.unsigned(); r.unsigned(); r.bits(); // bit rate, CPB size, cbr_flag
    }
    r.bits(20); // Four delay/time-offset lengths.
}

function readNoReorder(r, maxReferences) {
    if (r.bits()) { r.unsigned(5); r.unsigned(5); } // chroma sample location
    if (r.bits()) { r.bits(32); r.bits(32); r.bits(); } // timing information
    const nalHrd = r.bits();
    if (nalHrd) skipHrd(r);
    const vclHrd = r.bits();
    if (vclHrd) skipHrd(r);
    if (nalHrd || vclHrd) r.bits(); // low_delay_hrd_flag
    r.bits(); // pic_struct_present_flag
    if (!r.bits()) return false; // bitstream_restriction_flag
    r.bits(); // motion_vectors_over_pic_boundaries_flag
    for (let i = 0; i < 4; i++) r.unsigned();
    const reorder = r.unsigned(16);
    const maxBuffering = r.unsigned(16); // max_dec_frame_buffering
    return reorder === 0 && maxBuffering >= maxReferences;
}

function readSignalColor(r) {
    if (!r.bits()) return undefined; // video_signal_type_present_flag
    r.bits(3); // video_format
    const fullRange = Boolean(r.bits());
    if (!r.bits()) return fullRange ? FULL_RANGE_DEFAULT : undefined;
    const primaries = r.bits(8), transfer = r.bits(8), matrix = r.bits(8);
    if (primaries === 2 && transfer === 2 && matrix === 2) return fullRange ? FULL_RANGE_DEFAULT : undefined;
    // In WebView2 a partially specified raw VideoFrame can fall back to a
    // different matrix. Use the untagged I420 default for unspecified fields
    // individually so the supplied tags and range still drive conversion.
    return {
        fullRange,
        primaries: PRIMARIES[primaries] ?? 'bt709',
        transfer: TRANSFER[transfer] ?? 'bt709',
        matrix: MATRIX[matrix] ?? 'bt709',
    };
}

function readSpsMetadata(r, profile) {
    if (EXTENDED_PROFILES.has(profile)) {
        const chroma = r.unsigned(3);
        if (chroma === 3) r.bits(); // separate_colour_plane_flag
        r.unsigned(6); r.unsigned(6); r.bits(); // depths, qpprime_y_zero_transform_bypass_flag
        if (r.bits()) {
            for (let i = 0; i < (chroma === 3 ? 12 : 8); i++) {
                if (r.bits()) skipScalingList(r, i < 6 ? 16 : 64);
            }
        }
    }
    r.unsigned(12); // log2_max_frame_num_minus4
    const pictureOrder = r.unsigned(2);
    if (pictureOrder === 0) r.unsigned(12);
    if (pictureOrder === 1) {
        r.bits(); r.signed(); r.signed();
        const count = r.unsigned(255);
        for (let i = 0; i < count; i++) r.signed();
    }
    const maxReferences = r.unsigned(16);
    r.bits(); // gaps_in_frame_num_value_allowed_flag
    r.unsigned(); r.unsigned(); // picture width and height
    if (!r.bits()) r.bits(); // frame_mbs_only_flag, mb_adaptive_frame_field_flag
    r.bits(); // direct_8x8_inference_flag
    if (r.bits()) for (let i = 0; i < 4; i++) r.unsigned(); // conformance crop
    const baseline = profile === 66; // Baseline does not permit B slices.
    if (!r.bits()) return { canReleaseFirst: baseline && pictureOrder === 2 }; // vui_parameters_present_flag

    if (r.bits() && r.bits(8) === 255) r.bits(32); // extended sample aspect ratio
    if (r.bits()) r.bits(); // overscan
    const colorSpace = readSignalColor(r);
    let noReorder = baseline;
    if (!baseline) {
        // Color tags preceding malformed or unsupported trailing VUI fields
        // can still be used. Such fields do not establish low-delay ordering.
        try { noReorder = readNoReorder(r, maxReferences); }
        catch (error) { if (error !== BAD_RBSP) throw error; }
    }
    // OpenH264's initial low-latency release is only used for implicit
    // picture order. Explicit POC streams keep their reference queue intact.
    return { colorSpace, canReleaseFirst: noReorder && pictureOrder === 2 };
}

function unitStart(bytes, from, end) {
    for (let i = from; i + 3 < end; i++) {
        if (bytes[i] === 0 && bytes[i + 1] === 0 && bytes[i + 2] === 1) return i + 3;
    }
    return end;
}

export class AvcColor {
    #sps = new Map();
    #pps = new Map();

    forPicture(bytes) {
        return this.metadataForPicture(bytes)?.colorSpace;
    }

    metadataForPicture(bytes) {
        const end = Math.min(bytes.length, MAX_PREFIX);
        let at = unitStart(bytes, 0, end);
        while (at < end) {
            let id;
            const type = bytes[at] & 31;
            if (type === 1 || type === 2 || type === 5) {
                // The picture refers to a PPS. Read three Exp-Golomb values,
                // with no scan of the remaining (potentially large) slice.
                const r = new Rbsp(bytes, at + 1, Math.min(end, at + 17));
                try {
                    r.unsigned(); // first_mb_in_slice
                    const sliceType = r.unsigned(9) % 5;
                    const sps = this.#sps.get(this.#pps.get(r.unsigned(255)));
                    return sps && { colorSpace: sps.colorSpace, canReleaseFirst: sps.canReleaseFirst && sliceType !== 1 };
                } catch (error) {
                    if (error !== BAD_RBSP) throw error;
                    return undefined;
                }
            }
            const next = unitStart(bytes, at + 1, end);
            const r = new Rbsp(bytes, at + 1, next === end ? next : next - 3);
            try {
                if (type === 7) {
                    const profile = r.bits(8);
                    r.bits(16); // constraint flags and level
                    id = r.unsigned(31);
                    this.#sps.set(id, readSpsMetadata(r, profile));
                } else if (type === 8) {
                    id = r.unsigned(255);
                    this.#pps.set(id, r.unsigned(31));
                }
            } catch (error) {
                if (error !== BAD_RBSP) throw error;
                // A replacement with no readable metadata must not reuse an older color space.
                if (id !== undefined) (type === 7 ? this.#sps : this.#pps).delete(id);
            }
            at = next;
        }
        return undefined;
    }
}
