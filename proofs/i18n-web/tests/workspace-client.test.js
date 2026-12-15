// SPDX-License-Identifier: GPL-3.0-only

import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import { FluentBundle, FluentResource } from '@fluent/bundle';
import {
  ApiError,
  MAX_INPUT_BYTES,
  MAX_OUTPUT_CHARS,
  SessionStreamConnection,
  TerminalStreamDecoder,
  WorkspaceApiClient,
  TerminalTranscript,
  buildSessionStreamUrl,
  buildStreamProtocols,
  encodeTerminalInput,
  normalizeAccessToken,
  parseStreamControlEvent,
} from '../src/workspace-client.ts';

const SAMPLE_TOKEN = '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef';

function frameWithGeneration(generation, bytes) {
  const out = new Uint8Array(2 + bytes.byteLength);
  const view = new DataView(out.buffer);
  view.setUint16(0, generation, false);
  out.set(bytes, 2);
  return out.buffer;
}

class FakeWebSocket {
  readyState = 0;
  bufferedAmount = 0;
  protocol = '';
  binaryType = 'blob';
  onopen = null;
  onmessage = null;
  onerror = null;
  onclose = null;
  sent = [];
  closedCount = 0;

  constructor(url, protocols) {
    this.url = url;
    this.protocols = protocols;
  }

  send(data) {
    this.sent.push(data);
  }

  close() {
    this.closedCount += 1;
    this.readyState = 3;
  }

  emitOpen(protocol = 'termera.v1') {
    this.protocol = protocol;
    this.readyState = 1;
    this.onopen?.(new Event('open'));
  }

  emitMessage(data) {
    this.onmessage?.({ data });
  }

  emitClose() {
    this.readyState = 3;
    this.onclose?.({ code: 1000, reason: '' });
  }
}

test('Fluent catalogs parse cleanly with unique matching keys across en and zh-Hans', async () => {
  const enSource = await readFile(new URL('../../../locales/en.ftl', import.meta.url), 'utf8');
  const zhSource = await readFile(new URL('../../../locales/zh-Hans.ftl', import.meta.url), 'utf8');

  function extractKeys(tag, source) {
    const resource = new FluentResource(source);
    const bundle = new FluentBundle(tag);
    const errors = bundle.addResource(resource);
    assert.deepEqual(errors, [], `catalog errors in ${tag}`);

    const keys = [];
    for (const entry of resource.body) {
      if (entry && typeof entry.id === 'string') {
        assert.equal(keys.includes(entry.id), false, `duplicate key ${entry.id} in ${tag}`);
        keys.push(entry.id);
      }
    }
    return keys.sort();
  }

  const enKeys = extractKeys('en', enSource);
  const zhKeys = extractKeys('zh-Hans', zhSource);
  assert.deepEqual(enKeys, zhKeys);
  assert.equal(enKeys.includes('workspace-heading'), true);
  assert.equal(enKeys.includes('access-token-label'), true);
  assert.equal(enKeys.includes('session-reconnect'), true);
  assert.equal(enKeys.includes('session-end'), true);
});

test('validates 64-hex access token and trims surrounding whitespace', () => {
  assert.equal(normalizeAccessToken(`  ${SAMPLE_TOKEN}\n`), SAMPLE_TOKEN);
  assert.equal(normalizeAccessToken(SAMPLE_TOKEN.toUpperCase()), SAMPLE_TOKEN.toUpperCase());
  assert.equal(normalizeAccessToken('short'), null);
  assert.equal(normalizeAccessToken(`${SAMPLE_TOKEN}0`), null);
  assert.equal(normalizeAccessToken(`${SAMPLE_TOKEN.slice(0, 63)}g`), null);
});

