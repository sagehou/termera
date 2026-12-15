// SPDX-License-Identifier: GPL-3.0-only

import { expect, test } from '@playwright/test';

const VALID_TOKEN = '00'.repeat(31) + '01';
const CONN_ID = '00000000000000000000000000000001';
const SESSION_ID = '000000000000000000000000000000aa';

function binaryChunk(generation, textOrBytes) {
  const payload =
    typeof textOrBytes === 'string' ? new TextEncoder().encode(textOrBytes) : textOrBytes;
  const buf = Buffer.alloc(2 + payload.byteLength);
  buf.writeUInt16BE(generation, 0);
  Buffer.from(payload).copy(buf, 2);
  return buf;
}

test.describe('Termera Web workspace UI', () => {
  test.use({ locale: 'zh-CN' });

  test('authenticates, streams terminal output, reconnects without resending input, and ends session', async ({
    page,
  }) => {
    const logs = [];
    page.on('console', message => logs.push(message.text()));

    let authHeader = null;
    let authBody = null;
    let deletedSession = false;
    let listAfterRefresh = false;
    const receivedFrames = [];
    const serverSockets = [];

    await page.route('**/api/v1/auth', async route => {
      const req = route.request();
      authHeader = req.headers()['authorization'] ?? null;
      authBody = req.postData();
      if (authHeader === `Bearer ${VALID_TOKEN}`) {
        await route.fulfill({ status: 204 });
      } else {
        await route.fulfill({
          status: 401,
          contentType: 'application/json',
          body: JSON.stringify({ code: 'unauthorized' }),
        });
      }
    });

    await page.route('**/api/v1/connections', async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify([
          {
            id: CONN_ID,
            name: 'Mock terminal',
            protocol: 'local_shell',
            capabilities: ['terminal'],
          },
        ]),
      });
    });

    await page.route('**/api/v1/sessions', async route => {
      const req = route.request();
      if (req.method() === 'GET') {
        await route.fulfill({ json: listAfterRefresh ? [{
          id: SESSION_ID,
          connection_id: CONN_ID,
          capability: 'terminal',
          state: { name: 'active', error: null },
        }] : [] });
        return;
      }
      expect(req.method()).toBe('POST');
      expect(req.postDataJSON()).toEqual({
        connection_id: CONN_ID,
        capability: 'terminal',
      });
      await route.fulfill({
        status: 201,
        contentType: 'application/json',
        body: JSON.stringify({
          id: SESSION_ID,
          connection_id: CONN_ID,
          capability: 'terminal',
          state: { name: 'connecting', error: null },
        }),
      });
    });

    await page.route(`**/api/v1/sessions/${SESSION_ID}`, async route => {
      if (route.request().method() === 'DELETE') {
        deletedSession = true;
        await route.fulfill({ status: 204 });
        return;
      }
      await route.fallback();
    });

    await page.routeWebSocket(`**/api/v1/sessions/${SESSION_ID}/stream`, ws => {
      serverSockets.push(ws);
      ws.send(
        JSON.stringify({
          kind: 'session.state_changed',
          session_id: SESSION_ID,
          sequence: String(serverSockets.length),
          state: { name: 'active', error: null },
        }),
      );

      ws.onMessage(message => {
        const bytes = Buffer.isBuffer(message) ? message : Buffer.from(message);
        receivedFrames.push(bytes.toString('utf8'));
        ws.send(binaryChunk(serverSockets.length, bytes));
      });
    });

    await page.goto('/workspace.html');
    await expect(page.locator('html')).toHaveAttribute('lang', 'zh-Hans');
    await expect(page.getByRole('heading', { level: 1, name: 'Termera' })).toBeVisible();

    // Notes disclosure is closed by default and opens/closes with keyboard.
    const notesButton = page.getByRole('button', { name: '工作区说明' });
    await expect(notesButton).toHaveAttribute('aria-expanded', 'false');
    await notesButton.click();
    await expect(notesButton).toHaveAttribute('aria-expanded', 'true');
    await page.keyboard.press('Escape');
    await expect(notesButton).toHaveAttribute('aria-expanded', 'false');

    // Switch to English live without page reload; only locale key is stored.
    await page.getByLabel('界面语言').selectOption('en');
    await expect(page.locator('html')).toHaveAttribute('lang', 'en');

    const tokenField = page.getByLabel('Access token');
    await expect(tokenField).toHaveAttribute('type', 'password');

    // Invalid short token fails validation cleanly.
    await tokenField.fill('invalid-token');
    await page.getByRole('button', { name: 'Authenticate' }).click();
    await expect(tokenField).toHaveAttribute('aria-invalid', 'true');

    // Valid 64-hex token authenticates and loads connections.
    await tokenField.fill(VALID_TOKEN);
    await page.getByRole('button', { name: 'Authenticate' }).click();
    const connect = page.getByRole('button', { name: 'Open terminal · Mock terminal', exact: true });
    await expect(connect).toBeVisible();
    expect(authHeader).toBe(`Bearer ${VALID_TOKEN}`);
    expect(authBody).toBeNull();

    // Verify token is never persisted to storage, URL, or console logs.
    const storageDump = await page.evaluate(() => ({
      local: Object.entries(localStorage),
      session: Object.entries(sessionStorage),
      href: location.href,
    }));
    expect(storageDump.local).toEqual([['termera.i18n-proof.locale', 'en']]);
    expect(storageDump.session).toEqual([]);
    expect(storageDump.href.includes(VALID_TOKEN)).toBe(false);
    expect(logs.some(entry => entry.includes(VALID_TOKEN))).toBe(false);

    // Open terminal session and verify plain-text terminal screen without aria-live.
    await connect.click();
    const screen = page.getByRole('region', { name: 'Terminal output for Mock terminal' });
    const input = page.getByRole('textbox', { name: 'Terminal input', exact: true });
    await expect(screen).toBeVisible();
    await expect(screen).not.toHaveAttribute('aria-live');
    await expect(input).toBeEnabled();

    // Send split multi-byte UTF-8 frames from server and submit terminal line from form.
    const splitUtf8 = new TextEncoder().encode('你好\n');
    serverSockets[0].send(binaryChunk(1, splitUtf8.subarray(0, 2)));
    serverSockets[0].send(binaryChunk(1, splitUtf8.subarray(2)));
    await expect(screen).toContainText('你好');

    serverSockets[0].send(binaryChunk(1, 'history line\n'.repeat(140)));
    await expect.poll(() => screen.evaluate(element => element.scrollTop)).toBeGreaterThan(0);
    await screen.evaluate(element => { element.scrollTop = 0; });
    const latest = page.getByRole('button', { name: 'Return to latest output' });
    await expect(latest).toBeVisible();
    serverSockets[0].send(binaryChunk(1, 'new output\n'));
    await expect(screen).toContainText('new output');
    expect(await screen.evaluate(element => element.scrollTop)).toBe(0);
    await latest.click();
    await expect(latest).not.toBeVisible();

    await input.fill('echo termera');
    await page.getByRole('button', { name: 'Send' }).click();
    await expect(screen).toContainText('echo termera');
    expect(receivedFrames).toEqual(['echo termera\n']);

    // The workbench keeps the session alive when its view is closed.
    const tabs = page.getByRole('tablist', { name: 'Open sessions' });
    await expect(tabs.getByRole('tab', { name: 'Mock terminal' })).toHaveAttribute('aria-selected', 'true');
    const actions = page.getByLabel('Session actions', { exact: true });
    await actions.click();
    await page.getByRole('button', { name: 'Close tab', exact: true }).click();
    await expect(page.getByRole('button', { name: 'Open connection', exact: true })).toBeFocused();
    await page.getByRole('button', { name: 'Activity', exact: true }).click();
    await page.getByRole('button', { name: 'Reattach', exact: true }).click();
    await expect(screen).toContainText('echo termera');
    expect(serverSockets).toHaveLength(1);

    // Simulate server stream drop: UI flags missed output and allows manual reconnect without resending input.
    serverSockets[0].close();
    await expect(
      page.getByText('Stream was interrupted; output during disconnection may be missing.'),
    ).toBeVisible();

    const reconnectBtn = page.getByRole('button', { name: 'Reconnect' });
    await expect(reconnectBtn).toBeEnabled();
    await reconnectBtn.click();
    await expect(input).toBeEnabled();
    expect(serverSockets.length).toBe(2);
    expect(receivedFrames).toEqual(['echo termera\n']);

    // Refresh requires authentication before the owner can discover the session again.
    listAfterRefresh = true;
    await page.reload();
    await tokenField.fill(VALID_TOKEN);
    await page.getByRole('button', { name: 'Authenticate' }).click();
    await page.getByRole('button', { name: 'Reattach', exact: true }).click();
    await expect(input).toBeEnabled();
    expect(serverSockets).toHaveLength(3);
    expect(receivedFrames).toEqual(['echo termera\n']);

    // Explicitly end session -> DELETE /api/v1/sessions/{id} (204).
    await actions.click();
    await page.getByRole('button', { name: 'End session' }).click();
    const confirmation = page.getByRole('dialog', { name: 'End session' });
    await expect(confirmation.getByRole('button', { name: 'Cancel' })).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(confirmation).not.toBeVisible();
    await expect(actions).toBeFocused();
    expect(deletedSession).toBe(false);
    await actions.click();
    await page.getByRole('button', { name: 'End session' }).click();
    await confirmation.getByRole('button', { name: 'End session' }).click();
    await expect(page.getByText('No active terminal session.', { exact: true })).toBeVisible();
    expect(deletedSession).toBe(true);
    await expect(page.getByRole('status')).toContainText('Ended terminal session for Mock terminal.');
  });

  test('maps API error codes and fits a 320px narrow viewport with pseudo-localization', async ({
    page,
  }) => {
    await page.route('**/api/v1/auth', async route => {
      await route.fulfill({
        status: 429,
        contentType: 'application/json',
        body: JSON.stringify({ code: 'resource_exhausted' }),
      });
    });

    await page.setViewportSize({ width: 320, height: 540 });
    await page.goto('/workspace.html?pseudo=1');

    const fits = await page.evaluate(
      () => document.documentElement.scrollWidth <= document.documentElement.clientWidth,
    );
    expect(fits).toBe(true);

    // Single disclaimer + date in footer only.
    await expect(page.locator('footer')).toHaveCount(1);
    await expect(page.locator('footer')).toContainText('GPL-3.0-');
    await expect(page.locator('footer')).toContainText('Dec 3, 2026');

    await page.locator('#access-token').fill(VALID_TOKEN);
    await page.locator('form button[type="submit"]').first().click();
    await expect(page.getByRole('status')).toContainText('［Réésóóúúrcéé líímíít');
  });

  test('supports keyboard-only navigation and maps unauthorized and not_found errors', async ({
    page,
  }) => {
    let stage = 'unauthorized';

    await page.route('**/api/v1/auth', async route => {
      if (stage === 'unauthorized') {
        await route.fulfill({
          status: 401,
          contentType: 'application/json',
          body: JSON.stringify({ code: 'unauthorized' }),
        });
        return;
      }
      await route.fulfill({ status: 204 });
    });

    await page.route('**/api/v1/connections', async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify([
          {
            id: CONN_ID,
            name: 'Mock terminal',
            protocol: 'local_shell',
            capabilities: ['terminal'],
          },
        ]),
      });
    });

    await page.route('**/api/v1/sessions', async route => {
      await route.fulfill({
        status: 404,
        contentType: 'application/json',
        body: JSON.stringify({ code: 'not_found' }),
      });
    });

    await page.goto('/workspace.html');
    const language = page.getByLabel('界面语言');
    await language.selectOption('en');

    // Start the tab sequence from the language control.
    await page.getByLabel('Language', { exact: true }).press('Tab');
    await expect(page.getByRole('button', { name: 'Workspace notes' })).toBeFocused();
    await page.keyboard.press('Tab');
    const tokenInput = page.getByLabel('Access token');
    await expect(tokenInput).toBeFocused();

    await page.keyboard.type(VALID_TOKEN);
    await page.keyboard.press('Enter');
    await expect(page.getByRole('status')).toContainText('Access token was rejected or expired.');

    stage = 'ok';
    await tokenInput.fill(VALID_TOKEN);
    await page.keyboard.press('Enter');

    await page.getByRole('button', { name: 'Open terminal · Mock terminal', exact: true }).click();
    await expect(page.getByRole('status')).toContainText('Connection or session was not found.');
  });
});

