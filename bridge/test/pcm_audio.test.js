'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const net = require('node:net');
const pcm = require('../app/runtime/pcm_audio.js');

test('router fallback works without a device, custom base or global state', () => {
  const old = process.env.TTL_PROFILE_SLOT;
  delete process.env.TTL_PROFILE_SLOT;
  try {
    for (const slot of [1, 2, 3]) {
      assert.equal(pcm.resolveRouterEndpoint(slot).port, 47610 + slot);
    }
  } finally {
    if (old !== undefined) process.env.TTL_PROFILE_SLOT = old;
  }
});

// Pure PCM payload (frames*2 f32 LE) as the receiver passes to peakOfPacket/UpdatePCM.
function payload(samples) {
  const buf = Buffer.alloc(samples.length * 4);
  for (let i = 0; i < samples.length; i++) buf.writeFloatLE(samples[i], i * 4);
  return buf;
}
// Framed router packet: u32 frame count + payload.
function packet(samples) {
  const frames = samples.length / 2;
  const body = payload(samples);
  const buf = Buffer.alloc(4 + body.length);
  buf.writeUInt32LE(frames, 0);
  body.copy(buf, 4);
  return buf;
}

test('routerPortForSlot maps slots 1..3 to base+1..base+3 and rejects others', () => {
  assert.equal(pcm.routerPortForSlot(1, 47610), 47611);
  assert.equal(pcm.routerPortForSlot(2, 47610), 47612);
  assert.equal(pcm.routerPortForSlot(3, 47610), 47613);
  assert.equal(pcm.routerPortForSlot('2'), 47612);
  assert.equal(pcm.routerPortForSlot(0), 0);
  assert.equal(pcm.routerPortForSlot(4), 0);
  assert.equal(pcm.routerPortForSlot(1), 47611);
});

test('parsePackets splits multiple packets and keeps a partial tail', () => {
  const a = packet([0.5, -0.5, 0.25, -0.25]);
  const b = packet([0.1, 0.2, 0.3, 0.4]);
  const combined = Buffer.concat([a, b.subarray(0, 5)]);
  const { packets, rest, corrupt } = pcm.parsePackets(combined);
  assert.equal(corrupt, false);
  assert.equal(packets.length, 1);
  assert.equal(packets[0].length, 16);
  assert.equal(rest.length, 5);
  const second = pcm.parsePackets(Buffer.concat([rest, b.subarray(5)]));
  assert.equal(second.packets.length, 1);
  assert.equal(second.rest.length, 0);
  assert.ok(Math.abs(second.packets[0].readFloatLE(0) - 0.1) < 1e-6);
});

test('parsePackets flags a corrupt frame count as desynchronised', () => {
  const bad = Buffer.alloc(8);
  bad.writeUInt32LE(999999, 0);
  const r = pcm.parsePackets(bad);
  assert.equal(r.corrupt, true);
  assert.equal(r.packets.length, 0);
});

test('peakOfPacket reports the maximum absolute sample', () => {
  assert.ok(Math.abs(pcm.peakOfPacket(payload([0.0, -0.75, 0.5, 0.2])) - 0.75) < 1e-6);
  assert.ok(pcm.peakOfPacket(payload([0, 0])) === 0);
});

test('createPcmAudioReceiver creates a PCM channel and pushes router packets into MediaSDK', async () => {
  // Fake router: serves two packets then closes.
  const srv = net.createServer((sock) => {
    sock.write(packet([0.25, -0.25, 0.125, -0.125]));
    sock.write(packet([0.5, 0.5, 0.5, 0.5]));
  });
  await new Promise((res) => srv.listen(0, '127.0.0.1', res));
  const port = srv.address().port;

  const calls = [];
  const state = { audioChannelMap: new Map(), activeAudioIds: [], rawAudioPeaks: new Map() };
  const callMediaSdk = async (method, params) => {
    calls.push({ method, params });
    if (method === 'ls_audio.CreatePCMAudio') return { audioId: 'audio-42' };
    if (method === 'ls_audio.UpdatePCM') return {};
    if (method === 'ls_audio.RemoveAudio') return {};
    throw new Error('unexpected ' + method);
  };
  const rx = pcm.createPcmAudioReceiver({
    callMediaSdk,
    state,
    slot: 1,
    channel: { id: 'aud_router_pcm_p1', volume: 1, muted: false, monitorType: 1 },
    portBase: port - 1,
  });
  const started = await rx.start();
  assert.equal(started.started, true);
  assert.equal(started.audioId, 'audio-42');
  assert.equal(started.port, port);
  assert.equal(state.audioChannelMap.get('aud_router_pcm_p1').routerPcm, true);

  // Wait for the two packets to be pumped.
  for (let i = 0; i < 100; i++) {
    if (rx.stats.framesSent >= 4) break;
    await new Promise((r) => setTimeout(r, 20));
  }
  const create = calls.find((c) => c.method === 'ls_audio.CreatePCMAudio');
  assert.equal(create.params.audioUniAttr.type, 3);
  assert.equal(create.params.audioUniAttr.audioTrack, 1);
  const updates = calls.filter((c) => c.method === 'ls_audio.UpdatePCM');
  assert.ok(updates.length >= 2);
  const u = updates[0].params;
  assert.equal(u.audioId, 'audio-42');
  assert.deepEqual(u.captureParam, { samplePerSec: 48000, frames: 2, channels: 2, audioFormat: 8, channelLayout: 2, planes: 2 });
  // Interleaved (L,R,L,R) input is de-interleaved into planar L and R buffers.
  assert.equal(u.buffer.bufferL.length, 8);
  assert.equal(u.buffer.bufferR.length, 8);
  assert.equal(u.buffer.bufferL.readFloatLE(0), 0.25);
  assert.equal(u.buffer.bufferL.readFloatLE(4), 0.125);
  assert.equal(u.buffer.bufferR.readFloatLE(0), -0.25);
  assert.equal(u.buffer.bufferR.readFloatLE(4), -0.125);
  assert.equal(rx.stats.hasSignal, true);
  assert.ok(state.activeAudioIds.includes('audio-42'));
  assert.ok(state.rawAudioPeaks.get('audio-42').left > 0);

  await rx.stop();
  assert.ok(calls.some((c) => c.method === 'ls_audio.RemoveAudio' && c.params.audioId === 'audio-42'));
  assert.equal(state.audioChannelMap.size, 0);
  assert.ok(!state.activeAudioIds.includes('audio-42'));
  srv.close();
});

test('createPcmAudioReceiver keeps running and reconnects when the router is unavailable', async () => {
  const calls = [];
  const state = { audioChannelMap: new Map(), activeAudioIds: [] };
  const callMediaSdk = async (method) => {
    calls.push(method);
    if (method === 'ls_audio.CreatePCMAudio') return { audioId: 'audio-7' };
    return {};
  };
  // Pick a free port then close it so the connection is refused.
  const tmp = net.createServer();
  await new Promise((res) => tmp.listen(0, '127.0.0.1', res));
  const port = tmp.address().port;
  await new Promise((res) => tmp.close(res));
  const rx = pcm.createPcmAudioReceiver({ callMediaSdk, state, slot: 2, channel: { id: 'aud_router_pcm_p2' }, portBase: port - 2 });
  const started = await rx.start();
  assert.equal(started.started, true);
  await new Promise((r) => setTimeout(r, 150));
  assert.equal(rx.stats.connected, false);
  await rx.stop();
  assert.ok(calls.includes('ls_audio.CreatePCMAudio'));
});
