// SPDX-License-Identifier: GPL-3.0-only

// Run with Node 24: node scripts/bench-terminal-history.mjs [previous-workspace-client.ts]
// Measures frame decoding, bounded retention and occasional history reads, not VT paint.
import assert from 'node:assert/strict';
import { performance } from 'node:perf_hooks';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import * as current from '../src/workspace-client.ts';

const clients = [current];
if (process.argv[2]) clients.unshift(await import(pathToFileURL(resolve(process.argv[2])).href));

const encoder = new TextEncoder();
const frames = Array.from({length: 8192}, (_, i) => {
  const row = `\x1b[32mINFO\x1b[0m worker=${i % 8} request=${i} status=200 latency=${i % 100}ms ${i % 5 ? 'ready' : '同步完成 🚀'}\r\n`;
  return encoder.encode('\0\x01' + row);
});

function stream(client) {
  const decoder = new client.TerminalStreamDecoder();
  let history = client.TerminalTranscript ? new client.TerminalTranscript() : '';
  const snapshots = [];
  for (const [index, frame] of frames.entries()) {
    const {text} = decoder.decodeBinaryFrame(frame);
    history = typeof history === 'string'
      ? client.appendBoundedOutput(history, text).text
      : history.append(text);
    if ((index + 1) % 1024 === 0) snapshots.push(typeof history === 'string' ? history : history.text());
  }
  return snapshots;
}

const expected = stream(current);
const times = clients.map(() => []);
for (let round = 0; round < 12; ++round) {
  for (const index of round % 2 ? [...clients.keys()].reverse() : clients.keys()) {
    const start = performance.now();
    const result = stream(clients[index]);
    const elapsed = performance.now() - start;
    assert.deepEqual(result, expected);
    if (round >= 3) times[index].push(elapsed);
  }
}

console.log(`${frames.length} frames, ${frames.reduce((n, f) => n + f.length, 0)} bytes, ${expected.length} snapshots, Node ${process.version}`);
for (const [index, samples] of times.entries()) {
  console.log('samples (ms):', samples.map(ms => ms.toFixed(2)).join(', '));
  samples.sort((a, b) => a - b);
  console.log(clients[index] === current ? 'current' : 'previous', 'median ms:', samples[4].toFixed(2));
}
