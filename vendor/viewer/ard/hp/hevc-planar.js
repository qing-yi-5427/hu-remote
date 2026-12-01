// The planes stay in their original 8-bit form until compositing. Each
// decoded stripe gets three adjacent layers so a later capture cannot change a
// region before VideoSink commits it.
const MAX_TEXTURE_BYTES = 128 * 1024 * 1024;
const MAX_LAYERS = 24;
const MAX_STRIPES = 4;
const IDENTITY = [1, 0, 0, 0, 1, 0, 0, 0, 1];
const APPLE_P3 = Object.freeze({ primaries: 'smpte432', transfer: 'iec61966-2-1', matrix: 'bt709', fullRange: true });
// Linear D65 RGB conversion matrices, in WebGL column order.
const P3_TO_SRGB = [1.22494018, -.04205695, -.01963755,
                    -.22494018, 1.04205695, -.07863605, 0, 0, 1.09827360];

function isAppleP3(color) {
    return color?.primaries === APPLE_P3.primaries && color.transfer === APPLE_P3.transfer &&
        color.matrix === APPLE_P3.matrix && color.fullRange === APPLE_P3.fullRange;
}

export function planarHevcColor(color, output) {
    // Only this full-range profile has matched both WebView2 Canvas outputs.
    // Chromium's BT.709 transfer rendering differs from the nominal inverse
    // curve, so other profiles keep the established VideoFrame conversion.
    if ((output !== 'srgb' && output !== 'display-p3') || !isAppleP3(color)) return null;
    const kr = .2126, kb = .0722;
    const kg = 1 - kr - kb;
    return {
        offset: [0, 128 / 255, 128 / 255],
        yuv: [1, 1, 1, 0, -2 * kb * (1 - kb) / kg, 2 * (1 - kb), 2 * (1 - kr), -2 * kr * (1 - kr) / kg, 0],
        gamut: output === 'display-p3' ? IDENTITY : P3_TO_SRGB,
        convertGamut: output === 'srgb',
    };
}

const VERTEX = `#version 300 es
void main() {
    vec2 uv = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    gl_Position = vec4(uv * 2.0 - 1.0, 0.0, 1.0);
}`;

const FRAGMENT = `#version 300 es
precision highp float;
precision highp int;
precision highp sampler2DArray;
uniform sampler2DArray planes;
uniform int pictureHeight, stride;
uniform int layer[${MAX_STRIPES}];
uniform bool convertGamut;
uniform vec3 offset;
uniform mat3 yuv, gamut;
out vec4 pixel;

vec3 toLinear(vec3 encoded) {
    vec3 v = abs(encoded);
    vec3 linear = mix(pow((v + .055) / 1.055, vec3(2.4)), v / 12.92, lessThanEqual(v, vec3(.04045)));
    return sign(encoded) * linear;
}

vec3 toSrgb(vec3 rgb) {
    vec3 v = clamp(rgb, 0.0, 1.0);
    return mix(1.055 * pow(v, vec3(1.0 / 2.4)) - .055, 12.92 * v, lessThanEqual(v, vec3(.0031308)));
}

void main() {
    int row = pictureHeight - 1 - int(gl_FragCoord.y);
    int stripe = row / stride;
    int source = layer[stripe];
    if (source < 0) {
        pixel = vec4(0.0, 0.0, 0.0, 1.0);
        return;
    }
    ivec3 coord = ivec3(int(gl_FragCoord.x), row - stripe * stride, 3 * source);
    vec3 raw = vec3(texelFetch(planes, coord, 0).r,
                    texelFetch(planes, coord + ivec3(0, 0, 1), 0).r,
                    texelFetch(planes, coord + ivec3(0, 0, 2), 0).r);
    vec3 rgb = yuv * (raw - offset);
    if (convertGamut) rgb = toSrgb(gamut * toLinear(rgb));
    pixel = vec4(clamp(rgb, 0.0, 1.0), 1.0);
}`;

