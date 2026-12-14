// SPDX-License-Identifier: GPL-3.0-only

import { expect, test } from '@playwright/test';

const owner = process.env.TERMERA_WEB_E2E_TOKEN;
const other = process.env.TERMERA_WEB_E2E_OTHER_TOKEN;
const coworker = process.env.TERMERA_WEB_E2E_COWORKER_TOKEN;
const title = 'Fixture SSH';
const text = 'disposable browser session 界 <pane>';

test('a provisioned SSH workspace reconnects over a tenant-scoped WebSocket', async ({ page, request, baseURL }) => {
  expect(Boolean(owner && other && coworker)).toBe(true);
  const headers = token => ({ Authorization: `Bearer ${token}` });
  const sockets = [];
  page.on('websocket', socket => sockets.push(socket.url()));
  await page.addInitScript(() => {
    const BrowserSocket = window.WebSocket;
    window.WebSocket = class extends BrowserSocket {
      constructor(...args) {
        super(...args);
        window.sendFixture = data => this.send(new TextEncoder().encode(data));
        window.detachFixtureStream = () => this.close();
      }
    };
  });

  const list = '/api/v1/connections';
  const unauthorized = await request.get(list);
  expect(unauthorized.status()).toBe(401);
  const ownProfiles = await request.get(list, { headers: headers(owner) });
  expect(ownProfiles.status()).toBe(200);
  const [profile] = await ownProfiles.json();
  expect(profile).toEqual({
    id: expect.any(String), name: title, protocol: 'ssh', capabilities: ['terminal'],
  });
  for (const token of [other, coworker]) {
    const foreignProfiles = await request.get(list, { headers: headers(token) });
    expect(await foreignProfiles.json()).toEqual([]);
    const denied = await request.post('/api/v1/sessions', {
      headers: headers(token),
      data: { connection_id: profile.id, capability: 'terminal' },
    });
    expect(denied.status()).toBe(404);
  }

  await page.goto('/');
  await page.getByLabel('Access token', { exact: true }).fill(owner);
  await page.getByRole('button', { name: 'Authenticate', exact: true }).click();
  await page.getByRole('button', { name: `Open terminal · ${title}`, exact: true }).click();

  const input = page.locator('#terminal-input');
  const output = page.getByRole('region', { name: `Terminal output for ${title}`, exact: true });
  await expect(input).toBeEnabled({ timeout: 12_000 });
  await input.fill(text);
  await page.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(output).toContainText(text);
  expect(sockets).toHaveLength(1);

  expect(sockets[0]).toMatch(/^wss:/);
  await page.evaluate(() => window.sendFixture('\x1b[2J\x1b[HABCD\rZ'));
  await expect(output).toContainText('ZBCD');
  await page.evaluate(() => window.sendFixture('\x1b[?1049hALT'));
  await expect(output).toContainText('ALT');
  await expect(output).not.toContainText('ZBCD');
  await page.evaluate(() => window.sendFixture('\x1b[?1049l'));
  await expect(output).toContainText('ZBCD');
  await page.setViewportSize({width: 1080, height: 820});
  await expect(output).toContainText('pty:');
  await output.locator('textarea').focus();
  await page.keyboard.type('raw');
  await expect(output).toContainText('raw');
  await output.locator('textarea').evaluate(el => {
    const data = new DataTransfer();
    data.setData('text/plain', 'pasted');
    el.dispatchEvent(new ClipboardEvent('paste', {clipboardData:data, bubbles:true}));
  });
  await expect(output).toContainText('pasted');
  const cdp = await page.context().newCDPSession(page);
  await cdp.send('Input.imeSetComposition', {text:'入力',selectionStart:2,selectionEnd:2});
  await cdp.send('Input.insertText', {text:'入力'});
  await expect(output).toContainText('入力');

  const stream = new URL(sockets[0]).pathname;
  const session = stream.replace(/\/stream$/, '');
  for (const token of [other, coworker]) {
    const close = await request.delete(session, { headers: headers(token) });
    expect(close.status()).toBe(404);
    const attach = await request.get(stream, {
      headers: {
        Origin: baseURL,
        Connection: 'Upgrade',
        Upgrade: 'websocket',
        'Sec-WebSocket-Version': '13',
        'Sec-WebSocket-Key': Buffer.alloc(16).toString('base64'),
        'Sec-WebSocket-Protocol': `termera.v1, termera.auth.${token}`,
      },
    });
    expect(attach.status()).toBe(404);
  }

  await page.evaluate(() => window.detachFixtureStream());
  await page.getByRole('button', { name: 'Reconnect', exact: true }).click();
  await expect(input).toBeEnabled();
  expect(sockets).toEqual([sockets[0], sockets[0]]);
  await input.fill('same SSH session');
  await page.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(output).toContainText('same SSH session');

  await page.reload();
  await page.getByLabel('Access token', { exact: true }).fill(owner);
  await page.getByRole('button', { name: 'Authenticate', exact: true }).click();
  await page.getByRole('button', { name: 'Reattach', exact: true }).click();
  await expect(input).toBeEnabled();
  expect(sockets).toEqual([sockets[0], sockets[0], sockets[0]]);
  await input.fill('SSH restored after reload');
  await page.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(output).toContainText('SSH restored after reload');

  await page.getByLabel('Session actions', { exact: true }).click();
  await page.getByRole('button', { name: 'End session', exact: true }).click();
  await page.getByRole('dialog', { name: 'End session' })
    .getByRole('button', { name: 'End session', exact: true }).click();
  await expect(page.getByText('No active terminal session.', { exact: true })).toBeVisible();
  expect((await request.delete(session, { headers: headers(owner) })).status()).toBe(404);
});

test('the workspace footer opens the GPLv3 terms with the keyboard before sign-in', async ({ page }) => {
  await page.goto('/');
  const footer = page.locator('footer');
  await expect(footer).toHaveCount(1);
  const license = footer.getByRole('link', { name: /GPL/ });
  await expect(license).toHaveAttribute('href', '/LICENSE');
  await license.press('Enter');
  await expect(page).toHaveURL(/\/LICENSE$/);
  await expect(page.locator('body')).toContainText('GNU GENERAL PUBLIC LICENSE');
});
