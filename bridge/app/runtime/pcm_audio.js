'use strict';

// TP Audio Router PCM subscriber.
//
// The self-contained router (tp-audio-router) owns the physical microphone, the
// voice chain and the LANStream profile audio rings, mixes them per tiktokTP
// profile and serves raw stereo 48 kHz float32 PCM over localhost TCP:
//   port = base + slot   (default 47610 + 1..3 -> 47611..47613)
//   packet = u32 LE frameCount, then frameCount * 2 f32 LE (L,R)
//
// This module subscribes to that socket and pushes each packet into MediaSDK
// via `ls_audio.CreatePCMAudio` / `ls_audio.UpdatePCM`, so tiktokTP needs NO
// virtual audio device or mixer software at all. The audio then goes through
// the normal per-channel controls (mute / volume / mono / monitorType).

const net = require('node:net');

const DEFAULT_PORT_BASE = 47610;
const SAMPLE_RATE = 48000;
const TARGET_FRAMES = 480; // 10 ms per packet from the router
const MAX_PACKET_FRAMES = 4800;
const MAX_BUFFER_BYTES = MAX_PACKET_FRAMES * 2 * 4 + 4;
const RECONNECT_MS = 700;
const MAX_PENDING_PACKETS = 4;

function routerPortForSlot(slot, base) {
  const n = Number(slot);
  if (!Number.isInteger(n) || n < 1 || n > 3) return 0;
  const b = Number.isFinite(Number(base)) && Number(base) > 0 ? Number(base) : DEFAULT_PORT_BASE;
  return b + n;
}

/** Parses zero or more complete packets from a buffer. Returns { packets, rest }. */
function parsePackets(buffer) {
  const packets = [];
  let offset = 0;
  while (buffer.length - offset >= 4) {
    const frames = buffer.readUInt32LE(offset);
    if (!frames || frames > MAX_PACKET_FRAMES) {
      // Desynchronised stream: drop everything so the next connection starts clean.
      return { packets, rest: Buffer.alloc(0), corrupt: true };
    }
    const bytes = frames * 2 * 4;
    if (buffer.length - offset - 4 < bytes) break;
    packets.push(buffer.subarray(offset + 4, offset + 4 + bytes));
    offset += 4 + bytes;
  }
  return { packets, rest: buffer.subarray(offset), corrupt: false };
}

/** Linear peak (0..1) of interleaved f32 LE stereo frames. */
function peakOfPacket(pcm) {
  let peak = 0;
  const n = pcm.length / 4;
  for (let i = 0; i < n; i++) {
    const a = Math.abs(pcm.readFloatLE(i * 4));
    if (a > peak) peak = a;
  }
  return peak > 1 ? 1 : peak;
}

/** Resolves the router TCP port for a tiktokTP audio channel.
 * Priority: explicit channel `device.routerPort` -> `pcm://host:port` id ->
 * (state.pcmRouterPortBase || 47610) + profile slot -> 47611. */
function resolveRouterEndpoint(slot, channel = {}, portBase) {
  const dev = channel && typeof channel === 'object' && channel.device && typeof channel.device === 'object' ? channel.device : {};
  const explicit = Number(dev.routerPort);
  if (Number.isInteger(explicit) && explicit > 0 && explicit < 65536) return { port: explicit, host: dev.host || '127.0.0.1' };
  const id = String(dev.id || channel.id || '').trim();
  const m = /^pcm:\/\/([^:/]+):(\d+)/i.exec(id);
  if (m) return { port: Number(m[2]), host: m[1] || '127.0.0.1' };
  const envSlot = Number(process.env.TTL_PROFILE_SLOT);
  const effectiveSlot = Number.isInteger(envSlot) && envSlot >= 1 && envSlot <= 3 ? envSlot : Number(slot) || 1;
  return { port: routerPortForSlot(effectiveSlot, portBase), host: '127.0.0.1' };
}

