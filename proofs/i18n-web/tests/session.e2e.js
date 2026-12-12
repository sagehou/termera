// SPDX-License-Identifier: GPL-3.0-only

import { expect, test } from '@playwright/test';

function proofToken() {
  const token = process.env.TERMERA_WEB_E2E_TOKEN;
  if (!token) throw new Error('Set TERMERA_WEB_E2E_TOKEN for the disposable proof server');
  return token;
}

test('the shared session can disconnect and reattach through a browser WebSocket', async ({ page, request }) => {
  const token = proofToken();
  const headers = { Authorization: `Bearer ${token}` };
  expect((await request.get('/healthz')).ok()).toBe(true);
  expect((await request.get('/api/v1/connections')).status()).toBe(401);
  const auth = await request.post('/api/v1/auth', { headers });
  expect(auth.status()).toBe(204);
  const response = await request.get('/api/v1/connections', { headers });
  expect(response.ok()).toBe(true);
  const [connection] = await response.json();
  expect(connection.capabilities).toContain('terminal');
  const opened = await request.post('/api/v1/sessions', {
    headers,
    data: { connection_id: connection.id, capability: 'terminal' },
  });
  expect(opened.status()).toBe(201);
  const { id } = await opened.json();

  try {
    await page.goto('/');
    const echoes = await page.evaluate(async ({ id, token }) => {
      const path = new URL(`/api/v1/sessions/${id}/stream`, location.href);
      path.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';

      async function exchange(input) {
        const socket = new WebSocket(path, ['termera.v1', `termera.auth.${token}`]);
        socket.binaryType = 'arraybuffer';
        let session;
        let generation;
        let output = '';
        const decoder = new TextDecoder();
        const closed = new Promise(resolve => socket.addEventListener('close', resolve, { once: true }));
        try {
          await new Promise((resolve, reject) => {
            const timer = setTimeout(() => reject(new Error('WebSocket output deadline')), 4_000);
            const fail = () => { clearTimeout(timer); reject(new Error('WebSocket ended early')); };
            socket.addEventListener('error', fail, { once: true });
            socket.addEventListener('close', fail, { once: true });
            socket.addEventListener('message', ({ data }) => {
              if (typeof data === 'string') {
                const event = JSON.parse(data);
                if (event.kind === 'session.state_changed' && event.state.name === 'active' && !session) {
                  session = event.session_id;
                  socket.send(new TextEncoder().encode(input));
                } else if (event.kind === 'error') {
                  fail();
                }
                return;
              }
              generation = new DataView(data).getUint16(0);
              output += decoder.decode(new Uint8Array(data, 2), { stream: true });
              if (output === input) {
                clearTimeout(timer);
                resolve();
              }
            });
          });
          return { protocol: socket.protocol, session, generation, output };
        } finally {
          socket.close();
          await closed;
        }
      }

      const first = await exchange('first 界\n');
      const second = await exchange('after reconnect\n');
      return [first, second];
    }, { id, token });
    expect(echoes).toEqual([
      { protocol: 'termera.v1', session: id, generation: 1, output: 'first 界\n' },
      { protocol: 'termera.v1', session: id, generation: 1, output: 'after reconnect\n' },
    ]);
  } finally {
    expect((await request.delete(`/api/v1/sessions/${id}`, { headers })).status()).toBe(204);
  }
  expect((await request.delete(`/api/v1/sessions/${id}`, { headers })).status()).toBe(404);
});

test('the workspace keeps its session while switching languages and reconnecting', async ({ page }) => {
  const streams = [];
  page.on('websocket', socket => streams.push(socket.url()));
  await page.addInitScript(() => {
    const BrowserSocket = window.WebSocket;
    window.WebSocket = class extends BrowserSocket {
      constructor(...args) {
        super(...args);
        window.disconnectTerminalForTest = () => this.close();
      }
    };
  });

  await page.goto('/');
  const token = proofToken();
  const access = page.getByLabel('Access token', { exact: true });
  await access.fill(token);
  await page.getByRole('button', { name: 'Authenticate', exact: true }).click();
  await page.getByRole('button', { name: 'Open terminal · Mock terminal', exact: true }).click();

  const input = page.getByRole('textbox', { name: 'Terminal input', exact: true });
  const output = () => page.getByText('browser 界 <pane>', { exact: false });
  await expect(input).toBeEnabled();
  await input.fill('browser 界 <pane>');
  await page.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(output()).toBeVisible();

  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByLabel('Language', { exact: true }).selectOption('zh-Hans');
  await page.getByRole('button', { name: '工作区', exact: true }).click();
  await expect(page.locator('html')).toHaveAttribute('lang', 'zh-Hans');
  await expect(output()).toBeVisible();
  await page.getByRole('button', { name: '设置', exact: true }).click();
  await page.getByLabel('界面语言', { exact: true }).selectOption('en');
  await expect(page.locator('html')).toHaveAttribute('lang', 'en');
  await page.getByRole('button', { name: 'Workspace', exact: true }).click();

  await page.evaluate(() => window.disconnectTerminalForTest());
  await page.getByRole('button', { name: 'Reconnect', exact: true }).click();
  await expect(input).toBeEnabled();
  await input.fill('after reconnect');
  await page.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(page.getByText('after reconnect', { exact: false })).toBeVisible();
  expect(streams).toEqual([streams[0], streams[0]]);
  await page.getByLabel('Session actions', { exact: true }).click();
  await page.getByRole('button', { name: 'End session', exact: true }).click();
  await page.getByRole('dialog', { name: 'End session' })
    .getByRole('button', { name: 'End session', exact: true }).click();
  await expect(page.getByText('No active terminal session.', { exact: true })).toBeVisible();

  const persisted = await page.evaluate(() => [
    location.href, ...Object.values(localStorage), ...Object.values(sessionStorage),
  ]);
  expect(persisted.every(value => !value.includes(token))).toBe(true);
});

test('the mobile workspace uses browser language until a preference is saved', async ({ browser, baseURL }) => {
  const context = await browser.newContext({
    baseURL, locale: 'zh-CN', viewport: { width: 390, height: 844 },
  });
  try {
    const page = await context.newPage();
    await page.goto('/');
    await expect(page.locator('html')).toHaveAttribute('lang', 'zh-Hans');
    await page.getByLabel('界面语言', { exact: true }).selectOption('en');
    await expect(page.locator('html')).toHaveAttribute('lang', 'en');
    await page.reload();
    await expect(page.locator('html')).toHaveAttribute('lang', 'en');
    const overflows = await page.evaluate(() => document.documentElement.scrollWidth > innerWidth);
    expect(overflows).toBe(false);
  } finally {
    await context.close();
  }
});
