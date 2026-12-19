// SPDX-License-Identifier: GPL-3.0-only
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { defaultTerminalPreferences, readTerminalPreferences, storeTerminalPreferences } from '../src/terminal-preferences.ts';

test('persists bounded, non-secret terminal settings', () => {
  const values = new Map();
  const storage = {getItem:key=>values.get(key), setItem:(key,value)=>values.set(key,value)};
  assert.deepEqual(readTerminalPreferences(storage), defaultTerminalPreferences());
  assert.deepEqual(storeTerminalPreferences(storage, {
    fontSize:17, scrollback:750, cursorBlink:false, unexpectedToken:'never retained',
  }), {...defaultTerminalPreferences(), fontSize:17, scrollback:750, cursorBlink:false});
  assert.deepEqual(readTerminalPreferences(storage), {...defaultTerminalPreferences(), fontSize:17, scrollback:750, cursorBlink:false});
  assert.equal([...values.values()][0].includes('unexpectedToken'),false);
});

test('corrupt or unreasonable settings and disabled storage fall back to defaults', () => {
  const d = defaultTerminalPreferences();
  for (const value of ['{','1','null','{"fontSize":200,"scrollback":1000000,"cursorBlink":"false"}']) {
    assert.deepEqual(readTerminalPreferences({getItem:()=>value}),d);
  }
  assert.deepEqual(readTerminalPreferences({getItem:()=>{throw new Error('storage disabled')}}),d);
});

test('preference migration keeps legacy values and only accepts known palettes and cursor shapes', () => {
  const read = options => readTerminalPreferences({getItem:() => JSON.stringify(options)});
  const defaults = defaultTerminalPreferences();
  assert.deepEqual(read({scrollback:300}), {...defaults, scrollback:300});
  assert.deepEqual(read({palette:'__proto__',cursorStyle:'"bad'}), defaults);
  assert.deepEqual(read({palette:'paper',cursorStyle:'bar'}), {...defaults, palette:'paper', cursorStyle:'bar'});
});
