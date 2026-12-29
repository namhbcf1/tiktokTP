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
function check({lan,net,router,pcm,muted,video,pcmReason}) {
  const errors=[], warnings=[];
  if (!video || !lan?.video || lan.width!==1920 || lan.height!==1080 || !(lan.fps>0))
    errors.push('Chưa có hình LANStream 1080p đang chạy');
  else if (lan.fps<55) warnings.push('FPS nguồn dưới 55');
  if (!lan?.audio) errors.push('Mất kết nối tiếng Máy 1');
  const port = router?.port;
  const hasBoundPort = !!router && Object.prototype.hasOwnProperty.call(router, 'port');
  const validPort = hasBoundPort && Number.isInteger(port) && port >= 0 && port <= 65535;
  let routerReady = false;
  if (!router) errors.push('Không nhận được trạng thái TP Audio Router');
  else if (!validPort) errors.push('TP Audio Router quá cũ, hãy cập nhật lên bản 1.3.3 trở lên');
  else if (port === 0) errors.push('TP Audio Router chưa mở được cổng PCM');
  else if (!router.enabled) errors.push('Kênh game đang tắt trong TP Audio Router');
  else if (!router.active) errors.push('TP Audio Router chưa nhận tiếng game từ LANStream');
  else if (router.connected === false) errors.push('Router chưa có kết nối PCM ở cổng '+port+(pcmReason?' — '+pcmReason:''));
  else routerReady = true;
  if (muted) errors.push('Kênh PCM đang tắt tiếng trong tiktokTP');
  else if (!pcm && routerReady) errors.push(pcmReason || 'tiktokTP chưa nhận dữ liệu PCM');
  if (router && !router.signal) warnings.push('Game đang im lặng');
  if (router?.micOn && router.mic<=-68) warnings.push('Chưa thấy tín hiệu mic');
  if (net?.loss>=3 || net?.jitter>8 || net?.ping>35) warnings.push('Mạng dao động');
  if (net?.ping==null) warnings.push('Chưa đo được mạng');
  return {ok:errors.length===0,errors,warnings};
}
function isRouterPcmChannel(ch) {
  const dev = ch?.device || {};
  return String(ch?.kind).trim().toLowerCase() === 'pcm' || dev.routerPcm === true ||
    (Number.isFinite(+dev.routerPort) && +dev.routerPort > 0) || /^pcm:\/\//i.test(String(dev.id || '').trim());
}

function sceneAudio(layers, channels, n = slot()) {
  const list = Array.isArray(channels) ? channels : [];
  const expected = n === 1 ? 'LANStream Capture Card' : 'LANStream Capture P' + n;
  if (!layers.some(l => l.visible !== false &&
      String(l.payload?.name || l.payload?.id || '').trim().toLowerCase() === expected.toLowerCase())) return list;
  const id = 'aud_router_pcm_p' + n;
  const port = 47610 + n;
  const device = { routerPcm: true, routerPort: port, id: 'pcm://127.0.0.1:' + port };
  const result = list.filter(Boolean).map(ch => {
    const dev = ch.device_payload || ch.devicePayload || {};
    const uri = ch.deviceId || ch.device_id || dev.id;
    const candidate = { ...ch, device: { ...dev, id: uri, ...ch.device } };
    if (isRouterPcmChannel(candidate)) {
      const requested = Number(candidate.device.routerPort ||
        String(candidate.device.id || '').split(':').pop());
      const local = !candidate.device.host || ['127.0.0.1','localhost'].includes(candidate.device.host);
      if (local && [47611,47612,47613].includes(requested) &&
          (!candidate.device.id || /^pcm:\/\/(localhost|127\.0\.0\.1):/i.test(candidate.device.id))) {
        candidate.device = { ...candidate.device, ...device };
      }
      return { ...candidate, id: ch.id || id };
    }
    return ch.id === id ? { ...ch, device } : ch;
  });
  if (!result.some(isRouterPcmChannel)) {
    result.push({ id, kind: 'pcm', device, volume: 1, muted: false });
  }
  // Duplicate saved channels must not double the mix or override a mute.
  const routers = result.filter(isRouterPcmChannel);
  if (routers.length > 1) {
    const keep = routers.find(c => c.muted || Number(c.volume) === 0) ||
      routers.find(c => c.id === id) || routers[0];
    return result.filter(c => !isRouterPcmChannel(c) || c === keep);
  }
  return result;
}

async function beforeLive(state,layers,channels) {
  const n=slot();
  const cams=layers.filter(l=>/^LANStream Capture (Card|P[23])$/i.test(String(l.payload?.name||l.payload?.id||'').trim()));
  if (!cams.length) return;
  const expected=n===1?'LANStream Capture Card':'LANStream Capture P'+n;
  const ch=channels.find(isRouterPcmChannel);
  const entry=ch && state.audioChannelMap.get(String(ch.id));
  const startError=ch && state.pcmStartErrors?.get(String(ch.id));
  const first=entry?.pcmFrames||0;
  const firstPackets=entry?.pcmPackets||0;
  const end=Date.now()+12000;
  let result;
  do {
    const packets=entry?.pcmPackets||0;
    const fresh=Boolean(entry?.pcmLastPacketAt && Date.now()-entry.pcmLastPacketAt<1500);
    const pcm=entry?.pcmConnected && entry.pcmFrames>first && fresh;
    let pcmReason='';
    if (!ch) pcmReason='Không tìm thấy kênh Router PCM trong profile P'+n;
    else if (!entry) pcmReason=startError?'Không tạo được kênh PCM: '+startError:'Kênh đã cấu hình nhưng chưa có bộ nhận PCM ở P'+n;
    else if (entry.pcmSdkError) pcmReason='MediaSDK chưa nhận PCM: '+entry.pcmSdkError;
    else if (!entry.pcmSocketConnected) pcmReason='tiktokTP chưa kết nối được Router PCM'+(entry.pcmEndpoint?' ('+entry.pcmEndpoint+')':'')+(entry.pcmSocketError?': '+entry.pcmSocketError:'');
    else if (packets<=firstPackets) pcmReason='Router chưa gửi gói PCM tới tiktokTP'+(entry.pcmEndpoint?' ('+entry.pcmEndpoint+')':'');
    else if (!(entry.pcmFrames>first)) pcmReason='Router đã gửi PCM nhưng MediaSDK chưa nhận';
    else if (!fresh) pcmReason='Router ngừng gửi PCM';
    result=check({lan:read('lan'+n),net:read('net'+n),router:read('router')?.slots?.[n-1],pcm,pcmReason,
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
function boundPort(host, preferred, health, fallback = preferred) {
  if (health === undefined) health = read('router');
  if (!['127.0.0.1','localhost'].includes(host) || !Array.isArray(health?.slots)) return fallback;
  let slot = health.slots.find(s => s?.preferredPort === preferred);
  if (!slot && health.slots.length === 3) {
    // Router may be configured with another port_base; the profile slot is still
    // the source of truth for P1/P2/P3 (47611/47612/47613).
    const idx = [47611,47612,47613].indexOf(preferred);
    if (idx >= 0) slot = health.slots[idx];
  }
  const port = slot?.port;
  return Number.isInteger(port) && port > 0 && port <= 65535 ? port : fallback;
}
module.exports={slot,sceneAudio,isRouterPcmChannel,check,beforeLive,boundPort};
