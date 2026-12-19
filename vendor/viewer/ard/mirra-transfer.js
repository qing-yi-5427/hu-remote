/* C3/C4: AppleClipboardProtocol and AppleFileTransferProtocol interoperability
 * reference: https://github.com/burakgon/OpenScreens/tree/main/Vendor/rootshell-vnc
 * MIT License
 * Copyright (c) 2026 Rootshell LLC, Kit Knox
 * Copyright (c) 2026 Burak Goncu
 *
 * Permission is hereby granted, free of charge, to any person obtaining a copy
 * of this software and associated documentation files (the "Software"), to deal
 * in the Software without restriction, including without limitation the rights
 * to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
 * copies of the Software, and to permit persons to whom the Software is
 * furnished to do so, subject to the following conditions:
 *
 * The above copyright notice and this permission notice shall be included in all
 * copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 * IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 * FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
 * AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 * LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
 * OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
 * SOFTWARE.
 */
import { t } from '../locale/studio.js';
import Deflator from '../noVNC/core/deflator.js';
import Inflator from '../noVNC/core/inflator.js';

const MiB = 1024 * 1024;
const clipboardPlainLimit = 32 * MiB, clipboardPackedLimit = 16 * MiB;
const maxFile = 128 * MiB;
const imageRequests = new WeakMap(), jobs = new WeakMap();
const te = new TextEncoder(), td = new TextDecoder();
const UTI = new Map([['public.png','image/png'], ['public.jpeg','image/jpeg'], ['public.tiff','image/tiff'], ['image/png','image/png'], ['image/jpeg','image/jpeg'], ['image/tiff','image/tiff']]);
const view = a => new DataView(a.buffer, a.byteOffset, a.byteLength);
const u16 = (a,p) => view(a).getUint16(p);
const u32 = (a,p) => view(a).getUint32(p);
const put16 = (a,p,n) => view(a).setUint16(p,n);
const put32 = (a,p,n) => view(a).setUint32(p,n);
const put64 = (a,p,n) => view(a).setBigUint64(p,BigInt(n));
const error = s => new Error(s);
function requireSession(rfb, write) {
    if (!rfb?._rfbAppleARD || rfb._rfbConnectionState !== 'connected' || rfb._ardVirtualMediaPending) {
        throw error(t('需要已登录的 Mac 原生屏幕共享会话。'));
    }
    if (write && rfb._viewOnly) throw error(t('只读会话不能向 Mac 发送内容。'));
}
function tx(rfb, bytes) { rfb._sock.sQpushBytes(bytes); rfb._sock.flush(); }
function png(a) {return a.length >= 8 && a[0]===137 && a[1]===80 && a[2]===78 && a[3]===71 && a[4]===13 && a[5]===10 && a[6]===26 && a[7]===10;}
function imageType(a) {
    if(png(a)) return 'image/png';
    if(a.length>=4 && a[0]===255 && a[1]===216 && a[2]===255) return 'image/jpeg';
    if(a.length>=4 && (u32(a,0)===0x49492a00 || u32(a,0)===0x4d4d002a)) return 'image/tiff';
    return null;
}
export function checkClipboardSizes(plain, packed) {
    return plain <= clipboardPlainLimit && packed <= clipboardPackedLimit;
}
export async function sendClipboardImage(rfb, blob, current = () => true) {
    requireSession(rfb,true);
    if (!(blob instanceof Blob) || !blob.size || blob.size > 8*MiB) throw error(t('请选择不超过 8 MiB 的 PNG 或 JPEG 图片。'));
    const bytes = new Uint8Array(await blob.arrayBuffer());
    const type = imageType(bytes), name = type==='image/png'?'public.png':type==='image/jpeg'?'public.jpeg':null;
    if(!name) throw error(t('发送图片支持 PNG 和 JPEG。'));
    const n = te.encode(name), scrap = new Uint8Array(20+n.length+bytes.length);
    put32(scrap,0,1); put32(scrap,4,n.length); scrap.set(n,8); put32(scrap,16+n.length,bytes.length); scrap.set(bytes,20+n.length);
    const zipped = new Deflator().deflate(scrap);
    if(zipped.length > 7*MiB) throw new RangeError(t('图片超出 Mac 剪贴板传输上限（压缩后 7 MiB）。'));
    const b = new Uint8Array(16+zipped.length); b[0]=31; put32(b,4,rfb._ardClipboardSessionId || 0); put32(b,8,scrap.length); put32(b,12,zipped.length); b.set(zipped,16);
    if(!current())return false;
    requireSession(rfb,true); rfb._ardClipboardOutgoing=null; tx(rfb,b); return true;
}
export function findImage(a) {
    let p=0,best=null,items=0; const rank={'image/png':3,'image/jpeg':2,'image/tiff':1};
    const read=()=>{const n=u32(a,p);p+=4;return n;};
    const bytes=(limit)=>{const n=read();if(n>limit || n>a.length-p) throw error(t('剪贴板格式错误。'));const s=a.subarray(p,p+n);p+=n;return s;};
    const str=()=>td.decode(bytes(4096));
    while(p<a.length) {
        if(++items>256)throw error(t('剪贴板项目过多。'));
        const count=read(); if(count>256)throw error(t('剪贴板类型过多。'));
        for(let i=0;i<count;i++) {
            let mime=UTI.get(str()); read(); const tags=read(); if(tags>64)throw error(t('剪贴板标签过多。'));
            for(let j=0;j<tags;j++){str();const tag=str();mime ||= UTI.get(tag);}
            const data=bytes(clipboardPlainLimit);
            if(mime && imageType(data)===mime && (!best || rank[mime]>rank[best.type])) best=new Blob([data],{type:mime});
        }
    }
    if(!best) throw error(t('Mac 剪贴板中没有可接收的 PNG、JPEG 或 TIFF 图片。'));
    return best;
}
export function completeImageRequest(rfb, decompressed, reason) {
    const job=imageRequests.get(rfb); if(!job) return false;
    try { if(reason)throw reason;job.finish(null,findImage(decompressed)); } catch(e){ job.finish(e); }
    return true;
}
export function receiveClipboardImage(rfb) {
    return new Promise((resolve,reject)=>{
        requireSession(rfb,false); if(imageRequests.has(rfb)) throw error(t('正在读取 Mac 剪贴板。'));
        const disconnect=()=>finish(error(t('连接已关闭。')));
        const finish=(err,result)=>{clearTimeout(timer);rfb.removeEventListener('disconnect',disconnect);imageRequests.delete(rfb);if(err) reject(err);else resolve(result);};
        const timer=setTimeout(()=>finish(error(t('Mac 剪贴板请求超时。'))),10000);
        imageRequests.set(rfb,{finish});rfb.addEventListener('disconnect',disconnect,{once:true});
        try {rfb.requestRemoteClipboard();} catch(e){finish(e);}
    });
}

