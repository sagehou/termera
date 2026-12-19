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
  await page.context().grantPermissions(['clipboard-read','clipboard-write']);
  await output.locator('.xterm-screen').dblclick({position:{x:12,y:6}});
  await page.getByLabel('Session actions',{exact:true}).click();
  await button(page,'Copy terminal output').click();
  await expect.poll(()=>page.evaluate(()=>navigator.clipboard.readText())).toBe('ZBCD');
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

  // The VT and text history have separate sinks. Switching views must neither
  // lose already decoded frames nor replay input into the SSH session.
  await page.getByLabel('Session actions', {exact: true}).click();
  await button(page, 'Text history').click();
  await expect(output.locator('code')).toContainText('入力');
  await page.evaluate(() => window.sendFixture('during-history'));
  await expect(output.locator('code')).toContainText('during-history');
  await page.getByLabel('Session actions', {exact: true}).click();
  await button(page, 'Interactive terminal').click();
  await expect(output.locator('.xterm-screen')).toContainText('during-history');
  expect(sockets).toHaveLength(1);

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
  for (const [href, expected] of [['/THIRD_PARTY_NOTICES.md','Third-party notices'],['/assets/terminal-licenses.txt','@xterm/addon-fit']]) {
    await expect(footer.locator('a[href="' + href + '"]')).toHaveCount(1);
    expect(await (await page.request.get(href)).text()).toContain(expected);
  }
  const license = footer.getByRole('link', { name: /GPL/ });
  await expect(license).toHaveAttribute('href', '/LICENSE');
  await license.press('Enter');
  await expect(page).toHaveURL(/\/LICENSE$/);
  await expect(page.locator('body')).toContainText('GNU GENERAL PUBLIC LICENSE');
});

import { access, readFile, writeFile, unlink } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { randomBytes } from 'node:crypto';

const auth = token => ({ Authorization: 'Bearer ' + token });
const button = (page, name) => page.getByRole('button', {name, exact:true});
const fixture = '1'.padStart(32, '0');
const control = name => join(dirname(process.env.TERMERA_FIXTURE_ROOT), name);

async function login(page) {
  await page.goto('/');
  await page.locator('#access-token').fill(owner);
  await button(page, 'Authenticate').click();
  await expect(page.getByRole('navigation', {name:'Workspace navigation'}).getByRole('button', {name:'Settings',exact:true})).toBeVisible();
}

test('production AI dock sends one explicit turn to the chosen service model', async ({page,request}) => {
  await login(page);
  await button(page,'Open terminal · Fixture SSH').click();
  await expect(page.locator('#terminal-input')).toBeEnabled({timeout:12000});
  await button(page.getByRole('navigation',{name:'Workspace tools'}),'AI workspace').click();
  const dock = page.getByRole('complementary',{name:'AI workspace',exact:true});
  const opening = page.waitForResponse(response => response.url().endsWith('/assistant/conversations'));
  await button(dock,'New chat').click();
  const opened = await opening;
  const info = await opened.json();
  expect(Object.keys(info).sort()).toEqual(['id','model','models']);
  expect(info.models).toEqual(['fixture-first','fixture-second']);
  const start = opened.url().replace(/conversations$/, 'runs');
  for (const token of [other, coworker]) {
    const denied = await request.post(start,{headers:auth(token),data:{conversation:info.id,text:'foreign'}});
    expect(denied.status()).toBe(404);
  }
  const rejected = await request.post(start,{headers:auth(owner),
    data:{conversation:info.id,text:'unknown model',model:'not-registered'}});
  expect(rejected.status()).toBe(400);
  const picker = dock.getByRole('combobox',{name:'AI model'});
  await expect(picker).toHaveValue('fixture-first');
  await picker.selectOption('fixture-second');
  await dock.getByRole('textbox').fill('Review the fixture');
  await button(dock,'Send').click();
  await expect(dock.getByRole('log')).toContainText('Fixture complete');
  await expect(page.locator('#terminal-input')).toHaveValue('');
  await button(dock,'Close panel').click();
  await page.getByLabel('Session actions', {exact:true}).click();
  await button(page,'End session').click();
  await button(page.getByRole('dialog', {name:'End session'}),'End session').click();
  await expect(page.getByText('No active terminal session.', {exact:true})).toBeVisible();
});

