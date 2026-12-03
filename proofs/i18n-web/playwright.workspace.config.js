// SPDX-License-Identifier: GPL-3.0-only

import { defineConfig } from '@playwright/test';

export default defineConfig({
  testDir: './tests',
  testMatch: '**/session.e2e.js',
  workers: 1,
  use: {
    baseURL: process.env.TERMERA_WEB_E2E_URL ?? 'http://127.0.0.1:8080',
    locale: 'en-US',
  },
});
