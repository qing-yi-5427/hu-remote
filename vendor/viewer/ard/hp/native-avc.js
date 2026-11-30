/* A non-IDR intra picture can begin an Apple H.264 stripe. WebCodecs will
 * accept only an IDR after configure(), so use the local OpenH264 decoder
 * for that stripe. The relay returns packed I420 directly to VideoFrame. */
export function hasAvcIdr(data) {
    for(let i=0;i+3<data.length;i++){
        if(!data[i] && !data[i+1] && data[i+2]===1 && (data[i+3]&31)===5) return true;
    }
    return false;
}
export class NativeAvc {
    constructor(output, skipped, fail) {
        this.decodeQueueSize=0;this.state='configured';this.pending=[];
        const url=new URL('avc',location.href);url.protocol='ws:';
        const ws=this.socket=new WebSocket(url);ws.binaryType='arraybuffer';
        ws.onopen=()=>{for(const bytes of this.pending)ws.send(bytes);this.pending.length=0;};
        ws.onerror=()=>{if(this.state!=='closed')fail('本机 AVC 解码通道不可用');};
        ws.onclose=()=>{if(this.state!=='closed')fail('本机 AVC 解码通道已关闭');};
        ws.onmessage=e=>{
            this.decodeQueueSize--;
            const v=new DataView(e.data),timestamp=v.getFloat64(0);
            if(e.data.byteLength===8){skipped(timestamp);return;}
            try {
                output(new VideoFrame(new Uint8Array(e.data,12),{format:'I420',codedWidth:v.getUint16(8),codedHeight:v.getUint16(10),timestamp}));
            }catch(err){fail(err.message);}
        };
    }
    submit(pic) {
        if(this.decodeQueueSize>=64)throw new Error('本机 AVC 解码积压');
        const bytes=new Uint8Array(8+pic.data.byteLength);
        new DataView(bytes.buffer).setFloat64(0,pic.don);
        bytes.set(pic.data,8);this.decodeQueueSize++;
        if(this.socket.readyState===WebSocket.OPEN)this.socket.send(bytes);
        else this.pending.push(bytes);
    }
    close() {
        this.state='closed';this.pending.length=0;
        this.socket.onerror=this.socket.onclose=this.socket.onmessage=null;
        this.socket.close();
    }
}
