// SPDX-License-Identifier: GPL-3.0-only
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { pageOf, dockWidth, copyName } from '../src/workspace-layout.ts';

test('bounded pages recover after filtering, deletion and empty lists', () => {
  const all = Array.from({length: 65}, (_, i) => i);
  assert.deepEqual(pageOf(all, 2), {index:2, count:3, rows:[64]});
  assert.equal(pageOf(all.slice(0, 64), 2).rows.at(-1), 63);
  assert.equal(pageOf(all, -1).rows.length, 32);
  assert.deepEqual(pageOf([], 2), {index:0, count:1, rows:[]});
});

test('panel width is bounded for keyboard and pointer input', () => {
  assert.deepEqual([-1, 300.6, 900].map(dockWidth), [292,301,510]);
});

test('duplicate uploads preserve extensions, dotfiles and UTF-8 file limits', () => {
  assert.equal(copyName('a.tar.gz', ['a.tar (2).gz']), 'a.tar (3).gz');
  assert.equal(copyName('.env', []), '.env (2)');
  const long = copyName('界'.repeat(83) + '.txt', []);
  assert.ok(long.endsWith(' (2).txt') && Buffer.byteLength(long) <= 255);
  assert.equal(copyName('a.'+'x'.repeat(253), []), '');
});
