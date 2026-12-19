<!-- SPDX-License-Identifier: GPL-3.0-only -->
<script lang="ts">
  import { onDestroy, tick, untrack } from 'svelte';
  import { call } from './workstation';
  import { ApiError, MAX_INPUT_BYTES } from './workspace-client';
  import { ask, available, bindTarget, closeChat, openChat, shellDraft, type Binding, type Request, type Target } from './assistant-client';

  let { token, account, instance, targets, activeSessionId, msg, onExpired, onJump, canDraft, onDraft }: {
    token: string; account: string; instance: string; targets: Target[]; activeSessionId: string | null;
    msg: (key: string) => string; onExpired: () => void; onJump: (id: string) => void;
    canDraft: boolean; onDraft: (id: string, line: string) => void;
  } = $props();

  type Turn = { suggestion?: string | null; question: string; answer: string; notice: string };
  type Chat = {
    id: string; binding: Binding; model: string; models: string[]; draft: string; turns: Turn[];
    controller: AbortController | null; expired: boolean;
  };

  // The parent keys this component by login, account and service instance.
  // Cleanup must still use the original credential, never the next login's.
  const credential = untrack(() => token);
  const request: Request = (path, signal, body, method) => call(credential, path, signal, body, method);
  let chats = $state<Chat[]>([]);
  let current = $state('');
  let selected = $derived(chats.find(item => item.id === current));
  let choosing = $state(true);
  let targetId = $state('');
  let picked = $derived(targets.find(t => t.id === (targetId || activeSessionId)) ?? (!targetId ? targets[0] : undefined));
  let opening = $state<AbortController | null>(null);
  let notice = $state('');
  let disposed = false;
  let log: HTMLDivElement | undefined = $state();
  let input: HTMLTextAreaElement | undefined = $state();

  function label(target: Target) {
    return target.name + ' · #' + target.id.slice(instance.length).replace(/^0+(?=.)/, '');
  }
  function live(chat: Chat) {
    return !disposed && !chat.expired && token === credential && available(chat.binding, account, instance, targets);
  }
  $effect(() => {
    for (const chat of chats) {
      if (!live(chat)) {
        chat.expired = true;
        chat.controller?.abort();
      }
    }
  });

  function release(chat: Chat) {
    chat.controller?.abort();
    void closeChat(request, chat.binding, chat.id).catch(() => {
      // The server also reclaims the context when the SSH lease closes.
    });
  }

  onDestroy(() => {
    disposed = true;
    opening?.abort();
    chats.forEach(release);
  });

  function errorKey(error: unknown) {
    if (error instanceof ApiError) {
      if (error.status === 401) { onExpired(); return 'error-unauthorized'; }
      if (error.code === 'unsupported') return 'web-ai-disabled';
      if (error.code === 'not_found') return 'web-ai-unavailable';
      if (error.code === 'resource_exhausted') return 'error-resource-exhausted';
      if (error.code === 'invalid_input') return 'error-invalid-input';
    }
    return error instanceof DOMException && error.name === 'TimeoutError' ? 'error-deadline-exceeded' : 'web-ai-failed';
  }

  async function create() {
    if (opening || !picked || chats.length >= 32 || token !== credential) return;
    const controller = new AbortController();
    opening = controller;
    notice = '';
    try {
      const binding = bindTarget(account, instance, picked);
      const info = await openChat(request, binding, controller.signal);
      const chat = { ...info, binding, turns: [], draft: '', controller: null, expired: false };
      if (!live(chat)) {
        release(chat);
        notice = 'web-ai-unavailable';
        return;
      }
      chats.push(chat);
      current = chat.id;
      choosing = false;
      await tick();
      input?.focus();
    } catch (error) {
      if (!disposed) notice = errorKey(error);
    } finally { opening = null; }
  }

  function selectChat(id: string) {
    current = id;
    choosing = false;
    notice = '';
  }

  function handleChatTabKey(event: KeyboardEvent, index: number) {
    if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
    event.preventDefault();
    const last = chats.length - 1;
    const next = event.key === 'Home' ? 0 : event.key === 'End' ? last
      : event.key === 'ArrowLeft' ? (index === 0 ? last : index - 1)
      : (index === last ? 0 : index + 1);
    const chat = chats[next];
    if (!chat) return;
    selectChat(chat.id);
    void tick().then(() => document.getElementById('assistant-tab-' + chat.id)?.focus());
  }

  function close(chat: Chat) {
    if ((chat.draft || chat.turns.length) && !window.confirm(msg('web-ai-confirm'))) return;
    release(chat);
    chats = chats.filter(item => item.id !== chat.id);
    current = chats.at(-1)?.id ?? '';
    choosing = !current;
    targetId = '';
    notice = '';
  }

  async function send(chat: Chat) {
    if (!live(chat) || chat.controller || !chat.draft.trim()) return;
    const controller = new AbortController();
    chat.controller = controller;
    const question = chat.draft;
    chat.draft = '';
    if (chat.turns.length >= 64) chat.turns.shift();
    chat.turns.push({question, answer: '', notice: ''});
    const turn = chat.turns.at(-1)!;
    try {
      turn.notice = await ask(request, chat.binding, chat.id, question, controller.signal, answer => {
        if (live(chat) && !controller.signal.aborted) turn.answer = answer;
      }, chat.models.length > 1 ? chat.model : undefined);
      if (!turn.notice && live(chat) && !controller.signal.aborted) {
        turn.suggestion = shellDraft(turn.answer, MAX_INPUT_BYTES);
      }
    } catch (error) {
      if (disposed || !chats.includes(chat)) return;
      turn.notice = controller.signal.aborted ? 'web-ai-stopped' : errorKey(error);
      if (turn.notice === 'web-ai-unavailable') chat.expired = true;
      if (error instanceof ApiError && !chat.draft && !turn.answer) chat.draft = question;
    } finally {
      chat.controller = null;
    }
  }

  $effect(() => {
    const node = log;
    const turn = selected?.turns.at(-1);
    const answer = turn?.answer;
    if (node && turn) {
      const follow = node.scrollHeight - node.clientHeight - node.scrollTop < 48;
      if (follow || !answer) void tick().then(() => node.scrollTop = node.scrollHeight);
    }
  });