test('personal profiles inherit an approved owner destination and cannot change trust', async ({page,request}) => {
  const save = {action:'save', name:'Personal', source:fixture};
  const edit = (token, data) => request.post('/api/v1/profiles', {headers:auth(token),data});
  expect((await edit(owner,{...save,host:'example.invalid'})).status()).toBe(400);
  for (const token of [other,coworker]) expect((await edit(token,save)).status()).toBe(404);
  await login(page);
  await button(page,'Create connection').click();
  const name = page.getByLabel('Connection name',{exact:true});
  await name.fill('Personal');
  await button(page,'Save').click();
  await expect(button(page,'Open terminal · Personal')).toBeVisible();
  await button(page,'Edit connection').click();
  await name.fill('Renamed');
  await button(page,'Save').click();
  await expect(button(page,'Open terminal · Renamed')).toBeVisible();
  page.once('dialog', dialog => dialog.accept());
  await button(page,'Delete connection').click();
  await expect(button(page,'Open terminal · Renamed')).toHaveCount(0);
});

test('OpenSSH SFTP operations enforce owner, bounds, interruption and integrity', async ({page,request}) => {
  const list = (token, path = []) => request.post('/api/v1/files/' + fixture + '/' + 'a'.repeat(32), {
    headers:auth(token), data:Buffer.from(JSON.stringify({action:'list',path})+'\n')
  });
  for (const token of [other,coworker]) expect((await list(token)).status()).toBe(404);
  expect((await list(owner,['..'])).status()).toBe(400);
  const corrupted = await request.post('/api/v1/files/' + fixture + '/' + fixture, {
    headers: auth(owner),
    data: Buffer.from(JSON.stringify({action:'upload',path:['invalid'],digest:'0'.repeat(64)})+'\nwrong')
  });
  expect((await corrupted.json()).code).toBe('source_changed');
  await login(page);
  await button(page,'Open files').click();
  const create = button(page,'New folder');
  await expect(create).toBeEnabled();
  page.once('dialog',dialog=>dialog.accept('reports'));
  await create.click();
  await expect(button(page,'reports/')).toBeVisible();
  page.once('dialog',dialog=>dialog.accept('renamed'));
  await button(page,'Rename').click();
  await button(page,'renamed/').click();
  await expect(create).toBeEnabled();
  const buffer = randomBytes(131073);
  for (const upload of [true,false]) {
    await writeFile(control('pause'),'');
    try {
      if (upload) await page.locator('input[type=file]').setInputFiles({name:'data.bin',mimeType:'application/octet-stream',buffer});
      else await button(page,'Download').click();
      await expect.poll(()=>access(control('started')).then(()=>true,()=>false)).toBe(true);
      expect((await list(owner)).status()).toBe(429);
      await button(page,'Stop transfer').click();
      await expect(button(page,'Retry copy')).toBeVisible();
    } finally {
      await unlink(control('pause'));
      await unlink(control('started')).catch(()=>{});
    }
    await expect.poll(async () => (await list(owner)).status()).toBe(200);
    const download = upload ? undefined : page.waitForEvent('download');
    await button(page,'Retry copy').click();
    if (upload) await expect(button(page,'Download')).toBeEnabled();
    else expect((await readFile(await (await download).path())).equals(buffer)).toBe(true);
  }
  // A duplicate remains on the server until the client chooses a new name.
  const second = Buffer.from('second copy');
  await page.locator('input[type=file]').setInputFiles({name:'data.bin',mimeType:'application/octet-stream',buffer:second});
  await button(page,'Keep both').click();
  await expect(page.getByText('data (2).bin',{exact:true})).toBeVisible();
  const folder = join(process.env.TERMERA_FIXTURE_ROOT,'renamed');
  expect((await readFile(join(folder,'data.bin'))).equals(buffer)).toBe(true);
  expect((await readFile(join(folder,'data (2).bin'))).equals(second)).toBe(true);
  page.once('dialog', dialog => dialog.accept());
  await page.locator('li').filter({hasText:'data (2).bin'}).getByRole('button',{name:'Delete'}).click();
  await expect(page.getByText('data (2).bin',{exact:true})).toHaveCount(0);
  // Preview is a separate read with a smaller cap, including for direct API callers.
  const preview = (token, name) => request.post('/api/v1/files/' + fixture + '/' + fixture, {
    headers: auth(token), data: Buffer.from(JSON.stringify({action:'preview', path:['renamed',name]}) + '\n'),
  });
  expect((await preview(owner, 'data.bin')).status()).toBe(429);
  page.once('dialog',dialog=>dialog.accept());
  await button(page,'Delete').click();
  await expect(button(page,'Download')).toHaveCount(0);

  const content = Buffer.alloc(65536, 'a');
  content.write('配置\n<code>literal</code>');
  await page.locator('input[type=file]').setInputFiles({name:'preview.txt', mimeType:'text/plain', buffer:content});
  const view = button(page, 'Preview');
  await expect(view).toBeEnabled();
  for (const token of [other, coworker]) expect((await preview(token, 'preview.txt')).status()).toBe(404);
  await view.click();
  const shown = page.getByRole('region', {name:'File content'});
  await expect(shown).toBeVisible();
  expect(await shown.textContent()).toBe(content.toString());
  await button(page, 'Close preview').click();
  await expect(view).toBeFocused();

  const file = join(folder, 'preview.txt');
  const input = page.getByRole('textbox', {name:'File content'});
  await view.click();
  await button(page,'Edit').click();
  await input.fill('配置 v2');
  page.once('dialog', dialog => dialog.accept());
  await button(page,'Save original').click();
  await expect(page.getByText('File saved.', {exact:true})).toBeVisible();
  expect(await readFile(file, 'utf8')).toBe('配置 v2');
  await view.click();
  await button(page,'Edit').click();
  await input.fill('配置 v3');
  // Same size, different bytes. The edited original must remain intact.
  await writeFile(file, '配置 v4');
  page.once('dialog', dialog => dialog.accept());
  await button(page,'Save original').click();
  await expect(page.getByText(/The original changed/)).toBeVisible();
  page.once('dialog', dialog => dialog.accept('safe-copy.txt'));
  await button(page,'Save copy').click();
  await expect(page.getByText('Copy saved.', {exact:true})).toBeVisible();
  expect(await readFile(file, 'utf8')).toBe('配置 v4');
  expect(await readFile(join(folder, 'safe-copy.txt'), 'utf8')).toBe('配置 v3');
});

