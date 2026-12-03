// SPDX-License-Identifier: GPL-3.0-only

import { defineConfig } from '@playwright/test';
import proof from './playwright.workspace.config.js';

export default defineConfig({ ...proof, testMatch: '**/deployment.e2e.js' });
