/* A non-IDR intra picture can begin an Apple H.264 stripe. WebCodecs will
 * accept only an IDR after configure(), so use the local OpenH264 decoder
 * for that stripe. The relay returns packed I420 directly to VideoFrame. */
import { AvcColor } from './avc-color.js';

export function hasAvcIdr(data) {
    for(let i=0;i+3<data.length;i++){
        if(!data[i] && !data[i+1] && data[i+2]===1 && (data[i+3]&31)===5) return true;
    }
    return false;
}
export class NativeAvc {
    #color = new AvcColor();
    #pictureColors = new Map();
    #inFlight = new Set();
    #onDrained;

    get decodeQueueSize() { return this.#pictureColors.size; }
    get processingQueueSize() { return this.#inFlight.size; }
    get reorderQueueSize() { return this.decodeQueueSize - this.processingQueueSize; }

    constructor(output, skipped, fail) {
        this.state = 'configured';
        this.pending = [];
        const url=new URL('avc',location.href);url.protocol='ws:';
        const ws=this.socket=new WebSocket(url);ws.binaryType='arraybuffer';
        ws.onopen=()=>{for(const bytes of this.pending)ws.send(bytes);this.pending.length=0;};
        const failed = reason => {
            if (this.state === 'closed' || this.state === 'drained') return;
            this.#onDrained?.reject(new Error(reason));
            this.#onDrained = undefined;
            fail(reason);
        };
        ws.onerror = () => failed('本机 AVC 解码通道不可用');
        ws.onclose = () => failed('本机 AVC 解码通道已关闭');
        ws.onmessage = ({ data }) => {
            try {
                if (data === 'drained') {
                    if (this.state !== 'draining' || this.decodeQueueSize !== 0) throw new Error('无效的 AVC 排空回包');
                    this.state = 'drained';
                    this.#onDrained.resolve();
                    this.#onDrained = undefined;
                    return;
                }
                if (!(data instanceof ArrayBuffer) || data.byteLength < 8) throw new Error('无效的 AVC 回包');
                const v = new DataView(data);
                const timestamp = v.getFloat64(0);
                if (!this.#pictureColors.has(timestamp)) throw new Error('未知的 AVC 帧时间戳');
                if (data.byteLength === 9) {
                    if (v.getUint8(8) !== 0 || !this.#inFlight.delete(timestamp)) throw new Error('无效的 AVC 缓存回包');
                    return;
                }
                const colorSpace = this.#pictureColors.get(timestamp);
                this.#pictureColors.delete(timestamp);
                this.#inFlight.delete(timestamp);
                if (data.byteLength === 8) {
                    skipped(timestamp);
                    return;
                }
                if (data.byteLength < 12) throw new Error('不完整的 AVC 图像头');
                const width = v.getUint16(8), height = v.getUint16(10);
                if (!width || !height || (width | height) & 1 || data.byteLength !== 12 + width*height*3/2) {
                    throw new Error('无效的 AVC 图像尺寸');
                }
                output(new VideoFrame(new Uint8Array(data,12), {
                    format: 'I420', codedWidth: width, codedHeight: height, timestamp, colorSpace,
                }));
            } catch (error) { failed(error.message); }
        };
    }
    submit(pic) {
        if (this.state !== 'configured') throw new Error('本机 AVC 解码已结束');
        if (this.decodeQueueSize >= 64) throw new Error('本机 AVC 解码积压');
        if (!Number.isSafeInteger(pic.don) || pic.don < 0 || this.#pictureColors.has(pic.don)) {
            throw new Error('无效的 AVC 帧时间戳');
        }
        const metadata = this.#color.metadataForPicture(pic.data);
        this.#pictureColors.set(pic.don, metadata?.colorSpace);
        this.#inFlight.add(pic.don);
        const bytes=new Uint8Array(9+pic.data.byteLength);
        new DataView(bytes.buffer).setFloat64(0,pic.don);
        bytes[8] = metadata?.canReleaseFirst ? 1 : 0;
        bytes.set(pic.data,9);
        this.#send(bytes);
    }
    #send(message) {
        if (this.socket.readyState === WebSocket.OPEN) this.socket.send(message);
        else if (this.socket.readyState === WebSocket.CONNECTING) this.pending.push(message);
        else throw new Error('本机 AVC 解码通道已关闭');
    }
    // End-of-stream only. ARD's temporarily idle video has no end marker.
    drain() {
        if (this.state !== 'configured') return Promise.reject(new Error('本机 AVC 解码已结束'));
        this.state = 'draining';
        return new Promise((resolve, reject) => {
            this.#onDrained = { resolve, reject };
            this.#send('drain');
        });
    }
    close() {
        this.state='closed';this.pending.length=0;
        this.#onDrained?.reject(new Error('本机 AVC 解码通道已关闭'));
        this.#onDrained = undefined;
        this.#pictureColors.clear();
        this.#inFlight.clear();
        this.socket.onerror=this.socket.onclose=this.socket.onmessage=null;
        this.socket.close();
    }
}