</script>

<section aria-label={msg('web-ai-title')}>
  {#if chats.length}
    <div class="bar">
      <div class="chat-tabs" role="tablist" aria-label={msg('web-ai-title')}>
        {#each chats as chat, index (chat.id)}
          <button type="button" role="tab" id={'assistant-tab-' + chat.id} aria-selected={current === chat.id && !choosing}
            tabindex={current === chat.id ? 0 : -1} aria-controls={'assistant-panel-' + chat.id}
            title={label(chat.binding)} onclick={() => selectChat(chat.id)}
            onkeydown={event => handleChatTabKey(event, index)}>
            {chat.controller ? '… ' : ''}{label(chat.binding)}
          </button>
        {/each}
      </div>
      <button aria-label={msg('web-ai-new')} title={msg('web-ai-new')} disabled={!!opening || chats.length >= 32}
        onclick={() => { choosing = true; targetId = ''; notice = ''; }}>
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12H19M12 5V19"/></svg>
      </button>
      {#if selected}
        <button aria-label={msg('web-ai-close')} title={msg('web-ai-close')} disabled={!!opening}
          onclick={() => selected && close(selected)}>
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M6 6L18 18M6 18L18 6"/></svg>
        </button>
      {/if}
    </div>
  {/if}

  {#each chats as chat (chat.id)}
    {#if choosing || selected?.id !== chat.id}
      <div id={'assistant-panel-' + chat.id} role="tabpanel" hidden aria-labelledby={'assistant-tab-' + chat.id}></div>
    {/if}
  {/each}
  {#if choosing || !selected}
    <div class="picker">
      {#if targets.length}
        <label for="ai-target">{msg('web-ai-target')}</label>
        <select id="ai-target" value={picked?.id ?? ''} disabled={!!opening}
          onchange={e => { targetId = e.currentTarget.value; notice = ''; }}>
          {#if !picked}<option disabled value="">{msg('web-ai-unavailable')}</option>{/if}
          {#each targets as target (target.id)}
            <option value={target.id}>{label(target)}</option>
          {/each}
        </select>
        <p>{msg('web-ai-privacy')}</p>
        <button class="primary" disabled={!!opening || !picked} onclick={create}>{msg('web-ai-new')}</button>
      {:else}
        <p>{msg('web-ai-empty')}</p>
      {/if}
      {#if selected}<button disabled={!!opening} onclick={() => choosing = false}>{msg('shell-cancel')}</button>{/if}
      {#if notice}<p role="alert">{msg(notice)}</p>{/if}
    </div>
  {:else}
    {@const chat = selected}
    <div class="chat-panel" id={'assistant-panel-' + chat.id} role="tabpanel" aria-labelledby={'assistant-tab-' + chat.id}>
    <div class="bar">
      {#if chat.models.length > 1}
        <label class="model-label" for="chat-model">{msg('native-ai-model')}</label>
        <select id={"chat-model-" + chat.id} name="model" class="model" title={chat.model}
          aria-label={msg('native-ai-model')}
          disabled={!live(chat) || !!chat.controller} bind:value={chat.model}>
          {#each chat.models as name}
            <option value={name}>{name}</option>
          {/each}
        </select>
      {:else}
        <div class="model" title={chat.model}>{chat.model}</div>
      {/if}
      <button class="binding" type="button" disabled={!live(chat)}
        title={msg('web-ai-jump')} aria-label={msg('web-ai-jump') + ' · ' + label(chat.binding)}
        onclick={() => { if (live(chat)) onJump(chat.binding.id); }}>
        <bdi>›_ {label(chat.binding)}</bdi>
      </button>
    </div>
    {#key chat.id}
      <div class="log" bind:this={log} role="log" aria-label={label(chat.binding)}>
        {#if !chat.turns.length}<p>{msg('web-ai-privacy')}</p>{/if}
        {#each chat.turns as turn}
          <div class="question" aria-label={msg('web-ai-you')}>{turn.question}</div>
          {#if turn.answer}<div class="answer" dir="auto">{turn.answer}</div>{/if}
          {#if turn.suggestion && live(chat)}
            <button class="suggestion" type="button" disabled={!canDraft || chat.binding.id !== activeSessionId}
              title={!canDraft || chat.binding.id !== activeSessionId ? msg('web-ai-draft-help') : undefined}
              onclick={() => {
                if (turn.suggestion && live(chat) && canDraft && chat.binding.id === activeSessionId)
                  onDraft(chat.binding.id, turn.suggestion);
              }}>{msg('web-ai-draft')}</button>
          {/if}
          {#if turn.notice}<p role="status">{msg(turn.notice)}</p>{/if}
        {/each}
        {#if chat.controller && !chat.turns.at(-1)?.answer}<p role="status">{msg('web-ai-waiting')}</p>{/if}
      </div>
      {#if !live(chat)}<p class="ended" role="status">{msg('web-ai-unavailable')}</p>{/if}
      <form onsubmit={e => { e.preventDefault(); void send(chat); }}>
        <textarea bind:this={input} id={"chat-prompt-" + chat.id} name="prompt"
          aria-label={msg('web-ai-prompt')} placeholder={msg('web-ai-prompt')} rows="2"
          disabled={!live(chat)} maxlength="8192" autocomplete="off" spellcheck="false" bind:value={chat.draft}
          onkeydown={e => {
            if (!e.isComposing && e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); void send(chat); }
          }}></textarea>
        {#if chat.controller}
          <button type="button" aria-label={msg('web-ai-stop')} title={msg('web-ai-stop')} onclick={() => chat.controller?.abort()}>
            <svg viewBox="0 0 24 24" aria-hidden="true"><rect x="6" y="6" width="12" height="12" rx="2" fill="currentColor"/></svg>
          </button>
        {:else}
          <button type="submit" class="primary" disabled={!live(chat) || !chat.draft.trim()}
            aria-label={msg('terminal-send')} title={msg('terminal-send')}>
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 20V4M5 11L12 4L19 11"/></svg>
          </button>
        {/if}
      </form>
    {/key}
    </div>
  {/if}
</section>

<style>
  section { display:flex; flex-direction:column; height:100%; min-height:0; min-width:0; overflow:auto;
    color:var(--text); font-size:.875rem; line-height:1.55; padding:10px; gap:8px; }
  .bar, form { display:flex; align-items:center; gap:4px; }
  .chat-tabs { display:flex; flex:1; min-width:0; overflow:auto; gap:4px; }
  .chat-tabs button { white-space:nowrap; flex:none; font-size:.75rem; }
  .chat-tabs button[aria-selected=true] { background:var(--accent-muted); font-weight:700; }
  select, button, textarea { font:inherit; color:inherit; border:0; border-radius:10px; }
  select, button { background:var(--surface); min-height:36px; padding:5px 9px; cursor:pointer; }
  select { min-width:0; max-width:100%; text-overflow:ellipsis; }
  button { display:grid; place-items:center; min-width:36px; }
  button:hover:not(:disabled) { background:var(--hover); }
  button.primary { background:var(--accent); color:var(--accent-on); font-weight:600; }
  button.primary:hover:not(:disabled) { background:var(--accent); filter:brightness(1.12); }
  :disabled { opacity:.56; cursor:not-allowed; }
  :focus-visible { outline:2px solid var(--accent); outline-offset:1px; }
  svg { width:17px; height:17px; stroke:currentColor; stroke-width:1.7; stroke-linecap:round; stroke-linejoin:round; fill:none; }
  .chat-panel { display:flex; flex-direction:column; gap:8px; flex:1; min-height:0; }
  .picker { display:grid; grid-template-columns:minmax(0,1fr); gap:12px; padding:10px 4px; }
  label { font-weight:600; }
  p, .model { font-size:.8rem; color:var(--subtle); margin:0; overflow-wrap:anywhere; }
  .model-label { font-size:.75rem; color:var(--subtle); }
  select.model { color:var(--text); padding-inline:.375rem; border:1px solid var(--line); }
  select.model + .binding { max-inline-size:42%; }
  .binding { color:var(--accent); min-width:0; max-inline-size:65%; display:flex; }
  .binding bdi { white-space:nowrap; overflow:clip; text-overflow:ellipsis; }
  .model { padding:0 4px; white-space:nowrap; overflow:hidden; text-overflow:ellipsis; flex:1; min-width:0; }
  .log { flex:1; min-height:48px; overflow:auto; padding:4px; overflow-wrap:anywhere; }
  .question, .answer { white-space:pre-wrap; margin-bottom:14px; }
  .question { width:fit-content; max-width:93%; margin-left:auto; background:var(--surface); padding:8px 12px; border-radius:14px; }
  .suggestion { margin-block:-.4rem .75rem; color:var(--accent); font-size:.8rem; }
  .ended, [role="alert"] { color:var(--danger); }
  form { align-items:flex-end; border-radius:16px; padding:6px; background:var(--surface); }
  form:focus-within { box-shadow:inset 0 0 0 1px var(--accent); }
  textarea { background:transparent; flex:1; min-width:0; resize:none; padding:6px; }
  textarea::placeholder { color:var(--subtle); opacity:1; }
  textarea:focus-visible { outline:none; }
  @media (pointer:coarse) { button, select { min-height:48px; } select.model { font-size:1rem; } button { min-width:44px; } textarea { font-size:16px; } }
</style>
