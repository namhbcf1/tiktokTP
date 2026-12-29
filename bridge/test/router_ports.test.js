const test = require('node:test');
const assert = require('node:assert/strict');
const {boundPort} = require('../app/runtime/live_health');

test('only remap the matching local PCM endpoint', () => {
  const health = {slots:[{preferredPort:47613,port:52000}]};
  assert.equal(boundPort('127.0.0.1',47613,health),52000);
  assert.equal(boundPort('127.0.0.1',47612,health),47612);
  assert.equal(boundPort('remote',47613,health),47613);
  for (const port of [0,-1,65536,'52000',undefined]) {
    health.slots[0].port = port;
    assert.equal(boundPort('localhost',47613,health),47613);
  }
});
test('follows the profile slot when Router uses a custom port base', () => {
  const health = {slots:[{preferredPort:48611,port:48611},{preferredPort:48612,port:48612},{preferredPort:48613,port:52003}]};
  assert.equal(boundPort('127.0.0.1',47611,health),48611);
  assert.equal(boundPort('127.0.0.1',47612,health),48612);
  assert.equal(boundPort('127.0.0.1',47613,health),52003);
  assert.equal(boundPort('remote-host',47613,health),47613);
  health.slots[2].port = 0;
  assert.equal(boundPort('127.0.0.1',47613,health),47613);
});

test('restore missing LAN PCM by slot without duplicating or unmuting configured channels', () => {
  const {sceneAudio,isRouterPcmChannel} = require('../app/runtime/live_health');
  for (const n of [1,2,3]) {
    const layers = [{payload:{name:n===1?'LANStream Capture Card':'LANStream Capture P'+n}}];
    const [ch] = sceneAudio(layers,[],n);
    assert.equal(ch.device.routerPort,47610+n);
    assert.deepEqual(sceneAudio([],[],n),[]);
    assert.deepEqual(sceneAudio(layers,[],n===1?2:1),[]);
    for (const old of [{device_payload:ch.device},{deviceId:ch.device.id},{kind:'pcm'},{device:{routerPort:47610+n}},{id:ch.id}]) {
      const result = sceneAudio(layers,[{id:'existing',muted:true,...old}],n);
      assert.equal(result.length,1);
      assert.ok(isRouterPcmChannel(result[0]));
      assert.equal(result[0].muted,true);
    }
  }
});

test('P3 repairs P1 device and keeps mute on duplicates', () => {
  const {sceneAudio} = require('../app/runtime/live_health');
  const wrong = {id:'old',device:{id:'pcm://127.0.0.1:47611',routerPort:47611}};
  const repaired = sceneAudio([{payload:{name:'LANStream Capture P3'}}],
    [wrong, {...wrong, id:'other', muted:true}],3);
  assert.equal(repaired.length,1);
  assert.equal(repaired[0].device.routerPort,47613);
  assert.equal(repaired[0].muted,true);
});

test('real TCP recovers from stalled Router and a changed port', async t => {
  const net = require('node:net');
  const fs = require('node:fs');
  const os = require('node:os');
  const path = require('node:path');
  const pcm = require('../app/runtime/pcm_audio');
  const root = fs.mkdtempSync(path.join(os.tmpdir(),'router-test-'));
  const old = process.env.LOCALAPPDATA;
  process.env.LOCALAPPDATA = root;
  fs.mkdirSync(path.join(root,'TPHealth'));
  const state = {audioChannelMap:new Map(),activeAudioIds:[]};
  const servers = [], sockets = [];
  let rx;
  t.after(async () => {
    await rx?.stop();
    sockets.forEach(s => s.destroy());
    servers.forEach(s => s.close());
    if (old === undefined) delete process.env.LOCALAPPDATA;
    else process.env.LOCALAPPDATA = old;
    fs.rmSync(root,{recursive:true,force:true});
  });
  const serve = async () => {
    const server = net.createServer(s => { sockets.push(s); s.on('error',()=>{}); });
    servers.push(server);
    await new Promise(resolve => server.listen(0,'127.0.0.1',resolve));
    return server.address().port;
  };
  const preferredPort = await serve();
  const alternate = await serve();
  const map = port => fs.writeFileSync(path.join(root,'TPHealth/router.json'),
    JSON.stringify({slots:[{preferredPort,port}]}));
  const waitFor = async predicate => {
    for (let i=0;i<120;i++) {
      if (predicate()) return;
      await new Promise(resolve => setTimeout(resolve,50));
    }
    assert.fail('PCM did not recover');
  };
  map(preferredPort);
  rx = pcm.createPcmAudioReceiver({state,slot:3,channel:{id:'test',device:{routerPort:preferredPort}},
    callMediaSdk: async () => ({audioId:'mock'})});
  await rx.start();
  await waitFor(()=>sockets.length===2);
  map(alternate);
  await waitFor(()=>sockets.some(s=>s.localPort===alternate));
  const packet = Buffer.alloc(4+480*8);
  packet.writeUInt32LE(480);
  sockets.find(s=>s.localPort===alternate).write(packet);
  await waitFor(()=>state.audioChannelMap.get('test').pcmFrames===480);
  assert.equal(state.audioChannelMap.get('test').pcmEndpoint,'127.0.0.1:'+alternate);
});
