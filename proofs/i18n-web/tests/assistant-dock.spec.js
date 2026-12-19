// SPDX-License-Identifier: GPL-3.0-only
import { expect, test } from '@playwright/test';

test.use({locale:'en-US'});

test('AI dock retains separate chats and drafts for two SSH sessions with the same profile', async ({page}) => {
  const token = 'ab'.repeat(32);
  const instance = '1'.repeat(16);
  const ids = [instance+'0000000000000001', instance+'0000000000000002'];
  const profile = {
    id:'0'.repeat(31)+'a', name:'Shared host', host:'example.test',
    port:22, username:'tester', fingerprint:'fixture', personal:false,
  };
  let sessions = 0;
  const bound = [];
  const runs = [];
  const inputFrames = [];
  await page.route('**/api/v1/auth', r => r.fulfill({status:204,headers:{'x-termera-workstation':'1'}}));
  await page.route('**/api/v1/workstation', r => r.fulfill({json:{
    instance,account:'fixture',profiles:[profile],role:'use',users:[],
  }}));
  await page.route('**/api/v1/connections', r => r.fulfill({
    json:[{id:profile.id,name:profile.name,protocol:'ssh',capabilities:['terminal']}],
  }));
  await page.route('**/api/v1/sessions', r => {
    if (r.request().method() === 'GET') return r.fulfill({json:[]});
    const id = ids[sessions++];
    return r.fulfill({status:201,json:{id,connection_id:profile.id,capability:'terminal',state:{name:'active',error:null}}});
  });
  for (const id of ids) await page.routeWebSocket(`**/api/v1/sessions/${id}/stream`, ws => {
    ws.onMessage(data => {
      if (typeof data !== 'string' || !data.includes('resize')) inputFrames.push(id);
    });
    ws.send(JSON.stringify({kind:'session.state_changed',session_id:id,sequence:'1',state:{name:'active',error:null}}));
  });
  await page.route('**/api/v1/sessions/*/assistant/**', r => {
    const [id, scope, kind, entry] = new URL(r.request().url()).pathname.split('/').slice(4);
    expect(scope).toBe('assistant');
    if (kind === 'conversations' && !entry) {
      bound.push(id);
      return r.fulfill({json:{id:String(bound.length),model:'test model',models:['test model','second model']}});
    }
    if (kind === 'runs' && !entry) {
      runs.push({id,...r.request().postDataJSON()});
      return r.fulfill({json:{run:String(runs.length)}});
    }
    if (kind === 'runs') return r.fulfill({json:{events:[{kind:'completed',text:'Scoped reply\n```sh\nprintf test\n```'}],finished:true}});
    return r.fulfill({status:204});
  });
  const rail = page.getByRole('navigation',{name:'Workspace navigation'});
  const tools = page.getByRole('navigation',{name:'Workspace tools'});
  const dock = page.getByRole('complementary',{name:'AI workspace',exact:true});
  const prompt = dock.getByRole('textbox',{name:'Ask a question. Omit secrets.'});
  const open = () => page.getByRole('button',{name:'Open terminal · Shared host',exact:true}).click();
  await page.goto('/workspace.html');
  await page.getByLabel('Access token',{exact:true}).fill(token);
  await page.getByRole('button',{name:'Authenticate',exact:true}).click();
  await open();
  await tools.getByRole('button',{name:'AI workspace'}).click();
  await dock.getByRole('button',{name:'New chat',exact:true}).click();
  await prompt.fill('A draft');
  const hosts = page.getByRole('region', {name:'Hosts', exact:true});
  const filter = hosts.getByRole('searchbox', {name:'Find hosts'});
  await filter.fill('unrelated');
  await expect(hosts.getByRole('button',{name:'Open terminal · Shared host'})).toHaveCount(0);
  await filter.fill('example.test');
  await hosts.getByRole('button',{name:'Open terminal · Shared host'}).click();
  await dock.getByRole('button',{name:'New chat',exact:true}).click();
  await expect(dock.getByLabel('Bind to SSH session')).toHaveValue(ids[1]);
  await dock.getByRole('button',{name:'New chat',exact:true}).last().click();
  const model = dock.getByRole('combobox',{name:'AI model'});
  await model.focus();
  await model.press('ArrowDown');
  await expect(model).toHaveValue('second model');
  expect(runs).toHaveLength(0);
  await prompt.fill('B prompt');
  await dock.getByRole('button',{name:'Send',exact:true}).click();
  await expect(dock.getByText('Scoped reply')).toBeVisible();
  expect(bound).toEqual(ids);
  expect(runs).toEqual([{id:ids[1],conversation:'2',text:'B prompt',model:'second model'}]);
  const tabs = dock.getByRole('tablist',{name:'AI workspace'});
  const draft = page.locator('#terminal-input');
  const insert = dock.getByRole('button', {name:'Insert into terminal draft'});
  await draft.fill('keep');
  await expect(insert).toBeDisabled();
  await draft.fill('');
  await expect(insert).toBeEnabled();
  const sent = inputFrames.length;
  await insert.click();
  await expect(draft).toHaveValue('printf test');
  await expect(insert).toBeDisabled();
  expect(inputFrames).toHaveLength(sent);
  await page.locator('#tab-' + ids[0]).click();
  await expect(draft).toHaveValue('');
  await expect(insert).toBeDisabled();
  await page.locator('#tab-' + ids[1]).click();
  await expect(draft).toHaveValue('printf test');
  await tabs.getByRole('tab',{name:/#1$/}).click();
  await expect(model).toHaveValue('test model');
  await expect(prompt).toHaveValue('A draft');
  await dock.getByRole('button',{name:'Open bound terminal · Shared host · #1'}).click();
  await expect(page.locator('#tab-' + ids[0])).toHaveAttribute('aria-selected','true');
  await expect(prompt).toHaveValue('A draft');
  // Changing the application page must not destroy those authenticated chats.
  await rail.getByRole('button',{name:'Settings',exact:true}).click();
  await expect(dock).toBeHidden();
  await rail.getByRole('button',{name:'Workspace',exact:true}).click();
  await expect(prompt).toHaveValue('A draft');
  await dock.getByRole('button',{name:'Close panel',exact:true}).click();
  await tools.getByRole('button',{name:'AI workspace'}).click();
  await expect(prompt).toHaveValue('A draft');
  expect(bound).toHaveLength(2);
});
