// SPDX-License-Identifier: MPL-2.0
// Replay the production JS state machine with fake socket, display and clock.
// No media keys, real addresses, or human input are recorded in the vectors.
import { mock } from 'node:test';
import { HpSession } from '../../../vendor/viewer/ard/hp/session.js';
import { makeAnswer, messageOne, ports } from './negotiation.mjs';

const answers = new Map();
const ops = {
    open:['open','encrypt','hello'],
    first:['open','encrypt','hello','answer4','present'],
    single:['open','encrypt','hello','answer1','present'],
};

export async function sessionVectors(row) {
    for (const count of [1,4]) answers.set(count,await makeAnswer({count}));
    const scenarios = [
        ['gated','h264',4,false,false,['hello','hello','open','+4999','encrypt','ports','answer4','present','close']],
        ['delayed-port','hevc',4,false,false,['ports','hello','encrypt','open','answer4','present','ports','close']],
        ['no-media','hevc',4,false,false,['encrypt','hello','+2999','+1']],
        ['no-encryption','hevc',4,false,false,['open','hello','+4999','+1']],
        ['no-message','hevc',4,false,false,['open','encrypt','+5000']],
        ['grace','hevc',4,false,false,['open','encrypt','grace','+5000','+4999','hello','answer4','present']],
        ['grace-timeout','hevc',4,false,false,['open','encrypt','grace','+5000','+5000']],
        ['bad-greeting','hevc',4,false,false,['open','encrypt','badhello']],
        ['bad-answer','hevc',4,false,false,[...ops.open,'badanswer']],
        ['no-answer','hevc',4,false,false,[...ops.open,'+5000']],
        ['fallback-one','h264',4,true,false,[...ops.open,'+5000','answer1','present']],
        ['fallback-four','h264',1,true,false,[...ops.open,'badanswer','answer4','present']],
        ['fallback-end','h264',1,true,false,[...ops.open,'+5000','+5000']],
        ['fallback-auto','hevc',4,false,true,[...ops.open,'+5000','+5000','answer4','present']],
        ['hidden-answer','h264',1,true,false,[...ops.open,'hide','+5000','show','+5000']],
        ['hidden-close','h264',1,true,false,[...ops.open,'hide','+5000','close','show']],
        ['first-timeout','hevc',4,false,false,[...ops.open,'answer4','+5050']],
        ['retry-picture','h264',1,true,false,[...ops.open,'answer1','+5050','answer4','present']],
        ['retry-end','h264',1,true,false,[...ops.open,'answer1','+5050','answer4','+5050']],
        ['resize','h264',4,true,false,[...ops.first,'resize','resize','ports','+4000','answer4','resize','present','resize','close']],
        ['resize-reject','h264',4,true,false,[...ops.first,'resize','badanswer','resize','+5050','close']],
        ['resize-timeout','hevc',4,false,false,[...ops.first,'resize','answer4','+2550','answer4','present']],
        ['resize-hidden','hevc',4,false,false,[...ops.first,'resize','answer4','hide','+20000','show','+2450','+100','hide','+20000','show','+5050']],
        ['stale-error','hevc',4,false,false,[...ops.first,'stalled','decoder','answer4','present']],
        ['frozen','hevc',4,false,false,[...ops.first,'+3050','+5050']],
        ['presenter','hevc',4,false,true,[...ops.first,'presentation','answer4','present','presentation','answer1','present']],
        ['gpu','hevc',4,false,true,[...ops.first,...Array(3).fill(['gpu-pressure','answer4','present']).flat(),'gpu-pressure']],
        ['gaps','hevc',4,false,true,[...ops.first,'gap','answer4','present','gap','answer4','present','gap','answer1','present','gap']],
        ['auto-decoder','hevc',4,false,true,[...ops.first,'decoder','answer1','present','decoder','answer1','present']],
        ['timeout-recovery','h264',1,true,false,[...ops.single,'stalled','+5050']],
        ['held-picture','hevc',4,false,false,[...ops.first,'hold','+10000','restart','answer4','present']],
    ];
    for (const [name,codec,stripes,fallback,auto,events] of scenarios) {
        mock.timers.enable({apis:['setTimeout','setInterval','Date'],now:0});
        let ws, sink, offers=0, grace=false;
        const pending=new Set(), changes=[], states=[];
        const visibility=Object.assign(new EventTarget(),{hidden:false});
        class Socket {
            constructor(_url,protocol){ws=this;this.protocol=protocol;}
            close(){}
            send(){}
        }
        const session=new HpSession({
            WebSocketImpl:Socket,mediaUrl:'ws://fixture.invalid/media',now:()=>Date.now(),
            holdOffer:true,videoCodecs:[codec],requestedStripes:stripes,allowStripeFallback:fallback,autoHevcFallback:auto,
            canWaitForVirtualDisplay:()=>grace,visibility,sendOffer:()=>offers++,
            onState:(state,why)=>states.push(why?state+'-'+why:state),
            onResize:(active,presented)=>changes.push(active?'begin':presented?'shown':'cancel'),
            createSink:options=>(sink={options,close(){},holdPicture(){},push(){}}),
        });
        // Wait only for already scheduled asynchronous work, including zlib
        // and WebCrypto, without changing the clock or any outcome.
        for (const key of ['_prepareOffer','_startMedia','_swapMedia']){
            const real=session[key].bind(session);
            session[key]=(...args)=>{
                const p=real(...args);
                pending.add(p);
                p.then(()=>pending.delete(p),()=>pending.delete(p));
                return p;
            };
        }
        try {
            row('session',name,codec,stripes,fallback,auto);
            session.start();
            for (const op of events) {
                switch(op) {
                    case 'open': ws.onopen?.(); break;
                    case 'encrypt':session.releaseOffer();break;
                    case 'hello':session.handleMessage1(messageOne());break;
                    case 'badhello':session.handleMessage1(Uint8Array.of(0));break;
                    case 'ports':session.handleAnswer(ports);break;
                    case 'answer1':case 'answer4':session.handleAnswer(answers.get(Number(op.at(-1))));break;
                    case 'badanswer':session.handleAnswer(Uint8Array.of(0));break;
                    case 'present':(sink.options.onFirstPicture??sink.options.onFirstFrame)();break;
                    case 'close':session.close();break;
                    case 'grace':grace=true;break;
                    case 'resize':session.reoffer();break;
                    case 'hide':case 'show':visibility.hidden=op==='hide';visibility.dispatchEvent(new Event('visibilitychange'));break;
                    case 'hold':session.holdVirtualPicture();break;
                    case 'restart':session.restartVirtualPicture();break;
                    case 'gap':session._streamingFail('stalled','fixture',true);break;
                    case 'decoder':case 'presentation':case 'stalled':case 'gpu-pressure':session._streamingFail(op,'fixture');break;
                    default:if(!op.startsWith('+'))throw Error(op);mock.timers.tick(Number(op.slice(1)));
                }
                do {
                    await Promise.allSettled([...pending]);
                    await new Promise(resolve=>setImmediate(resolve));
                } while(pending.size);
                row('event',op,Date.now(),session.state,states.join(','),changes.join(','),offers,session._requestedStripes,session._videoCodecs[0],session.reoffering(),!!session.stats.message1Grace);
            }
        } finally {session.close();mock.timers.reset();}
    }
}