test.describe('Touch SSH workspace', () => {
  test.use({ locale: 'en-US', viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });

  test('authenticated touch tools never take a second row or displace the active terminal', async ({ page }) => {
    const profile = {id: CONN_ID, name: 'Phone SSH', host: 'example.invalid', port: 22, username: 'tester', personal: false};
    await page.route('**/api/v1/auth', route => route.fulfill({status: 204, headers: {'x-termera-workstation': '1'}}));
    await page.route('**/api/v1/workstation', route => route.fulfill({
      json: {instance: 'fixture', account: 'tester', role: 'use', profiles: [profile], users: []},
    }));
    await page.route('**/api/v1/files/**', route => route.fulfill({json: []}));
    await page.route('**/api/v1/connections', route => route.fulfill({
      json: [{...profile, protocol: 'ssh', capabilities: ['terminal']}],
    }));
    await page.route('**/api/v1/sessions', route => route.request().method() === 'GET'
      ? route.fulfill({json: []})
      : route.fulfill({status: 201, json: {
        id: SESSION_ID, connection_id: CONN_ID, capability: 'terminal', state: {name: 'active', error: null},
      }}));
    await page.routeWebSocket(`**/api/v1/sessions/${SESSION_ID}/stream`, ws => ws.send(binaryChunk(1, 'ready')));
    await page.goto('/workspace.html');
    await page.getByLabel('Access token').fill(VALID_TOKEN);
    await page.getByRole('button', {name: 'Authenticate'}).tap();
    await page.getByRole('button', {name: 'Open terminal · Phone SSH'}).tap();
    const terminal = page.getByRole('region', {name: 'Terminal output for Phone SSH'});
    await expect(page.locator('#terminal-input')).toBeEnabled();
    for (const [width, height] of [[390, 844], [320, 300], [844, 390]]) {
      await page.setViewportSize({width, height});
      await expect(page.getByRole('navigation', {name: 'Workspace tools'})).toBeHidden();
      await expect.poll(async () => (await terminal.boundingBox())?.height).toBeGreaterThan(height - 120);
      for (const name of ['AI workspace', 'Files', 'Transfers']) {
        await page.getByLabel('Session actions', {exact: true}).tap();
        await page.getByRole('button', {name, exact: true}).tap();
        const dock = page.getByRole('complementary', {name, exact: true});
        await expect(dock).toBeVisible();
        expect((await dock.boundingBox()).width).toBeGreaterThan(width - 24);
        await expect(terminal).toBeHidden();
        await dock.getByRole('button', {name: 'Close panel'}).tap();
        await expect(terminal).toBeVisible();
      }
    }
  });

  test('a connection opens a dedicated terminal without opening the keyboard', async ({ page }) => {
    const secondConnection = '00000000000000000000000000000002';
    const secondSession = '000000000000000000000000000000bb';
    await page.route('**/api/v1/auth', route => route.fulfill({ status: 204 }));
    await page.route('**/api/v1/connections', route => route.fulfill({
      json: [
        { id: CONN_ID, name: 'Phone SSH', protocol: 'ssh', capabilities: ['terminal'] },
        { id: secondConnection, name: 'Second SSH', protocol: 'ssh', capabilities: ['terminal'] },
      ],
    }));
    await page.route('**/api/v1/sessions', route => {
      if (route.request().method() === 'GET') return route.fulfill({ json: [] });
      const connection = route.request().postDataJSON().connection_id;
      return route.fulfill({
        status: 201,
        json: {
          id: connection === CONN_ID ? SESSION_ID : secondSession,
          connection_id: connection,
          capability: 'terminal',
          state: { name: 'active', error: null },
        },
      });
    });
    await page.routeWebSocket(`**/api/v1/sessions/${SESSION_ID}/stream`, ws => {
      ws.send(binaryChunk(1, 'Phone terminal output'));
    });
    await page.routeWebSocket(`**/api/v1/sessions/${secondSession}/stream`, ws => {
      ws.send(binaryChunk(1, 'Second terminal output'));
    });

    await page.goto('/workspace.html');
    await page.getByLabel('Access token').fill(VALID_TOKEN);
    await page.getByRole('button', { name: 'Authenticate' }).tap();
    await page.getByRole('button', { name: 'Open terminal · Phone SSH' }).tap();
    const output = page.getByRole('region', { name: 'Terminal output for Phone SSH' });
    const input = page.getByRole('textbox', { name: 'Terminal input' });
    await expect(output).toContainText('Phone terminal output');
    await expect(input).toBeEnabled();
    await expect(input).not.toBeFocused();
    await expect(page.getByRole('navigation', { name: 'Workspace navigation' })).not.toBeVisible();
    await page.getByRole('button', { name: 'Back to connections' }).tap();
    await page.getByRole('button', { name: 'Open terminal · Second SSH' }).tap();
    await expect(page.getByRole('region', { name: 'Terminal output for Second SSH' })).toContainText('Second terminal output');
    await page.getByRole('combobox', { name: 'Open sessions', exact: true }).selectOption(SESSION_ID);
    await expect(output).toContainText('Phone terminal output');
    await page.getByRole('button', { name: 'Back to connections' }).tap();
    await page.getByRole('button', { name: 'Workspace', exact: true }).tap();
    await expect(output).toContainText('Phone terminal output');
    await expect(input).not.toBeFocused();
    await expect.poll(() => page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  });
});
