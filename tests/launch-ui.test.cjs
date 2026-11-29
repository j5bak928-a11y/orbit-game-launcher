'use strict';
const test=require('node:test');
const assert=require('node:assert/strict');
const fs=require('node:fs');
const path=require('node:path');
const vm=require('node:vm');
function fixture(){
 const source=fs.readFileSync(path.join(__dirname,'../src/ui/app.js'),'utf8');
 const code=source.slice(source.indexOf('const launchTimers=new Map()'),source.indexOf('async function favorite('));
 const order=[],messages=[],timers=[];let resolve,reject,calls=0;
 const state={games:[{id:'game',name:'Game'}],pendingLaunches:new Set(),runningIds:[]};
 const context=vm.createContext({state,performance:{now:()=>0},window:{orbit:{launchGame:()=>{calls++;order.push('request');return new Promise((r,j)=>{resolve=r;reject=j;});}}},syncActivity:()=>order.push('ui'),toast:(message,error)=>messages.push({message,error}),setTimeout:(fn,ms)=>timers.push({fn,ms}),clearTimeout:id=>{if(timers[id-1])timers[id-1].cancelled=true;},t:value=>value});
 vm.runInContext(code,context);
 return {state,order,messages,timers,launch:()=>context.performLaunch('game'),resolve:v=>resolve(v),reject:e=>reject(e),calls:()=>calls,confirm:()=>{state.runningIds=['game'];context.clearLaunchPending('game');}};
}
test('submits launch request before updating the interface and blocks duplicate clicks',async()=>{
 const f=fixture(),first=f.launch();f.launch();
 assert.deepEqual(f.order,['request','ui']);assert.equal(f.calls(),1);
 f.resolve({message:'Game launched.'});await first;f.timers[0].fn();
 assert.equal(f.state.pendingLaunches.size,0);assert.equal(f.messages[0].message,'Game launched.');
});
test('a rejected launch reports the error and releases the pending state',async()=>{
 const f=fixture(),first=f.launch();f.reject(Error('Launch failed'));await first;
 assert.equal(f.messages[0].message,'Launch failed');assert.equal(f.messages[0].error,true);assert.equal(f.state.pendingLaunches.size,0);
});

test('watchable storefront handoffs stay pending until detected',async()=>{
 const f=fixture(),first=f.launch();
 f.resolve({mode:'external',confirmationTimeoutMs:90000});await first;
 assert.equal(f.state.pendingLaunches.has('game'),true);
 assert.equal(f.timers[0].ms,90000);
 await f.launch();assert.equal(f.calls(),1);
 f.confirm();
 assert.equal(f.state.pendingLaunches.has('game'),false);
 assert.equal(f.timers[0].cancelled,true);
 assert.equal(f.messages.length,0);
});

test('an undetected storefront launch reports a timeout and can retry',async()=>{
 const f=fixture(),first=f.launch();
 f.resolve({mode:'external',confirmationTimeoutMs:90000});await first;
 f.timers[0].fn();
 assert.equal(f.state.pendingLaunches.has('game'),false);
 assert.equal(f.messages[0].error,true);
 const retry=f.launch();assert.equal(f.calls(),2);
 f.reject(Error('Cancelled'));await retry;
});

function editorHelpers(){
 const source=fs.readFileSync(path.join(__dirname,'../src/ui/app.js'),'utf8');
 const code=source.slice(source.indexOf('function formatLaunchArgsInput('),source.indexOf('function launchProfileRow('));
 const context=vm.createContext({});
 vm.runInContext(code,context);
 return context;
}
test('launch arguments survive an editor round trip, including empty and bracketed values',()=>{
 const {formatLaunchArgsInput:format,parseLaunchArgsInput:parse}=editorHelpers();
 for(const args of [['--name',''],['[x]','-y'],['[1]'],['C:\\Program Files\\'],["it's"],['-k','v w']]){
  assert.deepEqual([...parse(format(args))],args);
 }
 assert.deepEqual([...parse('[x] -y')],['[x]','-y'],'plain text that is not JSON falls back to word splitting');
 assert.deepEqual([...parse('["a b","c"]')],['a b','c'],'JSON arrays are still accepted');
 assert.throws(()=>parse('[1,2]'),'JSON that is not an array of strings is rejected');
});

function correctionFixture(recordedSeconds){
 const source=fs.readFileSync(path.join(__dirname,'../src/ui/app.js'),'utf8');
 const code=source.slice(source.indexOf('function sessionLimit('),source.indexOf('function sessionHistoryDialog('))+
  source.slice(source.indexOf('async function saveSessionCorrection('),source.indexOf('const IMPORT_PAGE_SIZE'));
 const sent=[];
 const row={id:'s1',started_at:'2026-11-01T10:00:00Z',finished_at:'2026-11-01T12:00:00Z',seconds:recordedSeconds};
 const state={route:'library',modal:{type:'sessions',id:'g1',editId:'s1',result:{rows:[row]}}};
 const context=vm.createContext({state,toast:()=>{},t:v=>v,statisticsTime:v=>String(v),renderModal:()=>{},loadStatistics:()=>{},
  window:{orbit:{correctSession:async(...args)=>{sent.push(args[2]);}}}});
 vm.runInContext(code,context);
 const save=(hours,minutes)=>context.saveSessionCorrection({querySelector:()=>({disabled:false}),elements:{hours:{valueAsNumber:hours},minutes:{valueAsNumber:minutes}}});
 return {save,sent,state};
}
test('saving an unchanged session correction keeps the recorded seconds',async()=>{
 const f=correctionFixture(3725);
 await f.save(1,2);
 assert.deepEqual(f.sent,[3725]);
});
test('a changed session correction still saves whole minutes',async()=>{
 const f=correctionFixture(3725);
 await f.save(1,30);
 assert.deepEqual(f.sent,[5400]);
});
