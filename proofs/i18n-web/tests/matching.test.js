// SPDX-License-Identifier: GPL-3.0-only

import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import { resolveLanguage } from '../src/matching.ts';

test('browser adapter follows the shared locale cases', async () => {
  const cases = JSON.parse(await readFile(new URL('../../../locales/matching-cases.json', import.meta.url)));
  for (const example of cases) {
    assert.equal(resolveLanguage(example.override, example.environment), example.expected);
  }
});
