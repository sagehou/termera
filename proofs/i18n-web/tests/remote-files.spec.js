// SPDX-License-Identifier: GPL-3.0-only
import { createHash } from 'node:crypto';
import { test, expect } from '@playwright/test';

const profile = { id: '1'.padStart(32, '0'), name: 'Fixture SSH', host: 'example.invalid', username: 'tester', port: 22, personal: false };
const button = (page, name) => page.getByRole('button', {name, exact: true});

async function openFiles(page, size, respond) {
  await page.route('**/api/v1/auth', route => route.fulfill({status: 204, headers: {'x-termera-workstation': '1'}}));
  await page.route('**/api/v1/connections', route => route.fulfill({json: [{...profile, protocol: 'ssh', capabilities: ['terminal']}]}));
  await page.route('**/api/v1/sessions', route => route.fulfill({json: []}));
  await page.route('**/api/v1/workstation', route => route.fulfill({
    json: {instance: 'fixture', account: 'owner', role: 'use', profiles: [profile], users: []},
  }));
  await page.route('**/api/v1/files/**', async route => {
    const op = JSON.parse(route.request().postDataBuffer().toString('utf8'));
    if (op.action === 'list') {
      return route.fulfill({json: [
        {name: '配置.txt', regular: true, directory: false, size},
        {name: 'link', regular: false, directory: false, size: null},
      ]});
    }
    expect(op).toEqual({action: 'preview', path: ['配置.txt'], endpoint: {host:profile.host, port:22, username:profile.username}});
    return respond(route);
  });
  await page.goto('/workspace.html');
  await page.locator('#access-token').fill('1'.repeat(64));
  await button(page, 'Authenticate').click();
  await button(page, 'Open files').click();
  await expect(button(page, 'Preview')).toHaveCount(1);
}

function payload(body) {
  return {body, headers: {'x-content-sha256': createHash('sha256').update(body).digest('hex')}};
}

test('Web SFTP preview displays bounded text literally, then clears it and restores focus', async ({page}) => {
  const prefix = '配置\t<em>visible markup</em>\r\n';
  const text = prefix + 'a'.repeat(65536 - Buffer.byteLength(prefix));
  await page.setViewportSize({width: 360, height: 640});
  await openFiles(page, 65536, route => route.fulfill(payload(Buffer.from(text))));
  const open = button(page, 'Preview');
  await open.press('Enter');
  const dock = page.getByRole('complementary', {name: 'Files', exact: true});
  const content = dock.getByRole('region', {name: 'File content'});
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(content).toBeVisible();
  expect(await content.textContent()).toBe(text);
  await expect(content.locator('em')).toHaveCount(0);
  expect(await content.evaluate(el => el.scrollWidth <= el.clientWidth && el.scrollHeight > el.clientHeight)).toBe(true);
  await page.keyboard.press('Escape');
  await expect(open).toBeFocused();
  await expect(content).toHaveCount(0);
  await open.click();
  await button(page, 'Close preview').click();
  await expect(open).toBeFocused();
});

test('Web SFTP preview rejects invalid text, mismatched hashes and stale sizes', async ({page}) => {
  const responses = [
    payload(Buffer.from([0xc3, 0x28])),
    payload(Buffer.from('abc\x00')),
    {...payload(Buffer.from('expected')), body: 'altered'},
    payload(Buffer.alloc(65537, 'a')),
    payload(Buffer.alloc(0)),
  ];
  await openFiles(page, 1, route => route.fulfill(responses.shift()));
  for (const message of [
    'Use plain UTF-8 text.', 'Use plain UTF-8 text.',
    'SHA-256 verification failed.', 'The text exceeds 64 KiB.',
  ]) {
    await button(page, 'Preview').click();
    await expect(button(page, 'Preview')).toBeEnabled();
    await expect(page.getByText(message, {exact: true})).toBeVisible();
    await expect(page.getByRole('region', {name: 'File content'})).toHaveCount(0);
  }
  await button(page, 'Preview').click();
  await expect(page.getByRole('region', {name: 'File content'})).toHaveText('');
});

