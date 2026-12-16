// SPDX-License-Identifier: GPL-3.0-only
export interface TerminalPreferences {
  fontSize: number;
  scrollback: number;
  cursorBlink: boolean;
}

const key = 'termera.web.terminal.v1';

export function defaultTerminalPreferences(): TerminalPreferences {
  return {fontSize:14, scrollback:1500, cursorBlink:true};
}

function validated(value: unknown): TerminalPreferences {
  const d = defaultTerminalPreferences();
  if (!value || typeof value !== 'object') return d;
  const v = value as Partial<TerminalPreferences>;
  return {
    fontSize: typeof v.fontSize === 'number' && Number.isInteger(v.fontSize) && v.fontSize >= 11 && v.fontSize <= 22 ? v.fontSize : d.fontSize,
    scrollback: typeof v.scrollback === 'number' && [300,750,1500].includes(v.scrollback) ? v.scrollback : d.scrollback,
    cursorBlink: typeof v.cursorBlink === 'boolean' ? v.cursorBlink : d.cursorBlink,
  };
}

export function readTerminalPreferences(storage?: Pick<Storage, 'getItem'>): TerminalPreferences {
  try { return validated(JSON.parse((storage ?? globalThis.localStorage).getItem(key) ?? 'null')); }
  catch { return defaultTerminalPreferences(); }
}

export function storeTerminalPreferences(storage: Pick<Storage, 'setItem'>, value: TerminalPreferences): TerminalPreferences {
  const safe = validated(value);
  storage.setItem(key, JSON.stringify(safe));
  return safe;
}
