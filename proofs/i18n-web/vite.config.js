// SPDX-License-Identifier: GPL-3.0-only

import { readFile } from "node:fs/promises";
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

const root = fileURLToPath(new URL('.', import.meta.url));

export default defineConfig({
  plugins: [svelte(), {
    name: "terminal-notices",
    async generateBundle() {
      const notices = await Promise.all(["xterm", "addon-fit"].map(async name =>
        "@xterm/" + name + "\n" + await readFile(resolve(root, "node_modules/@xterm", name, "LICENSE"), "utf8")));
      this.emitFile({type:"asset",fileName:"assets/terminal-licenses.txt",source:notices.join("\n")});
    },
  }],
  build: {
    rollupOptions: {
      input: {
        index: resolve(root, 'index.html'),
        workspace: resolve(root, 'workspace.html'),
      },
    },
  },
});
