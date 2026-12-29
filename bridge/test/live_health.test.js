'use strict';
const {test}=require('node:test');
const assert=require('node:assert/strict');
const {check}=require('../app/runtime/live_health');
const ready={lan:{video:true,width:1920,height:1080,fps:60,audio:true},video:true,net:{ping:4,jitter:1,loss:0},router:{preferredPort:47611,port:47611,active:true,enabled:true,connected:true,signal:true,micOn:true,mic:-25},pcm:true};
test('healthy profile passes including mic and LAN',()=>assert.deepEqual(check(ready),{ok:true,errors:[],warnings:[]}));
test('preflight blocks missing video, stale or muted PCM and missing LAN',()=>{
 for(const patch of [{video:false},{pcm:false},{muted:true},{lan:null},{router:null},{lan:{...ready.lan,fps:0}},{lan:{...ready.lan,audio:false}}])
  assert.equal(check({...ready,...patch}).ok,false);
});
test('silence and jitter warn without blocking connection',()=>{
 const v=check({...ready,router:{...ready.router,signal:false,mic:-90},net:{ping:5,loss:7}});
 assert.equal(v.ok,true);assert.equal(v.warnings.length,3);
});
test('old router without bound port asks to update Router instead of blaming PCM',()=>{
 const old={...ready.router};delete old.port;
 const v=check({...ready,router:old,pcm:false});
 assert.equal(v.ok,false);
 assert.deepEqual(v.errors,['TP Audio Router quá cũ, hãy cập nhật lên bản 1.3.3 trở lên']);
});
test('router that failed to open PCM port reports only that root cause',()=>{
 const v=check({...ready,router:{...ready.router,port:0},pcm:false});
 assert.equal(v.ok,false);
 assert.deepEqual(v.errors,['TP Audio Router chưa mở được cổng PCM']);
});
test('compatible active router with missing PCM reports PCM',()=>{
 const v=check({...ready,pcm:false});
 assert.equal(v.ok,false);
 assert.deepEqual(v.errors,['tiktokTP chưa nhận dữ liệu PCM']);
});
test('compatible router with no PCM client reports the missing connection',()=>{
 const v=check({...ready,router:{...ready.router,connected:false},pcm:false});
 assert.equal(v.ok,false);
 assert.deepEqual(v.errors,['Router chưa có kết nối PCM ở cổng 47611']);
});
test('missing Router PCM client includes the local PCM diagnostic',()=>{
 const v=check({...ready,router:{...ready.router,connected:false},pcm:false,pcmReason:'tiktokTP chưa kết nối được Router PCM (127.0.0.1:47611): connect ECONNREFUSED'});
 assert.equal(v.ok,false);
 assert.deepEqual(v.errors,['Router chưa có kết nối PCM ở cổng 47611 — tiktokTP chưa kết nối được Router PCM (127.0.0.1:47611): connect ECONNREFUSED']);
});
test('PCM failure reason replaces the generic message when provided',()=>{
 const v=check({...ready,pcm:false,pcmReason:'Router đã gửi PCM nhưng MediaSDK chưa nhận'});
 assert.equal(v.ok,false);
 assert.deepEqual(v.errors,['Router đã gửi PCM nhưng MediaSDK chưa nhận']);
});
