// SPDX-License-Identifier: GPL-3.0-only
export const palettes = {
  graphite: { background:'#1d1e1c', foreground:'#eeece3', cursor:'#decba0', cursorAccent:'#1d1e1c' },
  midnight: { background:'#101928', foreground:'#dbeafe', cursor:'#76dbce', cursorAccent:'#101928',
    blue:'#80bcff', green:'#87d7af', red:'#ff8994', yellow:'#edcd81', magenta:'#d4abff', cyan:'#78dbea' },
  paper: { background:'#f7f7f2', foreground:'#242826', cursor:'#214d84', cursorAccent:'#ffffff',
    black:'#17191c', red:'#a32035', green:'#27623b', yellow:'#765516', blue:'#234f9a',
    magenta:'#7e367c', cyan:'#10626d', white:'#454944', brightBlack:'#555d63',
    brightRed:'#b12533', brightGreen:'#096b42', brightYellow:'#825b0d', brightBlue:'#215aba',
    brightMagenta:'#973479', brightCyan:'#006e73', brightWhite:'#232823' },
};

export const cursors = ['block','bar','underline'] as const;

export interface TerminalPreferences {
  palette: keyof typeof palettes;
  cursorStyle: typeof cursors[number];
  fontSize: number;
  scrollback: number;
  cursorBlink: boolean;
}

const key = 'termera.web.terminal.v1';

export function defaultTerminalPreferences(): TerminalPreferences {
  return {fontSize:14, scrollback:1500, cursorBlink:true, palette:'graphite', cursorStyle:'block'};
}

function validated(value: unknown): TerminalPreferences {
  const d = defaultTerminalPreferences();
  if (!value || typeof value !== 'object') return d;
  const v = value as Partial<TerminalPreferences>;
  return {
    palette: typeof v.palette === 'string' && Object.hasOwn(palettes,v.palette) ? v.palette : d.palette,
    cursorStyle: v.cursorStyle && cursors.includes(v.cursorStyle) ? v.cursorStyle : d.cursorStyle,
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