const uploadCommand = 2, downloadCommand=1, fileMessage=34;
const fileLimitText=t('仅支持一次传输一个不超过 128 MiB 的普通文件。');
function leafName(s) {
    if(typeof s!=='string' || !s || te.encode(s).length>255 || /[\u0000-\u001f<>:"/\\|?*]/u.test(s) || /[. ]$/u.test(s) || /^(?:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\.|$)/i.test(s)) throw error(t('该文件名无法安全地在 Windows 和 Mac 之间传输。'));
    return s;
}
function pathBytes(s) {
    if(typeof s!=='string' || !s.startsWith('/') || s.startsWith('//') || /[\u0000-\u001f\\]/u.test(s) || s.split('/').some(n=>n==='..' || n==='.'))throw error(t('请输入 Mac 上的完整路径，不能含有 . 或 .. 目录。'));
    const b=te.encode(s);if(b.length>1279)throw error(t('Mac 路径过长。'));return b;
}
function frame(cmd,id,body=new Uint8Array(0)) {
    const a=new Uint8Array(14+body.length);a[0]=fileMessage;put32(a,2,8+body.length);put16(a,6,1);put16(a,8,cmd);put32(a,10,id);a.set(body,14);return a;
}
function start(cmd,id,path) {const a=new Uint8Array(11+path.length);if(cmd===downloadCommand)put32(a,0,1);put32(a,6,path.length);a.set(path,10);return frame(cmd,id,a);}
function canTransfer(rfb, dir) {
    const map=rfb._ardCapabilityBitmap; const cmds=dir==='up'?[30,32,34]:[14,32,34];
    return map && cmds.every(k=>(map[k>>3] & (128>>(k&7)))!==0);
}
function begin(rfb,dir,signal,onProgress) {
    requireSession(rfb,dir==='up'); if(!canTransfer(rfb,dir))throw error(t('这台 Mac 未提供所选的原生文件传输能力。'));
    if(jobs.has(rfb))throw error(t('请等当前文件传输完成。')); if(signal?.aborted)throw error(t('传输已取消。'));
    let resolve,reject;const promise=new Promise((a,b)=>{resolve=a;reject=b;});
    const job={dir,id:crypto.getRandomValues(new Uint32Array(1))[0]||1, parts:[],received:0,onProgress,promise};
    const end=(err,value,stop)=>{
        if(jobs.get(rfb)!==job)return;
        jobs.delete(rfb); clearTimeout(job.timer);signal?.removeEventListener('abort',cancel);rfb.removeEventListener('disconnect',gone);
        if(stop && rfb._rfbConnectionState==='connected'){try{tx(rfb,frame(5,job.id));}catch{}}
        if(err)reject(err);else resolve(value);
    };
    const cancel=()=>end(error(t('传输已取消。')),null,true), gone=()=>end(error(t('连接已关闭。')));
    job.fail=e=>end(e,null,true);job.done=v=>end(null,v);job.touch=()=>{clearTimeout(job.timer);job.timer=setTimeout(()=>job.fail(error(t('Mac 未确认文件传输，操作超时。'))),30000);};
    jobs.set(rfb,job);rfb.addEventListener('disconnect',gone,{once:true});signal?.addEventListener('abort',cancel,{once:true});job.touch();return job;
}
export async function uploadFile(rfb,file,remoteFolder,{onProgress,signal}={}) {
    if(!(file instanceof Blob) || file.size>maxFile)throw error(fileLimitText);
    const name=te.encode(leafName(file.name)),path=pathBytes(remoteFolder);const j=begin(rfb,'up',signal,onProgress);
    const produce=async()=>{
        tx(rfb,start(uploadCommand,j.id,path));
        const summary=new Uint8Array(52);put64(summary,8,file.size);put64(summary,16,file.size);put64(summary,24,1);put64(summary,32,1);tx(rfb,frame(100,j.id,summary));
        const item=new Uint8Array(105+name.length);item[0]=1;put64(item,42,file.size);put16(item,94,0o100644);put16(item,100,name.length);item.set(name,104);
        const epoch=Math.floor((file.lastModified||Date.now())/1000)+2082844800;for(const offset of [50,58,66,74]){put16(item,offset,Math.floor(epoch/0x100000000));put32(item,offset+2,epoch>>>0);}
        tx(rfb,frame(101,j.id,item));
        let lastYield = performance.now();
        for(let pos=0;pos<file.size;) {
            const bytes=new Uint8Array(await file.slice(pos,pos+32768).arrayBuffer()); if(jobs.get(rfb)!==j)return;
            if(!bytes.length)throw error(t('本机文件未读取完整。'));const msg=new Uint8Array(bytes.length+4);put32(msg,0,bytes.length);msg.set(bytes,4);tx(rfb,frame(102,j.id,msg));
            pos+=bytes.length;onProgress?.(pos,file.size);j.touch();
            const buffered = () => rfb._sock._websocket?.bufferedAmount || 0;
            if (buffered() > MiB) {
                while (buffered() > MiB/2) {
                    if (jobs.get(rfb)!==j) return;
                    await new Promise(r=>setTimeout(r,8));
                }
                lastYield = performance.now();
            } else if (performance.now() - lastYield >= 6) {
                await new Promise(r=>setTimeout(r,0));
                lastYield = performance.now();
            }
            if (jobs.get(rfb)!==j) return;
        }
        if(jobs.get(rfb)!==j)return;j.finished=true;tx(rfb,frame(104,j.id));j.touch();
    };
    j.name=file.name;produce().catch(j.fail);return j.promise;
}
export async function downloadFile(rfb,remotePath,{onProgress,signal}={}) {
    const path=pathBytes(remotePath),name=leafName(remotePath.split('/').at(-1));const j=begin(rfb,'down',signal,onProgress);j.requestedName=name;
    try{tx(rfb,start(downloadCommand,j.id,path));}catch(e){j.fail(e);}return j.promise;
}
function handlePayload(rfb,p) {
    const j=jobs.get(rfb);if(!j || u32(p,4)!==j.id)return;
    try {
        if(u16(p,0)!==1)throw error(t('Mac 文件传输版本不受支持。'));const cmd=u16(p,2),b=p.subarray(8);
        if(j.dir==='up') {
            if(cmd===200){const status=view(b).getInt16(0);if(status)throw error(t('Mac 没有保存文件（{status}）。', {status}));if(!j.finished)throw error(t('Mac 提前结束了上传。'));const n=b.length>=4?u16(b,2):0;if(n>0 && n>b.length-4)throw error(t('Mac 返回的文件名不完整。'));j.done(n?leafName(td.decode(b.subarray(4,4+n))):j.name);}
            return;
        }
        if(cmd===100) {if(view(b).getBigUint64(8)>BigInt(maxFile) || view(b).getBigUint64(24)>1n || view(b).getBigUint64(40)>0n)throw error(fileLimitText);}
        else if(cmd===101){
            if(j.data || b.length<104 || b[0]!==1 || u16(b,92)!==0)throw error(fileLimitText);
            const n=u16(b,100);if(!n || n>255 || 104+n>b.length)throw error(t('Mac 返回了无效的文件名。'));
            j.name=leafName(td.decode(b.subarray(104,104+n)));if(j.name.normalize()!==j.requestedName.normalize())throw error(t('Mac 返回的文件与所选路径不符。'));
            const size=view(b).getBigUint64(42),resource=view(b).getBigUint64(34);if(size+resource>BigInt(maxFile))throw error(fileLimitText);
            j.data=new Uint8Array(Number(size));j.total=Number(size+resource);
        } else if(cmd===102 || cmd===103){
            if(!j.data)throw error(t('Mac 在文件信息之前发送了数据。')); let bytes;
            if(cmd===102){const n=u32(b,0);if(n!==b.length-4)throw error(t('文件分片长度不符。'));bytes=b.subarray(4);}
            else {const plain=u32(b,2),packed=u32(b,6);if(plain>4*MiB || packed!==b.length-10 || j.received+plain>j.total)throw error(t('文件压缩分片长度不符。'));j.inflater ||= new Inflator();j.inflater.setInput(b.subarray(10));bytes=j.inflater.inflate(plain);}
            if(j.received+bytes.length>j.total)throw error(t('Mac 发送了多余的文件数据。'));
            if(j.received<j.data.length) j.data.set(bytes.subarray(0,j.data.length-j.received),j.received);
            j.received+=bytes.length;j.onProgress?.(j.received,j.total);
        }else if(cmd===104){if((b.length && (b.length<4 || view(b).getInt32(0,true)!==0)) || !j.data || j.received!==j.total)throw error(t('Mac 没有完整发送所选文件。'));j.done({blob:new Blob([j.data]),name:j.name});return;}
        else return;j.touch();
    }catch(e){j.fail(e);}
}
export function readTransferMessage(rfb,type) {
    const s=rfb._sock,len=type===34?5:type===32?8:11;
    if(s.rQwait('Apple transfer header',len))return false;const h=s.rQpeekBytes(len);
    // C5: Mirra 0.21 discards server 0x20 with a four-byte prefix and u32 length.
    const size=type===34?u32(h,1):type===32?u32(h,4):u32(h,7);
    if((type===34 && (size<8 || size>MiB)) || (type===32 && size>16*MiB) || (type===30 && size>65536))return rfb._fail('Mac file transfer message exceeds limit');
    if(s.rQwait('Apple transfer payload',len+size))return false;s.rQskipBytes(len);
    if(type===34) handlePayload(rfb,s.rQshiftBytes(size));else s.rQskipBytes(size);return true;
}