test('API client handles auth, connections, session lifecycle, error codes, and timeout', async () => {
  const calls = [];
  const client = new WorkspaceApiClient({
    origin: 'https://termera.example',
    timeoutMs: 50,
    fetchImpl: async (url, init) => {
      calls.push({ url, init });
      if (url.endsWith('/api/v1/auth')) {
        return new Response(null, { status: 204 });
      }
      if (url.endsWith('/api/v1/connections')) {
        return new Response(
          JSON.stringify([
            {
              id: '00000000000000000000000000000001',
              name: 'Mock terminal',
              protocol: 'local_shell',
              capabilities: ['terminal'],
            },
          ]),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.endsWith('/api/v1/sessions') && init.method === 'POST') {
        return new Response(
          JSON.stringify({
            id: '000000000000000000000000000000aa',
            connection_id: '00000000000000000000000000000001',
            capability: 'terminal',
            state: { name: 'connecting', error: null },
          }),
          { status: 201, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.endsWith('/api/v1/sessions/000000000000000000000000000000aa') && init.method === 'DELETE') {
        return new Response(null, { status: 204 });
      }
      if (url.endsWith('/api/v1/sessions') && init.method === 'GET') {
        return Response.json([{
          id: '000000000000000000000000000000aa',
          connection_id: '00000000000000000000000000000001',
          capability: 'terminal',
          state: { name: 'connecting', error: null },
        }]);
      }
      return new Response(JSON.stringify({ code: 'not_found' }), { status: 404 });
    },
  });

  await client.authenticate(SAMPLE_TOKEN);
  assert.equal(calls[0].init.method, 'POST');
  assert.equal(calls[0].init.body, undefined);
  assert.equal(calls[0].init.headers.Authorization, `Bearer ${SAMPLE_TOKEN}`);

  const connections = await client.listConnections(SAMPLE_TOKEN);
  assert.equal(connections.length, 1);
  assert.equal(connections[0].name, 'Mock terminal');

  const session = await client.openTerminalSession(
    SAMPLE_TOKEN,
    '00000000000000000000000000000001',
  );
  assert.equal(session.id, '000000000000000000000000000000aa');
  assert.deepEqual(JSON.parse(calls[2].init.body), {
    connection_id: '00000000000000000000000000000001',
    capability: 'terminal',
  });

  await client.deleteSession(SAMPLE_TOKEN, session.id);
  assert.equal(calls[3].init.method, 'DELETE');
  assert.deepEqual(await client.listAttachableSessions(SAMPLE_TOKEN), [session]);
  assert.equal(calls[4].init.headers.Authorization, `Bearer ${SAMPLE_TOKEN}`);

  for (const [status, code] of [
    [401, 'unauthorized'],
    [404, 'not_found'],
    [429, 'resource_exhausted'],
  ]) {
    const errClient = new WorkspaceApiClient({
      origin: 'https://termera.example',
      fetchImpl: async () =>
        new Response(JSON.stringify({ code }), {
          status,
          headers: { 'Content-Type': 'application/json' },
        }),
    });
    await assert.rejects(
      () => errClient.authenticate(SAMPLE_TOKEN),
      error => {
        assert.equal(error instanceof ApiError, true);
        assert.equal(error.code, code);
        assert.equal(error.message.includes(SAMPLE_TOKEN), false);
        return true;
      },
    );
  }

  const slowClient = new WorkspaceApiClient({
    origin: 'https://termera.example',
    timeoutMs: 15,
    fetchImpl: (_url, init) =>
      new Promise((_resolve, reject) => {
        init.signal.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')));
      }),
  });
  await assert.rejects(
    () => slowClient.listConnections(SAMPLE_TOKEN),
    error => error instanceof ApiError && error.code === 'deadline_exceeded',
  );

  const stalledBody = new WorkspaceApiClient({
    origin: 'https://termera.example',
    timeoutMs: 15,
    fetchImpl: async (_url, { signal }) =>
      new Response(new ReadableStream({
        start(controller) {
          signal.addEventListener('abort', () => controller.error(signal.reason), { once: true });
        },
      })),
  });
  await assert.rejects(
    () => stalledBody.listConnections(SAMPLE_TOKEN),
    error => error instanceof ApiError && error.code === 'deadline_exceeded',
  );
});

test('decodes big-endian generation frames, streams split UTF-8, and resets on generation change', () => {
  const decoder = new TerminalStreamDecoder();
  const chineseBytes = new TextEncoder().encode('终端');

  const part1 = decoder.decodeBinaryFrame(frameWithGeneration(1, chineseBytes.subarray(0, 2)));
  assert.deepEqual(part1, { generation: 1, text: '', generationChanged: false });

  const part2 = decoder.decodeBinaryFrame(frameWithGeneration(1, chineseBytes.subarray(2)));
  assert.deepEqual(part2, { generation: 1, text: '终端', generationChanged: false });

  // Incomplete lead byte before generation change must not corrupt generation 2 ASCII text.
  decoder.decodeBinaryFrame(frameWithGeneration(1, new Uint8Array([0xe4, 0xb8])));
  const resumed = decoder.decodeBinaryFrame(
    frameWithGeneration(2, new TextEncoder().encode('ok\n')),
  );
  assert.deepEqual(resumed, { generation: 2, text: 'ok\n', generationChanged: true });
});

test('bounds session output at a surrogate pair across block and frame boundaries', () => {
  const initial = new TerminalTranscript().append('x'.repeat(4096)).append('🚀');
  const next = initial.append('a'.repeat(MAX_OUTPUT_CHARS - 1));
  assert.equal(next.trimmed, true);
  assert.equal(next.text(), 'a'.repeat(MAX_OUTPUT_CHARS - 1));
  assert.equal(next.length, MAX_OUTPUT_CHARS - 1);
  assert.equal(initial.text(), 'x'.repeat(4096) + '🚀');
  const exact = next.append('界');
  assert.equal(exact.trimmed, false);
  assert.equal(exact.length, MAX_OUTPUT_CHARS);
  assert.equal(exact.append('').text(), exact.text());
});

test('retains the same rolling text across short echoes, block drops and oversized chunks', () => {
  let history = new TerminalTranscript();
  let reference = '';
  for (const chunk of ['a'.repeat(MAX_OUTPUT_CHARS + 10), ...Array(5000).fill('x'),
                       ...Array(100).fill(['🚀', '终端', 'b'.repeat(4093), 'abc\r\n']).flat()]) {
    const combined = reference + chunk;
    const trimmed = combined.length > MAX_OUTPUT_CHARS;
    reference = combined.slice(-MAX_OUTPUT_CHARS).replace(/^[\udc00-\udfff]/, '');
    history = history.append(chunk);
    assert.equal(history.trimmed, trimmed);
    assert.equal(history.length, reference.length);
    if (chunk !== 'x') assert.equal(history.text(), reference);
  }
  assert.equal(history.text(), reference);
});

test('encodes terminal input with LF and enforces 4096-byte UTF-8 ceiling', () => {
  const short = encodeTerminalInput('uname -a');
  assert.equal(short.ok, true);
  assert.equal(new TextDecoder().decode(short.bytes), 'uname -a\n');

  const exact = encodeTerminalInput('x'.repeat(MAX_INPUT_BYTES - 1));
  assert.equal(exact.ok, true);
  assert.equal(exact.bytes.byteLength, MAX_INPUT_BYTES);

  const over = encodeTerminalInput('x'.repeat(MAX_INPUT_BYTES));
  assert.equal(over.ok, false);
  assert.equal(over.reason, 'too_long');
});

test('isolates stale socket events across reconnect and close and never resends busy input', () => {
  const sockets = [];
  const events = [];

  const stream = new SessionStreamConnection(
    '000000000000000000000000000000aa',
    {
      onOpen: () => events.push('open'),
      onOutput: text => events.push(`out:${text}`),
      onStateChanged: (seq, state) => events.push(`state:${seq}:${state.name}`),
      onStreamGap: skipped => events.push(`gap:${skipped}`),
      onControlError: code => events.push(`err:${code}`),
      onDisconnect: () => events.push('disconnect'),
    },
    {
      origin: 'http://127.0.0.1:8080',
      createWebSocket: (url, protocols) => {
        const ws = new FakeWebSocket(url, protocols);
        sockets.push(ws);
        return ws;
      },
    },
  );

  assert.equal(
    buildSessionStreamUrl('https://host.example', 'abc'),
    'wss://host.example/api/v1/sessions/abc/stream',
  );
  assert.deepEqual(buildStreamProtocols(SAMPLE_TOKEN), [
    'termera.v1',
    `termera.auth.${SAMPLE_TOKEN}`,
  ]);

  stream.connect(SAMPLE_TOKEN);
  const first = sockets[0];
  first.emitOpen('termera.v1');
  first.emitMessage(
    JSON.stringify({
      kind: 'session.state_changed',
      session_id: '000000000000000000000000000000aa',
      sequence: '2',
      state: { name: 'active', error: null },
    }),
  );
  // Stale lower sequence must be ignored.
  first.emitMessage(
    JSON.stringify({
      kind: 'session.state_changed',
      session_id: '000000000000000000000000000000aa',
      sequence: '1',
      state: { name: 'connecting', error: null },
    }),
  );

  // Incomplete UTF-8 followed by stream_gap must reset decoder cleanly.
  first.emitMessage(frameWithGeneration(1, new Uint8Array([0xe4])));
  first.emitMessage(JSON.stringify({ kind: 'terminal.stream_gap', skipped: '4' }));
  first.emitMessage(frameWithGeneration(1, new TextEncoder().encode('ready\n')));

  // Busy send queue rejects without sending or queueing.
  first.bufferedAmount = MAX_INPUT_BYTES;
  assert.deepEqual(stream.sendInput('pwd'), { ok: false, reason: 'queue_busy' });
  assert.equal(first.sent.length, 0);

  first.bufferedAmount = 0;
  assert.deepEqual(stream.sendInput('pwd'), { ok: true, byteLength: 4 });
  assert.equal(first.sent.length, 1);
  assert.deepEqual(stream.sendRaw('界'), {ok:true, byteLength:3});
  assert.equal(new TextDecoder().decode(first.sent[1]), '界');
  stream.resize(110,35);
  assert.deepEqual(JSON.parse(first.sent[2]), {kind:'terminal.resize',columns:110,rows:35});

  // Reconnect isolates first socket; late events from first socket are ignored and nothing is resent.
  stream.connect(SAMPLE_TOKEN);
  const second = sockets[1];
  assert.equal(first.closedCount, 1);
  first.emitMessage(frameWithGeneration(1, new TextEncoder().encode('stale')));
  first.emitClose();

  second.emitOpen('termera.v1');
  assert.equal(second.sent.length, 0);

  // Explicit close isolates second socket as well.
  stream.close();
  second.emitClose();

  assert.deepEqual(events, ['open', 'state:2:active', 'gap:4', 'out:ready\n', 'open']);
  assert.equal(parseStreamControlEvent('not json').kind, 'unknown');
});