test('Web SFTP avoids fetching oversized previews and leaves Download available', async ({page}) => {
  await openFiles(page, 65537, () => { throw new Error('unexpected file request'); });
  await button(page, 'Preview').click();
  await expect(page.getByText('The text exceeds 64 KiB.')).toBeVisible();
  await expect(button(page, 'Download')).toBeEnabled();
});

test('Web SFTP preview cancellation targets the active ticket and never opens stale content', async ({page}) => {
  const {promise, resolve} = Promise.withResolvers();
  await openFiles(page, 1, async route => {
    resolve(route);
  });
  await page.route('**/api/v1/transfers/*', route => route.fulfill({status: 204}));
  await button(page, 'Preview').click();
  const read = await promise;
  const ticket = read.request().url().split('/').at(-1);
  const cancelled = page.waitForRequest('**/api/v1/transfers/' + ticket);
  await button(page, 'Stop transfer').click();
  expect((await cancelled).method()).toBe('DELETE');
  await read.fulfill(payload(Buffer.from('x')));
  await expect(button(page, 'Preview')).toBeEnabled();
  await expect(page.getByText('Copy cancelled.')).toBeVisible();
  await expect(page.getByRole('region', {name: 'File content'})).toHaveCount(0);
});

test('closing the nonmodal file dock drops an outstanding preview without reopening it', async ({page}) => {
  const {promise, resolve} = Promise.withResolvers();
  await openFiles(page, 1, route => { resolve(route); });
  await page.route('**/api/v1/transfers/*', route => route.fulfill({status: 204}));
  await button(page, 'Preview').click();
  const read = await promise;
  const ticket = read.request().url().split('/').at(-1);
  const cancelled = page.waitForRequest('**/api/v1/transfers/' + ticket);
  await button(page, 'Close panel').click();
  expect((await cancelled).method()).toBe('DELETE');
  await read.fulfill(payload(Buffer.from('x')));
  await button(page, 'Open files').click();
  await expect(button(page, 'Preview')).toBeEnabled();
  await expect(page.getByRole('region', {name: 'File content'})).toHaveCount(0);
});

test('directory filter, dock resizing and a create-only conflict survive panel changes', async ({page}) => {
  await page.setViewportSize({width:1440, height:900});
  await openFiles(page, 4, () => { throw new Error('unexpected preview'); });
  const splitter = page.getByRole('separator', {name:'Tool panel width'});
  const dock = page.getByRole('complementary', {name:'Files', exact:true});
  const width = async () => Math.round((await dock.boundingBox()).width);
  expect(await width()).toBe(356);
  await splitter.press('ArrowLeft');
  expect(await width()).toBe(372);
  await splitter.press('Home');
  expect(await width()).toBe(292);
  await splitter.press('End');
  expect(await width()).toBe(510);
  const search = page.getByRole('searchbox', {name:'Filter this directory'});
  await search.fill('link');
  await expect(button(page, 'Preview')).toHaveCount(0);
  await search.fill('');
  await button(page, 'Name descending').click();
  const requests = [];
  await page.route('**/api/v1/files/**', async route => {
    const body = route.request().postDataBuffer();
    const op = JSON.parse(body.subarray(0, body.indexOf(10)).toString('utf8'));
    if (op.action === 'list') return route.fulfill({json:[]});
    expect(op.action).toBe('upload');
    expect(route.request().url()).toContain('/files/' + profile.id + '/');
    expect(body.subarray(body.indexOf(10) + 1).toString()).toBe('safe');
    requests.push(op.path);
    if (requests.length === 1) return route.fulfill({status:409, json:{code:'conflict'}});
    return route.fulfill({json:{digest:op.digest}});
  });
  await dock.locator('input[type=file]').setInputFiles({name:'配置.txt', mimeType:'text/plain', buffer:Buffer.from('safe')});
  await expect(dock.getByText('配置 (2).txt', {exact:true})).toBeVisible();
  await button(page,'Close panel').click();
  await button(page,'Open files').click();
  await button(page,'Keep both').click();
  await expect.poll(() => requests).toEqual([['配置.txt'],['配置 (2).txt']]);
  await expect(button(page,'Keep both')).toHaveCount(0);
});

