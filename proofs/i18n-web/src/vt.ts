// SPDX-License-Identifier: GPL-3.0-only
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';
import { palettes, type TerminalPreferences } from './terminal-preferences';

// Keep the parser with the session. Moving its DOM node between views must
// never re-parse history or send a terminal reply twice.
export class Viewport {
  private readonly terminal = new Terminal({
    scrollback: 1500, fontSize: 14, cursorBlink: true, allowProposedApi: false,
    theme: palettes.graphite,
    linkHandler: { activate() {} },
  });
  private readonly fit = new FitAddon();
  private readonly container = document.createElement('div');
  private pending = 0;
  private opened = false;
  private alive = true;

  constructor(input: (data: string) => void, private resize: (cols: number, rows: number) => void) {
    this.container.style.height = '100%';
    this.terminal.loadAddon(this.fit);
    this.terminal.onData(input);
    this.terminal.onResize(() => this.report());
    // Remote OSC clipboard writes and reads are never authorized.
    this.terminal.parser.registerOscHandler(52, () => true);
  }

  report() {
    if (this.container.isConnected) this.resize(this.terminal.cols, this.terminal.rows);
  }
  setPreferences(preferences: TerminalPreferences) {
    const {palette, ...options} = preferences;
    this.terminal.options = {...options, theme: palettes[palette]};
    if (this.container.isConnected) {
      const size = this.fit.proposeDimensions();
      if (size) this.terminal.resize(Math.min(400, size.cols), Math.min(200, size.rows));
    }
  }
  attach(node: HTMLElement) {
    node.append(this.container);
    if (!this.opened) {
      this.terminal.open(this.container);
      this.opened = true;
    }
    const fit = () => {
      if (!this.alive || !node.clientWidth || !node.clientHeight) return;
      const size = this.fit.proposeDimensions();
      if (size) this.terminal.resize(Math.min(400, size.cols), Math.min(200, size.rows));
    };
    const observer = new ResizeObserver(fit);
    observer.observe(node);
    fit();
    this.report();
    return { destroy: () => { observer.disconnect(); this.container.remove(); } };
  }
  write(chunk: string) {
    if (this.pending + chunk.length > 262144) return false;
    this.pending += chunk.length;
    this.terminal.write(chunk, () => { this.pending -= chunk.length; });
    return true;
  }
  selection() { return this.terminal.getSelection(); }
  focus() { if (this.opened) this.terminal.focus(); }
  dispose() { this.alive = false; this.terminal.dispose(); }
}