function programFor(gl) {
    const program = gl.createProgram();
    if (!program) return null;
    for (const [type, source] of [[gl.VERTEX_SHADER, VERTEX], [gl.FRAGMENT_SHADER, FRAGMENT]]) {
        const shader = gl.createShader(type);
        if (!shader) { gl.deleteProgram(program); return null; }
        gl.shaderSource(shader, source);
        gl.compileShader(shader);
        const compiled = gl.getShaderParameter(shader, gl.COMPILE_STATUS);
        if (compiled) gl.attachShader(program, shader);
        gl.deleteShader(shader);
        if (!compiled) { gl.deleteProgram(program); return null; }
    }
    gl.linkProgram(program);
    if (gl.getProgramParameter(program, gl.LINK_STATUS)) return program;
    gl.deleteProgram(program);
    return null;
}

export class HevcPlanarRenderer {
    static create(canvas, { width, height, stripes = 4, colorSpace = 'srgb' }) {
        if (!Number.isInteger(width) || width < 1 || !Number.isInteger(height) || height < 1 ||
            !Number.isInteger(stripes) || stripes < 1 || stripes > MAX_STRIPES ||
            !['srgb', 'display-p3'].includes(colorSpace)) return null;
        canvas.width = width;
        canvas.height = height;
        const gl = canvas.getContext('webgl2', {
            alpha: false, antialias: false, depth: false, stencil: false, preserveDrawingBuffer: true,
        });
        if (!gl) return null;
        if ('drawingBufferColorSpace' in gl) gl.drawingBufferColorSpace = colorSpace;
        if ((gl.drawingBufferColorSpace ?? 'srgb') !== colorSpace) return null;
        // Allocation ceiling, not a crop rule. The decoder's actual stride
        // is supplied at each validated composition.
        const rows = Math.min(height, Math.ceil(height / stripes / 64) * 64);
        const maxSize = gl.getParameter(gl.MAX_TEXTURE_SIZE);
        const count = Math.min(MAX_LAYERS, Math.floor(gl.getParameter(gl.MAX_ARRAY_TEXTURE_LAYERS) / 3),
                               Math.floor(MAX_TEXTURE_BYTES / (3 * width * rows)));
        if (Math.max(width, height) > maxSize || count < stripes * 2) return null;
        const program = programFor(gl);
        if (!program) return null;
        const renderer = new HevcPlanarRenderer(canvas, gl, program, width, height, rows, stripes, count, colorSpace);
        if (renderer.#texture && gl.getError() === gl.NO_ERROR) return renderer;
        renderer.close();
        return null;
    }

    #ownedFrames = new WeakMap();
    #texture;
    #closed = false;
    #stride = 0;
    #layers = new Int32Array(MAX_STRIPES);

    constructor(canvas, gl, program, width, height, rows, stripes, count, colorSpace) {
        this._canvas = canvas;
        this._gl = gl;
        this._program = program;
        this._width = width;
        this._height = height;
        this._rows = rows;
        this._active = Array(stripes).fill(null);
        this._free = Array.from({ length: count }, (_, layer) => count - 1 - layer);
        this._contextLost = () => this.close();
        canvas.addEventListener('webglcontextlost', this._contextLost);
        gl.viewport(0, 0, width, height);
        gl.disable(gl.DITHER);
        gl.useProgram(program);
        gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
        this.#texture = gl.createTexture();
        if (this.#texture) {
            gl.activeTexture(gl.TEXTURE0);
            gl.bindTexture(gl.TEXTURE_2D_ARRAY, this.#texture);
            gl.texStorage3D(gl.TEXTURE_2D_ARRAY, 1, gl.R8, width, rows, 3 * count);
            gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
            gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
            gl.uniform1i(gl.getUniformLocation(program, 'planes'), 0);
        }
        const color = planarHevcColor(APPLE_P3, colorSpace);
        gl.uniform1i(gl.getUniformLocation(program, 'pictureHeight'), height);
        gl.uniform1i(gl.getUniformLocation(program, 'convertGamut'), Number(color.convertGamut));
        gl.uniform3fv(gl.getUniformLocation(program, 'offset'), color.offset);
        gl.uniformMatrix3fv(gl.getUniformLocation(program, 'yuv'), false, color.yuv);
        gl.uniformMatrix3fv(gl.getUniformLocation(program, 'gamut'), false, color.gamut);
        this._uniforms = Object.fromEntries(['stride', 'layer[0]']
            .map(name => [name, gl.getUniformLocation(program, name)]));
    }

    // Shared views are valid until this function returns. texSubImage3D
    // consumes them synchronously; only layer ownership crosses the boundary.
    stage({ timestamp, width, height, colorSpace, planes, strides = [width, width, width] }) {
        if (this.#closed || !this._free.length || !isAppleP3(colorSpace) || !Number.isSafeInteger(timestamp) || timestamp < 0 ||
            !Number.isInteger(width) || width < this._width || !Number.isInteger(height) || height < 1 || height > this._rows ||
            !Array.isArray(planes) || planes.length !== 3 || !Array.isArray(strides) || strides.length !== 3 ||
            !planes.every((plane, i) => plane instanceof Uint8Array && Number.isInteger(strides[i]) &&
                strides[i] >= width && plane.length >= (height - 1) * strides[i] + width)) return null;
        const layer = this._free.pop();
        const first = planes[0];
        const rowLength = strides[0];
        const pitch = rowLength * height;
        try {
            if (planes[1].buffer === first.buffer && planes[2].buffer === first.buffer &&
                strides[1] === rowLength && strides[2] === rowLength &&
                planes[1].byteOffset === first.byteOffset + pitch &&
                planes[2].byteOffset === first.byteOffset + 2 * pitch) {
                // A single view over the existing bytes, including row padding.
                const length = 2 * pitch + Math.min(pitch, planes[2].byteLength);
                this.#upload(3 * layer, height, 3, new Uint8Array(first.buffer, first.byteOffset, length), rowLength);
            } else {
                for (let i = 0; i < 3; i++) this.#upload(3 * layer + i, height, 1, planes[i], strides[i]);
            }
        } catch (_) {
            this._free.push(layer);
            return null;
        }
        const owned = { layer, refs: 1 };
        const frame = Object.freeze({
            timestamp, displayWidth: width, displayHeight: height, codedWidth: width, codedHeight: height, planar: true,
            visibleRect: Object.freeze({ x: 0, y: 0, width, height }),
            close: () => {
                if (this.#ownedFrames.delete(frame)) this.#release(owned);
            },
        });
        this.#ownedFrames.set(frame, owned);
        return frame;
    }

    #upload(layer, height, depth, bytes, rowLength) {
        const gl = this._gl;
        const padded = rowLength !== this._width;
        if (padded) gl.pixelStorei(gl.UNPACK_ROW_LENGTH, rowLength);
        try {
            gl.texSubImage3D(gl.TEXTURE_2D_ARRAY, 0, 0, 0, layer, this._width, height, depth, gl.RED, gl.UNSIGNED_BYTE, bytes);
        } finally {
            if (padded) gl.pixelStorei(gl.UNPACK_ROW_LENGTH, 0);
        }
    }

    #release(owned) {
        if (owned && --owned.refs === 0) this._free.push(owned.layer);
    }

    render(entries, stride) {
        const max = this._active.length;
        if (this.#closed || !Number.isInteger(stride) || stride < 1 || (this.#stride && stride !== this.#stride) ||
            this._height <= (max - 1) * stride || this._height > max * stride || !entries.length) return false;
        const dirty = new Map();
        for (const { stripe, frame } of entries) {
            const owned = this.#ownedFrames.get(frame);
            if (!owned || !Number.isInteger(stripe) || stripe < 0 || stripe >= max || dirty.has(stripe) ||
                frame.displayHeight < Math.min(stride, this._height - stripe * stride)) return false;
            dirty.set(stripe, owned);
        }
        this.#stride = stride;
        for (const [stripe, owned] of dirty) {
            owned.refs++;
            this.#release(this._active[stripe]);
            this._active[stripe] = owned;
        }
        this.#layers.fill(-1);
        for (const [stripe, owned] of this._active.entries()) {
            if (!owned) continue;
            this.#layers[stripe] = owned.layer;
        }
        const gl = this._gl;
        gl.uniform1i(this._uniforms.stride, stride);
        gl.uniform1iv(this._uniforms['layer[0]'], this.#layers);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        return true;
    }

    close() {
        if (this.#closed) return;
        this.#closed = true;
        this._canvas.removeEventListener('webglcontextlost', this._contextLost);
        this._gl.deleteProgram(this._program);
        if (this.#texture) this._gl.deleteTexture(this.#texture);
        this._active.fill(null);
        this.#ownedFrames = new WeakMap();
    }
}
