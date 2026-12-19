// SPDX-License-Identifier: GPL-3.0-only

import assert from 'node:assert/strict';
import test from 'node:test';
import { ask, available, bindTarget, closeChat, openChat, shellDraft } from '../src/assistant-client.ts';

const a = {id:'server-001', name:'production'};
const b = {id:'server-002', name:'production'};
const pinned = bindTarget('user','server-',a);
const root = 'sessions/server-001/assistant/';

test('binding does not follow tab focus, profile name, login or process restart', () => {
  assert.equal(available(pinned,'user','server-',[b,a]), true);
  assert.equal(available(pinned,'user','server-',[b]), false);
  assert.equal(available(pinned,'other','server-',[a]), false);
  assert.equal(available(pinned,'user','new-',[a]), false);
  assert.throws(() => bindTarget('user','new-',a));
  assert.throws(() => bindTarget('user','server-',{id:'server-../sessions',name:'test'}));
  assert.throws(() => { pinned.id = b.id; });
});

test('only explicit text reaches a bound run, final answer replaces partial deltas', async () => {
  const sent = [];
  const queue = [
    {id:'12',model:'model'},
    {run:'21'},
    {events:[{kind:'text',text:'part'}],next:'4'},
    {events:[{kind:'completed',text:'partial'}],finished:true,next:'5'},
    {},
  ];
  const request = async (path,signal,body,method) => {
    assert.equal(signal.aborted,false);
    sent.push([path,body,method]);
    return Response.json(queue.shift());
  };
  const signal = new AbortController().signal;
  const info = await openChat(request,pinned,signal);
  assert.deepEqual(info,{id:'12',model:'model',models:['model']});
  const updates = [];
  assert.equal(await ask(request,pinned,info.id,'explicit\nonly',signal,v=>updates.push(v)), '');
  assert.deepEqual(updates,['part','partial']);
  await closeChat(request,pinned,info.id);
  assert.deepEqual(sent,[
    [root + 'conversations',{},undefined],
    [root + 'runs',{conversation:'12',text:'explicit\nonly'},undefined],
    [root + 'runs/21?after=0',undefined,undefined],
    [root + 'runs/21?after=4',undefined,undefined],
    [root + 'conversations/12',undefined,'DELETE'],
  ]);
});

test('stop during submission still cancels the accepted run; no replay or terminal side effects', async () => {
  const controller = new AbortController();
  const calls = [];
  const request = async (path,signal) => {
    calls.push(path);
    controller.abort();
    assert.equal(signal.aborted,false);
    return Response.json({run:'31'});
  };
  await assert.rejects(ask(request,pinned,'7','question',controller.signal,assert.fail),{name:'AbortError'});
  assert.deepEqual(calls,[root+'runs',root+'runs/31/cancel']);
});

test('untrusted approval events, malformed IDs and oversized input fail closed', async () => {
  const calls = [];
  const request = async path => {
    calls.push(path);
    return Response.json(path.endsWith('/runs') ? {run:'22'} : {events:[{kind:'approval',plan:{id:'1'}}]});
  };
  const signal = new AbortController().signal;
  await assert.rejects(ask(request,pinned,'1','x'.repeat(8193),signal,assert.fail));
  await assert.rejects(ask(request,pinned,'../','test',signal,assert.fail));
  await assert.rejects(ask(request,pinned,'1','question',signal,assert.fail));
  assert.deepEqual(calls,[root+'runs',root+'runs/22?after=0',root+'runs/22/cancel']);
});

test('only one complete visible shell line fits a terminal draft including its newline', () => {
  const block = text => 'Explain\n```sh\n' + text + '\n```';
  assert.equal(shellDraft(block('echo 界'), 9), 'echo 界');
  assert.equal(shellDraft(block('echo 界'), 8), null);
  for (const text of ['plain prose',block('x\ny'),block('\u202ex'),block('x\x1b'),block('\t'),
    block('a')+'\n'+block('b'),'```sh\nincomplete','```json\n42\n```']) {
    assert.equal(shellDraft(text, 4096), null);
  }
});

test('only an explicit model from a well-formed menu is submitted at Send', async () => {
  const signal = AbortSignal.timeout(3000);
  for (const models of [null, [], ['b'], ['a','a'], ['a',0], ['a',' '], ['a', 'b'.repeat(129)],
      Array.from({length:17},(_,i)=>i ? String(i) : 'a')]) {
    await assert.rejects(openChat(async () => Response.json({id:'5',model:'a',models}),pinned,signal));
  }
  const sent = [];
  const queue = [{id:'5',model:'a',models:['a','b']},{run:'7'},
    {events:[{kind:'completed',text:'ok'}],finished:true}];
  const request = async (path, signal, body) => {
    sent.push(body);
    return Response.json(queue.shift());
  };
  const chat = await openChat(request,pinned,signal);
  await ask(request,pinned,chat.id,'hi',signal,()=>{},chat.models[1]);
  assert.deepEqual(sent[1],{conversation:'5',text:'hi',model:'b'});
});
