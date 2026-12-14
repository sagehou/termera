// SPDX-License-Identifier: GPL-3.0-only

import { defineConfig } from '@playwright/test';
import proof from './playwright.workspace.config.js';

export default defineConfig({ ...proof, use: { ...proof.use, ignoreHTTPSErrors: true }, testMatch: '**/deployment.e2e.js' });
