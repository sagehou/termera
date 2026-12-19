// SPDX-License-Identifier: GPL-3.0-only
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startDraft, draftText, plainText, PREVIEW_LIMIT } from '../src/file-draft.ts';

test('a textarea round trip retains the UTF-8 signature, path and original newline style', () => {
  for (const ending of ['\r', '\n', '\r\n']) {
    const path = ['folder','配置'];
    const original = '\ufeff界' + ending + 'two' + ending;
    const draft = startDraft(path, original);
    path.pop();
    assert.deepEqual(draft.path, ['folder','配置']);
    assert.equal(draft.value, '界\ntwo\n');
    assert.equal(draftText(draft), original);
    draft.value += '三\n';
    assert.equal(draftText(draft), original + '三' + ending);
    assert.equal(draft.copyOnly, false);
  }
  assert.equal(startDraft(['a'], 'x\ry\nz').copyOnly, true);
  assert.equal(draftText(startDraft(['a'], '')), '');
});

test('control characters and malformed surrogates are rejected, size includes CRLF and BOM', () => {
  for (const invalid of ['\x00','\u0085','\x1b','\ud800']) assert.equal(plainText(invalid), false);
  const draft = startDraft(['a'], '\ufeff\r\n');
  draft.value = 'a'.repeat(PREVIEW_LIMIT - 5) + '\n';
  assert.ok(plainText(draft.value));
  assert.equal(Buffer.byteLength(draftText(draft)), PREVIEW_LIMIT);
  draft.value += '界';
  assert.equal(Buffer.byteLength(draftText(draft)), PREVIEW_LIMIT + 3);
});
