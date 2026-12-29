'use strict';
const fs = require('node:fs');
const path = require('node:path');
const slot = () => [1,2,3].includes(+process.env.TTL_PROFILE_SLOT) ? +process.env.TTL_PROFILE_SLOT : 1;
function root() { return process.env.LOCALAPPDATA && path.join(process.env.LOCALAPPDATA,'TPHealth'); }
function read(name,age=5500) {
  try {
    const file=path.join(root(),name+'.json');
    if(Date.now()-fs.statSync(file).mtimeMs>age) return null;
    return JSON.parse(fs.readFileSync(file,'utf8'));
  } catch { return null; }
}
function check({lan,net,router,pcm,muted,video}) {
  const errors=[], warnings=[];
  if (!video || !lan?.video || lan.width!==1920 || lan.height!==1080 || !(lan.fps>0))
    errors.push('Chưa có hình LANStream 1080p đang chạy');
  else if (lan.fps<55) warnings.push('FPS nguồn dưới 55');
  if (!lan?.audio) errors.push('Mất kết nối tiếng Máy 1');
  if (!router?.active || !router?.enabled) errors.push('Kiểm tra kênh game của TP Audio Router');
  if (!pcm || muted) errors.push('Kênh PCM chưa vào tiktokTP hoặc đã tắt tiếng');
  if (router && !router.signal) warnings.push('Game đang im lặng');
  if (router?.micOn && router.mic<=-68) warnings.push('Chưa thấy tín hiệu mic');
  if (net?.loss>=3 || net?.jitter>8 || net?.ping>35) warnings.push('Mạng dao động');
  if (net?.ping==null) warnings.push('Chưa đo được mạng');
  return {ok:errors.length===0,errors,warnings};
}
async function beforeLive(state,layers,channels) {
  const n=slot();
  const cams=layers.filter(l=>/^LANStream Capture (Card|P[23])$/i.test(String(l.payload?.name||l.payload?.id||'').trim()));
  if (!cams.length) return;
  const expected=n===1?'LANStream Capture Card':'LANStream Capture P'+n;
  const ch=channels.find(c=>c.device?.routerPcm || String(c.device?.id||'').startsWith('pcm://'));
  const entry=ch && state.audioChannelMap.get(String(ch.id));
  const first=entry?.pcmFrames||0;
  const end=Date.now()+5500;
  let result;
  do {
    const pcm=entry?.pcmConnected && entry.pcmFrames>first && Date.now()-entry.pcmLastPacketAt<1500;
    result=check({lan:read('lan'+n),net:read('net'+n),router:read('router')?.slots?.[n-1],pcm,
      muted:ch?.muted || Number(ch?.volume)===0,
      video:cams.every(l=>String(l.payload.name||l.payload.id).trim().toLowerCase()===expected.toLowerCase() &&
        state.visualLayerMap.get(String(l.id))?.visualId)});
    if (result.ok || Date.now()>=end) break;
    await new Promise(r=>setTimeout(r,200));
  } while (true);
  try { fs.writeFileSync(path.join(root(),'pre'+n+'.json'),JSON.stringify(result)); } catch {}
  if(!result.ok) throw new Error('P'+n+' · '+result.errors.join(' · '));
  return result;
}
module.exports={check,beforeLive};
