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