test('editor checks the original bytes and keeps a conflicted draft with the same profile', async ({page}) => {
  const before = Buffer.from('\ufeffone\r\n界');
  await openFiles(page, before.length, route => route.fulfill(payload(before)));
  await button(page, 'Preview').click();
  await button(page, 'Edit').click();
  const input = page.getByRole('textbox', {name:'File content'});
  await expect(input).toHaveValue('one\n界');
  await input.fill('界'.repeat(22000));
  await expect(button(page,'Save original')).toBeDisabled();
  await input.fill('two\n界');
  await button(page,'Close panel').click();
  await button(page,'Open files').click();
  await expect(input).toHaveValue('two\n界');
  const actions = [];
  await page.route('**/api/v1/files/**', async route => {
    const body = route.request().postDataBuffer();
    const split = body.indexOf(10);
    const op = JSON.parse(body.subarray(0, split).toString('utf8'));
    if (op.action === 'list') return route.fulfill({json:[]});
    expect(op.endpoint).toEqual({host:profile.host, port:22, username:profile.username});
    const draft = Buffer.from('\ufefftwo\r\n界');
    expect(op.digest).toBe(createHash('sha256').update(draft).digest('hex'));
    actions.push(op.action);
    if (op.action === 'replace') {
      expect(op.path).toEqual(['配置.txt']);
      expect(op.original_size).toBe(before.length);
      expect(body.subarray(split + 1)).toEqual(Buffer.concat([before, draft]));
      return route.fulfill({status:409, json:{code:'conflict'}});
    }
    expect(op.action).toBe('save_copy');
    expect(op.path).toEqual(['new.txt']);
    expect(body.subarray(split + 1)).toEqual(draft);
    return route.fulfill({json:{digest:op.digest}});
  });
  page.once('dialog', dialog => dialog.dismiss());
  await button(page,'Save original').click();
  expect(actions).toEqual([]);
  page.once('dialog', dialog => dialog.accept());
  await button(page,'Save original').click();
  await expect(page.getByText(/The original changed/)).toBeVisible();
  await expect(input).toHaveValue('two\n界');
  await expect(button(page,'Save original')).toHaveCount(0);
  page.once('dialog', dialog => dialog.accept('new.txt'));
  await button(page,'Save copy').click();
  await expect(page.getByText('Copy saved.', {exact:true})).toBeVisible();
  await expect(input).toHaveCount(0);
  expect(actions).toEqual(['replace','save_copy']);
});

test('a lost save response never retries or discards the editor automatically', async ({page}) => {
  await openFiles(page, 1, route => route.fulfill(payload(Buffer.from('a'))));
  await button(page,'Preview').click();
  await button(page,'Edit').click();
  const input = page.getByRole('textbox', {name:'File content'});
  await input.fill('next');
  let writes = 0;
  await page.route('**/api/v1/files/**', route => { writes++; return route.abort(); });
  page.once('dialog', dialog => dialog.accept());
  await button(page,'Save original').click();
  await expect(page.getByText(/Could not confirm/)).toBeVisible();
  await expect(button(page,'Save original')).toHaveCount(0);
  await expect(button(page,'Retry copy')).toHaveCount(0);
  page.once('dialog', dialog => dialog.dismiss());
  await button(page,'Discard draft').click();
  await expect(input).toHaveValue('next');
  page.once('dialog', dialog => dialog.accept());
  await button(page,'Discard draft').click();
  await expect(input).toHaveCount(0);
  expect(writes).toBe(1);
});