test('a paused SFTP upload remains attached to A while using a second profile, then returns to its folder', async ({page, request}) => {
  const profiles = await (await request.get('/api/v1/workstation', {headers:auth(owner)})).json();
  const a = profiles.profiles.find(profile => profile.name === title);
  const response = await request.post('/api/v1/profiles', {
    headers:auth(owner), data:{action:'save', source:a.id, name:'Fixture B'},
  });
  expect(response.ok()).toBe(true);
  const profileB = (await (await request.get('/api/v1/workstation', {headers:auth(owner)})).json())
    .profiles.find(profile => profile.name === 'Fixture B');
  const path = 'background-upload';
  const name = 'pinned.bin';
  const bytes = randomBytes(131073);
  let bSession;
  try {
    await login(page);
    // Use A's contextual Files entry before starting another SSH terminal.
    const aRow = page.locator('li').filter({has:button(page, 'Open terminal · Fixture SSH')});
    await aRow.getByRole('button',{name:'Open files',exact:true}).click();
    const fileDock = page.getByRole('complementary', {name:'Files',exact:true});
    await expect(fileDock.getByLabel('Choose a saved connection')).toHaveValue(a.id);
    await expect(button(page,'New folder')).toBeEnabled();
    page.once('dialog', dialog => dialog.accept(path));
    await button(page,'New folder').click();
    await button(page,path+'/').click();
    await expect(fileDock).toContainText('~/'+path);
    await writeFile(control('pause'),'');
    try {
      await fileDock.locator('input[type=file]').setInputFiles({name,mimeType:'application/octet-stream',buffer:bytes});
      await expect.poll(()=>access(control('started')).then(()=>true,()=>false)).toBe(true);
      // Use a second authorized terminal while the upload is blocked in OpenSSH.
      await page.getByRole('navigation', {name:'Workspace navigation'}).getByRole('button',{name:'Connections',exact:true}).click();
      await button(page,'Open terminal · Fixture B').click();
      const bTab = page.getByRole('tab',{name:'Fixture B',exact:true});
      await expect(bTab).toHaveAttribute('aria-selected','true');
      bSession = (await bTab.getAttribute('id')).slice(4);
      await page.getByRole('navigation',{name:'Workspace tools'}).getByRole('button',{name:'Transfers',exact:true}).click();
      const queue = page.getByRole('complementary',{name:'Transfers',exact:true});
      await expect(queue).toContainText(title);
      await expect(queue).toContainText(path+'/'+name);
      await expect(queue.getByRole('button',{name:'Stop transfer',exact:true})).toBeEnabled();
      await unlink(control('pause'));
      await expect.poll(async () => (await readFile(join(process.env.TERMERA_FIXTURE_ROOT,path,name)).catch(()=>Buffer.alloc(0))).equals(bytes)).toBe(true);
      await page.getByRole('navigation',{name:'Workspace tools'}).getByRole('button',{name:'Files',exact:true}).click();
      await fileDock.getByLabel('Choose a saved connection').selectOption(a.id);
      await expect(fileDock).toContainText('~/'+path);
      await expect(fileDock).toContainText(name);
      const download = page.waitForEvent('download');
      await fileDock.getByRole('button',{name:'Download',exact:true}).click();
      expect((await readFile(await (await download).path())).equals(bytes)).toBe(true);
      // Verify that Settings affects a real preference and survives reload without persisting credentials.
      await button(page,'Settings').click();
      await page.getByLabel('Terminal font size').selectOption('17');
      await page.getByLabel('Scrollback lines').selectOption('750');
      await page.getByLabel('Terminal palette').selectOption('paper');
      await page.getByLabel('Cursor shape').selectOption('bar');
      await expect(page.locator('.type-sample')).toHaveCSS('background-color','rgb(247, 247, 242)');
      await page.reload();
      await login(page);
      await button(page,'Settings').click();
      await expect(page.getByLabel('Terminal font size')).toHaveValue('17');
      await expect(page.getByLabel('Scrollback lines')).toHaveValue('750');
      await expect(page.getByLabel('Terminal palette')).toHaveValue('paper');
      await expect(page.getByLabel('Cursor shape')).toHaveValue('bar');
      await button(page, 'Reset terminal settings').click();
      await expect(page.getByLabel('Terminal palette')).toHaveValue('graphite');
      await expect(page.getByLabel('Cursor shape')).toHaveValue('block');
    } finally {
      await unlink(control('pause')).catch(()=>{});
      await unlink(control('started')).catch(()=>{});
    }
  } finally {
    if (bSession) await request.delete('/api/v1/sessions/'+bSession,{headers:auth(owner)});
    const deleted = await request.post('/api/v1/profiles',{headers:auth(owner),data:{action:'delete',id:profileB.id}});
    expect(deleted.ok()).toBe(true);
  }
});

