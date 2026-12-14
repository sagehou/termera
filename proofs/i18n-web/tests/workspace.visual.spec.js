// SPDX-License-Identifier: GPL-3.0-only

import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { expect, test } from '@playwright/test';

const outputDir = process.env.TERMERA_WEB_SCREENSHOT_DIR;
const target = 'prod-web-01';
const connections = [
  ['Local shell', 'local_shell'],
  [target, 'ssh'],
  ['prod-web-02', 'ssh'],
  ['staging-web', 'ssh'],
  ['db-primary', 'ssh'],
  ['build-runner-with-a-long-profile-name', 'ssh'],
].map(([name, protocol], index) => ({
  id: String(index + 1).padStart(32, '0'), name, protocol, capabilities: ['terminal'],
}));
const screenText = [
  'deploy@prod-web-01:/srv/app$ systemctl status termera-api',
  '  termera-api.service - Termera API',
  '   Active: active (running)',
  '',
  '[14:32:12] OK All deployment checks passed',
  '',
].join('\n');

test('capture desktop and touch layouts from the rendered workbench', async ({ baseURL, browser, browserName }) => {
  test.skip(!outputDir, 'Enabled by the UI visual workflow');
  test.setTimeout(60_000);
  await mkdir(outputDir, { recursive: true });
  const report = [
    `revision=${process.env.GITHUB_SHA ?? 'local'}`,
    `renderer=${browserName}`,
    'transport=synthetic browser HTTP and WebSocket fixture',
    'terminal=bounded text with line input',
  ];

  for (const [name, width, height, theme, touch] of [
    ['11-compare-workspace-dark', 1280, 800, 'dark', false],
    ['12-compare-workspace-light', 1280, 800, 'light', false],
    ['13-compare-mobile-light', 390, 844, 'light', true],
  ]) {
    const context = await browser.newContext({
      baseURL, viewport: { width, height }, deviceScaleFactor: 1,
      colorScheme: theme, isMobile: touch, hasTouch: touch, locale: 'en-US',
      reducedMotion: 'reduce',
    });
    try {
      const sample = await context.newPage();
      await sample.route('**/api/v1/auth', route => route.fulfill({ status: 204 }));
      await sample.route('**/api/v1/connections', route => route.fulfill({ json: connections }));
      await sample.route('**/api/v1/sessions', route => {
        if (route.request().method() === 'GET') return route.fulfill({ json: [] });
        const id = route.request().postDataJSON().connection_id;
        return route.fulfill({
          status: 201,
          json: {
            id, connection_id: id, capability: 'terminal',
            state: { name: 'active', error: null },
          },
        });
      });
      await sample.routeWebSocket('**/api/v1/sessions/*/stream', ws => {
        ws.send(Buffer.concat([Buffer.from([0, 1]), Buffer.from(screenText)]));
      });
      await sample.goto('/workspace.html');
      await sample.getByLabel('Access token').fill('00'.repeat(32));
      await sample.getByRole('button', { name: 'Authenticate' }).click();
      const open = sample.getByRole('button', { name: `Open terminal · ${target}`, exact: true });
      await expect(open).toBeVisible();
      if (theme === 'dark') {
        await sample.getByRole('status').waitFor({ state: 'attached' });
        await expect(sample.getByRole('status')).toHaveText('');
        await sample.screenshot({ path: join(outputDir, '01-connections-en-dark.png') });
      }
      await sample.getByRole('button', { name: 'Open terminal · Local shell', exact: true }).click();
      await sample.getByRole('region', { name: 'Terminal output for Local shell' }).waitFor();
      await sample.getByRole('button', { name: touch ? 'Back to connections' : 'Connections', exact: true }).click();
      await open.click();
      const screen = sample.getByRole('region', { name: `Terminal output for ${target}` });
      await expect(screen).toContainText('All deployment checks passed');
      await expect(sample.getByLabel('Terminal input')).toBeEnabled();
      if (touch) {
        await expect(sample.getByLabel('Terminal input')).not.toBeFocused();
        await expect(sample.getByRole('button', { name: 'Back to connections' })).toBeVisible();
        const picker = sample.getByRole('combobox', { name: 'Open sessions' });
        await expect(picker.locator('option:checked')).toHaveText(target);
        expect(await screen.evaluate(element => element.scrollWidth)).toBeLessThanOrEqual(
          await screen.evaluate(element => element.clientWidth),
        );
      } else {
        await expect(sample.getByRole('tab', { name: target })).toHaveAttribute('aria-selected', 'true');
        const capacity = await screen.evaluate(element => {
          const style = getComputedStyle(element);
          const measurer = document.createElement('canvas').getContext('2d');
          measurer.font = `${style.fontSize} ${style.fontFamily}`;
          const innerWidth = element.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
          const innerHeight = element.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom);
          return [Math.floor(innerWidth / measurer.measureText('M').width), Math.floor(innerHeight / parseFloat(style.lineHeight))];
        });
        expect(capacity[0]).toBeGreaterThanOrEqual(80);
        expect(capacity[1]).toBeGreaterThanOrEqual(24);
        report.push(`${theme} visible text capacity=${capacity.join('x')}`);
      }
      await expect(sample.getByRole('status')).toHaveText('');
      await sample.screenshot({ path: join(outputDir, `${name}.png`), caret: 'hide' });

      if (!touch && theme === 'light') {
        for (const narrow of [320, 719, 720, 721]) {
          await sample.setViewportSize({ width: narrow, height });
          await expect.poll(() => sample.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(narrow);
          const rail = sample.getByRole('navigation').locator('..');
          await expect.poll(async () => Math.round((await rail.boundingBox()).width)).toBe(narrow < 720 ? 52 : 176);
        }
      }
    } finally {
      await context.close();
    }
  }
  await writeFile(join(outputDir, 'manifest.txt'), `${report.join('\n')}\n`);
});