function createPcmAudioReceiver({
  callMediaSdk,
  state,
  slot = 1,
  channel = {},
  logger = () => {},
  host,
  portBase,
  applyControls,
} = {}) {
  const endpoint = resolveRouterEndpoint(slot, channel, portBase ?? state?.pcmRouterPortBase);
  const port = endpoint.port;
  const connectHost = host || endpoint.host || '127.0.0.1';
  const clientId = String(channel.id || `pcm_slot_${slot}`);
  let entry = null;
  let audioId = '';
  let socket = null;
  let closed = false;
  let connecting = false;
  let reconnectTimer = null;
  let pending = [];
  let inflight = false;
  let framesSent = 0;
  let lastPeak = 0;
  let lastPacketAt = 0;
  let lastError = '';
  let rest = Buffer.alloc(0);
  let hasSignal = false;

  // MediaSDK emits OnAudioPeakEvent for WASAPI sources; PCM channels have no
  // such event, so feed the UI VU meters from the router packets directly.
  // bridge.js stores { left, right, updatedAt } in dB-normalised space.
  const peakDb = (linear) => {
    if (!(linear > 0.0009)) return 0;
    return Math.max(0, Math.min(1, 1 + (20 * Math.log10(linear)) / 60));
  };
  const setState = (patch) => {
    if (!state || !state.audioChannelMap) return;
    if (entry) Object.assign(entry, patch);
    if (state.rawAudioPeaks && audioId) {
      const key = String(audioId);
      state.rawAudioPeaks.delete(key);
      state.rawAudioPeaks.set(key, {
        left: peakDb(lastPeak),
        right: peakDb(lastPeak),
        updatedAt: lastPacketAt,
      });
    }
  };

  async function start() {
    if (closed) return { started: false, audioId: '', reason: 'closed' };
    if (!port) return { started: false, audioId: '', reason: 'invalid-port' };
    // Recording/silence PCM (stream.js createRecordingAudio) may already hold
    // the audioChannelMap; the router channel is a normal audio channel.
    const audioUniAttr = {
      type: 3, // AUDIO_PCM
      audioTrack: 1,
      settingParam: { monitorType: 1 },
      captureParam: {},
    };
    const resp = await callMediaSdk('ls_audio.CreatePCMAudio', { audioUniAttr });
    audioId = String((resp && resp.audioId) || '');
    if (!audioId || audioId === '0') throw new Error('Could not create PCM audio channel.');
    entry = {
      audioId,
      audioCaptureId: '',
      kind: 'pcm',
      deviceId: `pcm://${connectHost}:${port}`,
      isLyrax: false,
      requestedLyrax: false,
      lastChannel: { ...channel, kind: 'mic' },
      _released: false,
      _controlQueue: null,
      filters: [],
      filterChain: [],
      speexFilterId: '',
      appliedSpeexDb: 0,
      mdspGraphDir: '',
      routerPcm: true,
      pcmFrames: 0,
      pcmConnected: false,
      pcmPackets: 0,
      pcmLastPacketAt: 0,
      pcmSocketConnected: false,
      pcmEndpoint: '',
      pcmSocketError: '',
      pcmSdkError: '',
    };
    entry.stopRouterPcm = stop;
    if (state && state.audioChannelMap) state.audioChannelMap.set(clientId, entry);
    if (applyControls) {
      try { await applyControls(callMediaSdk, entry); }
      catch (err) { await stop(); throw err; }
    }
    connect();
    return { started: true, audioId, port };
  }

  function connect() {
    if (closed || socket || connecting) return;
    connecting = true;
    const actualPort = require('./live_health').boundPort(connectHost, port);
    if (entry) entry.pcmEndpoint = `${connectHost}:${actualPort}`;
    const sock = net.createConnection({ host: connectHost, port: actualPort });
    sock.setNoDelay(true);
    // A healthy router sends packets even in silence. Reconnect a half-open socket.
    sock.setTimeout(3000, () => {
      if (entry) entry.pcmSocketError = 'Router không gửi dữ liệu trong 3 giây';
      sock.destroy();
    });
    let packetAt = Date.now();
    const watch = setInterval(() => {
      if (closed || socket !== sock) return;
      const mapped = require('./live_health').boundPort(connectHost, port, undefined, actualPort);
      if (mapped !== actualPort || Date.now() - packetAt > 3500) {
        sock.destroy();
      }
    }, 1000);
    watch.unref();
    sock.once('close', () => clearInterval(watch));
    socket = sock;
    rest = Buffer.alloc(0);
    sock.on('connect', () => {
      connecting = false;
      lastError = '';
      if (entry) {
        entry.pcmSocketConnected = true;
        entry.pcmEndpoint = `${connectHost}:${actualPort}`;
        entry.pcmSocketError = '';
        entry.pcmSdkError = '';
      }
      logger(`PCM audio P${slot}: connected to TP Audio Router ${connectHost}:${actualPort} audioId=${audioId}`);
    });
    sock.on('data', (chunk) => {
      if (closed || !audioId || socket !== sock) return;
      const combined = rest.length ? Buffer.concat([rest, chunk]) : chunk;
      const { packets, rest: tail, corrupt } = parsePackets(combined);
      rest = corrupt ? Buffer.alloc(0) : tail;
      if (corrupt) {
        if (entry) entry.pcmSocketError = 'Dữ liệu PCM sai định dạng';
        logger(`PCM audio P${slot}: stream from router was malformed; reconnecting`);
        sock.destroy();
        return;
      }
      for (const pcm of packets) {
        lastPeak = peakOfPacket(pcm);
        lastPacketAt = packetAt = Date.now();
        hasSignal = lastPeak > 0.0005;
        if (entry) {
          entry.pcmPackets += 1;
          entry.pcmLastPacketAt = lastPacketAt;
        }
        if (pending.length >= MAX_PENDING_PACKETS) pending.shift();
        pending.push(pcm);
      }
      pump();
    });
    sock.on('error', (err) => {
      connecting = false;
      lastError = String(err && err.message ? err.message : err);
      if (entry) {
        entry.pcmSocketConnected = false;
        entry.pcmConnected = false;
        entry.pcmSocketError = lastError;
      }
      if (socket === sock) socket = null;
      scheduleReconnect();
    });
    sock.on('close', () => {
      if (socket && socket !== sock) return;
      pending = [];
      lastPeak = 0;
      hasSignal = false;
      if (entry) {
        entry.pcmSocketConnected = false;
        entry.pcmConnected = false;
        entry.pcmPeak = 0;
        entry.pcmSignal = false;
      }
      if (!closed) setState({ pcmConnected: false, pcmPeak: 0, pcmSignal: false });
      connecting = false;
      if (socket === sock) socket = null;
      if (!closed) scheduleReconnect();
    });
  }

  function scheduleReconnect() {
    if (closed || reconnectTimer) return;
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      connect();
    }, RECONNECT_MS);
  }

  function pump() {
    if (inflight || !pending.length || !audioId || closed) return;
    // The router sends interleaved stereo f32; MediaSDK UpdatePCM expects
    // planar buffers: bufferL and bufferR each hold `frames` floats.
    const interleaved = pending.shift();
    const sourceSocket = socket;
    inflight = true;
    const frames = interleaved.length / 8;
    const left = Buffer.alloc(frames * 4);
    const right = Buffer.alloc(frames * 4);
    for (let f = 0; f < frames; f++) {
      interleaved.copy(left, f * 4, f * 8, f * 8 + 4);
      interleaved.copy(right, f * 4, f * 8 + 4, f * 8 + 8);
    }
    callMediaSdk('ls_audio.UpdatePCM', {
      audioId,
      captureParam: { samplePerSec: SAMPLE_RATE, frames, channels: 2, audioFormat: 8, channelLayout: 2, planes: 2 },
      buffer: { bufferL: left, bufferR: right },
    })
      .then(() => {
        if (closed || sourceSocket !== socket) return;
        framesSent += frames;
        if (entry && !closed && socket && !socket.destroyed) {
          entry.pcmFrames = framesSent;
          entry.pcmConnected = true;
          entry.pcmSignal = hasSignal;
          entry.pcmPeak = lastPeak;
          entry.pcmLastPacketAt = lastPacketAt;
          entry.pcmSocketError = '';
          entry.pcmSdkError = '';
          setState({});
        }
        if (state && state.activeAudioIds && audioId && !state.activeAudioIds.includes(audioId)) {
          state.activeAudioIds.push(audioId);
        }
      })
      .catch((err) => {
        lastError = String(err && err.message ? err.message : err);
        if (entry) {
          entry.pcmConnected = false;
          entry.pcmSdkError = lastError;
        }
        // SDK rejected the frame (e.g. channel closing): stop pumping until reconnect.
      })
      .finally(() => {
        inflight = false;
        pump();
      });
  }

  async function stop() {
    closed = true;
    if (reconnectTimer) { clearTimeout(reconnectTimer); reconnectTimer = null; }
    if (socket) { try { socket.destroy(); } catch {} socket = null; }
    pending = [];
    if (entry && state?.audioChannelMap?.get(clientId) === entry) {
      state.audioChannelMap.delete(clientId);
    }
    if (entry) entry._released = true;
    if (audioId) {
      await callMediaSdk('ls_audio.RemoveAudio', { audioId }).catch(() => {});
      const id = audioId;
      audioId = '';
      if (state && Array.isArray(state.activeAudioIds)) {
        state.activeAudioIds = state.activeAudioIds.filter((x) => String(x) !== id);
      }
    }
    entry = null;
  }

  return {
    slot,
    port,
    clientId,
    start,
    stop,
    get audioId() { return audioId; },
    get stats() { return { framesSent, hasSignal, lastPeak, lastError, connected: Boolean(socket && !socket.destroyed) }; },
    _connect: connect,
  };
}

module.exports = {
  DEFAULT_PORT_BASE,
  SAMPLE_RATE,
  TARGET_FRAMES,
  routerPortForSlot,
  resolveRouterEndpoint,
  parsePackets,
  peakOfPacket,
  createPcmAudioReceiver,
};