test('expiry and tenant administrator revocation stop admission and active streams', async ({page,request}) => {
  const catalog = token => request.get('/api/v1/workstation',{headers:auth(token)});
  expect((await catalog(process.env.TERMERA_WEB_E2E_EXPIRED)).status()).toBe(401);
  const grant = (token, role) => request.post('/api/v1/access',{headers:auth(token),data:{user:fixture,role}});
  expect((await grant(other,'disabled')).status()).toBe(403);
  const admin = await page.context().newPage();
  await admin.goto('/');
  await admin.locator('#access-token').fill(coworker);
  await button(admin,'Authenticate').click();
  await button(admin,'Settings').click();
  const picker = admin.locator('label.setting-row').filter({hasText:fixture}).locator('select');
  const changed = admin.waitForResponse(r => r.url().endsWith('/api/v1/access'));
  await picker.selectOption('use');
  expect((await changed).status()).toBe(204);
  await expect(picker).toHaveValue('use');
  await admin.close();
  try {
    expect((await request.post('/api/v1/profiles',{headers:auth(owner),data:{action:'save',source:fixture,name:'blocked'}})).status()).toBe(403);
    await login(page);
    await expect(button(page,'Create connection')).toHaveCount(0);
    const ws = page.waitForEvent('websocket');
    await button(page,'Open terminal · Fixture SSH').click();
    const closed = (await ws).waitForEvent('close');
    await expect(page.locator('#terminal-input')).toBeEnabled({timeout:12000});
    expect((await grant(coworker,'disabled')).status()).toBe(204);
    await closed;
    expect((await catalog(owner)).status()).toBe(401);
  } finally {
    expect((await grant(coworker,'manage')).status()).toBe(204);
  }
  expect((await catalog(owner)).status()).toBe(200);
});

test('leave a live session and save only its recovery metadata', async ({page}) => {
  await login(page);
  await button(page,'Open terminal · Fixture SSH').click();
  await expect(page.locator('#terminal-input')).toBeEnabled({timeout:12000});
  const metadata = await page.evaluate(() => Object.entries(sessionStorage).filter(([key]) => key.startsWith('termera.sessions.')));
  expect(metadata).toHaveLength(1);
  expect(Object.keys(JSON.parse(metadata[0][1])).sort()).toEqual(['instance','profiles']);
  await writeFile(control('metadata'), JSON.stringify(metadata));
});

test('post-restart shows ended sessions, requires explicit login and rejects a changed host key', async ({page,request}) => {
  const bad = await request.post('/api/v1/files/' + '2'.padStart(32,'0') + '/' + fixture, {
    headers:auth(other), data:Buffer.from('{"action":"list","path":[]}\n')
  });
  expect((await bad.json()).code).toBe('ssh_host_key_changed');
  const metadata = JSON.parse(await readFile(control('metadata'),'utf8'));
  await page.addInitScript(entries => {
    for (const [key,value] of entries) sessionStorage.setItem(key,value);
  },metadata);
  const sockets = [];
  page.on('websocket',socket=>sockets.push(socket.url()));
  await login(page);
  await expect(page.getByText('Session ended after service restart.')).toBeVisible();
  expect(sockets).toHaveLength(0);
  await button(page,'Open terminal · Fixture SSH').click();
  await expect(page.locator('#terminal-input')).toBeEnabled({timeout:12000});
  expect(sockets).toHaveLength(1);
});
