<!-- SPDX-License-Identifier: GPL-3.0-only -->
<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { ApiError } from './workspace-client';
  import { call, sha256, type Entry, type Profile } from './workstation';

  let { token, profile, msg, onExpired }: {
    token: string; profile: Profile; msg: (key: string, args?: Record<string,string>) => string; onExpired: () => void;
  } = $props();
  let folder = $state<string[]>([]);
  let rows = $state<Entry[]>([]);
  let busy = $state(false);
  let notice = $state('');
  let retry = $state<(() => void) | null>(null);
  let current: {controller: AbortController; ticket: string} | null = null;
  const previewLimit = 64 * 1024;
  let preview = $state<{name: string; text: string} | null>(null);
  let dialog: HTMLDialogElement;
  let invoker: HTMLButtonElement | undefined;
  let picker: HTMLInputElement;
  let disposed = false;
  const valid = (name: string) => !!name && !['.', '..'].includes(name) && !/[/\\:]/.test(name);

  function cancel() {
    if (!current) return;
    const {ticket, controller} = current;
    controller.abort();
    void call(token, 'transfers/' + ticket, AbortSignal.timeout(5000), undefined, 'DELETE').catch(() => {});
  }

  onMount(() => {
    void run('list', []);
    return () => { disposed = true; cancel(); };
  });

  function openPreview(entry: Entry, button: HTMLButtonElement) {
    if (entry.size !== null && entry.size > previewLimit) {
      retry = null;
      notice = 'files-preview-too-large';
      return;
    }
    invoker = button;
    void run('preview', [...folder, entry.name]);
  }

  function change(action: string, entry?: Entry) {
    const name = window.prompt(msg('files-entry-name'), entry?.name ?? '');
    if (name === null) return;
    if (!valid(name)) { notice = 'files-entry-invalid-name'; return; }
    const target = [...folder, name];
    void run(action, entry ? [...folder, entry.name] : target, undefined, entry ? target : undefined);
  }

  async function run(action: string, path: string[], file?: File, destination?: string[]) {
    if (busy || disposed) return;
    retry = null;
    notice = '';
    if (file && file.size > 4194304) { notice = 'web-limit'; return; }
    const ticket = crypto.randomUUID().replaceAll('-', '');
    const controller = new AbortController();
    current = {ticket, controller};
    busy = true;
    let refresh = false;
    try {
      const digest = file ? await sha256(file) : undefined;
      const metadata = JSON.stringify({action, path, destination, digest}) + '\n';
      const response = await call(token, 'files/' + profile.id + '/' + ticket, controller.signal,
        new Blob(file ? [metadata, file] : [metadata]));
      if (action === 'list') {
        const entries = await response.json();
        if (disposed || controller.signal.aborted) return;
        rows = entries;
        folder = path;
      } else if (action === 'download' || action === 'preview') {
        const data = await response.blob();
        if (action === 'preview' && data.size > previewLimit) {
          notice = 'files-preview-too-large';
          return;
        }
        if (await sha256(data) !== response.headers.get('x-content-sha256')) throw new ApiError('source_changed', 409);
        if (disposed || controller.signal.aborted) return;
        if (action === 'preview') {
          const bytes = await data.arrayBuffer();
          if (disposed || controller.signal.aborted) return;
          let text: string;
          try {
            text = new TextDecoder('utf-8', {fatal: true}).decode(bytes);
          } catch {
            notice = 'files-preview-not-text';
            return;
          }
          // Match native Files: allow tabs and line breaks, not binary controls.
          if (/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/u.test(text)) {
            notice = 'files-preview-not-text';
            return;
          }
          preview = {name: path.at(-1)!, text};
          await tick();
          if (!disposed && !controller.signal.aborted) dialog.showModal();
          return;
        }
        const link = document.createElement('a');
        link.download = path.at(-1)!;
        link.href = URL.createObjectURL(data);
        link.click();
        setTimeout(() => URL.revokeObjectURL(link.href), 1000);
        notice = 'files-copy-complete';
      } else {
        if (file && (await response.json()).digest !== digest) throw new ApiError('source_changed', 409);
        refresh = true;
      }
    } catch (error) {
      if (disposed) return;
      const code = error instanceof ApiError ? error.code : 'network_error';
      if (code === 'unauthorized') { onExpired(); return; }
      const errors: Record<string,string> = {
        conflict: 'files-destination-exists', source_changed: 'web-check', invalid_input: 'files-entry-invalid-name',
        resource_exhausted: 'error-resource-exhausted', ssh_host_key_changed: 'shell-ssh-fingerprint-changed',
        authentication_failed: 'files-remote-auth-failed', unsupported: 'files-operation-unsupported',
        deadline_exceeded: 'files-timed-out', not_found: 'files-not-found',
      };
      notice = controller.signal.aborted ? (['download','preview'].includes(action) ? 'files-copy-cancelled' : 'web-refresh') : errors[code] ?? 'error-unavailable';
      if (['upload','download','list'].includes(action)) retry = () => void run(action, path, file);
    } finally {
      busy = false;
      current = null;
    }
    if (refresh) await run('list', folder);
  }
</script>

<div class="tools">
  <button disabled={busy || !folder.length} onclick={() => run('list', folder.slice(0,-1))}>{msg('files-go-up')}</button>
  <button disabled={busy} onclick={() => run('list', folder)}>{msg('files-refresh')}</button>
  <button disabled={busy} onclick={() => change('mkdir')}>{msg('files-entry-create')}</button>
  <input hidden type="file" bind:this={picker} onchange={() => {
    const file = picker.files?.[0];
    picker.value = '';
    if (file) void run('upload', [...folder,file.name],file);
  }}/>
  <button class="upload" disabled={busy} onclick={() => picker.click()}>{msg('files-scp-upload')}</button>
  {#if busy}<progress></progress><button onclick={cancel}>{msg('files-cancel-copy')}</button>{/if}
  {#if retry}<button onclick={() => retry?.()}>{msg('files-retry-copy')}</button>{/if}
</div>
<div class="path"><bdi>{profile.name}</bdi> · ~/{folder.join('/')}</div>
<div role="status">{notice ? msg(notice) : ''}</div>
{#if !busy && !rows.length && !notice}<p>{msg('files-empty')}</p>{/if}
<ul>
  {#each rows as entry}
    {@const target = [...folder,entry.name]}
    <li>
      {#if entry.directory}
        <button class="folder" disabled={busy} onclick={() => run('list',target)}>{entry.name}/</button>
      {:else}
        <bdi>{entry.name}</bdi>
        {#if entry.regular}
          <small>{entry.size ?? '—'} B</small>
          <button disabled={busy} aria-haspopup="dialog" onclick={e => openPreview(entry, e.currentTarget)}>{msg('files-preview-action')}</button>
          <button disabled={busy} onclick={() => run('download',target)}>{msg('files-remote-download')}</button>
        {/if}
      {/if}
      <button disabled={busy} onclick={() => change('rename',entry)}>{msg('files-entry-rename')}</button>
      <button disabled={busy} onclick={() => {
        if (confirm(msg(entry.directory ? 'files-entry-delete-folder' : 'files-entry-delete-file', {name:entry.name})))
          void run(entry.directory ? 'rmdir' : 'remove',target);
      }}>{msg('files-entry-delete')}</button>
    </li>
  {/each}
</ul>

<dialog bind:this={dialog} aria-labelledby="preview-title" onclose={() => {
  preview = null;
  invoker?.focus({preventScroll: true});
  invoker = undefined;
}}>
  <header>
    <h2 id="preview-title">{msg('files-preview-action')} · <bdi>{preview?.name}</bdi></h2>
    <button onclick={() => dialog.close()}>{msg('files-preview-close')}</button>
  </header>
  {#if preview}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex (The scrollable preview must be accessible with the keyboard.) -->
    <pre tabindex="0" role="region" aria-label={msg('files-preview-content')}><code>{preview.text}</code></pre>
  {/if}
</dialog>

<style>
  dialog {
    inline-size: min(48rem, 94vw); max-block-size: 85dvh; padding: 0;
    color: var(--text); background: var(--panel); border: 1px solid var(--control-line); border-radius: .375rem;
  }
  dialog[open] { display: flex; flex-direction: column; }
  dialog::backdrop { background: #05090dbb; }
  header { display: flex; align-items: center; flex-wrap: wrap; gap: .5rem; padding: .75rem; }
  h2 { margin: 0; font-size: 1rem; flex: 1; min-inline-size: 0; overflow-wrap: anywhere; }
  pre {
    margin: 0; padding: 1rem; background: var(--canvas); overflow: auto;
    font-size: .875rem; line-height: 1.55; tab-size: 4; overscroll-behavior: contain;
    white-space: pre-wrap; overflow-wrap: anywhere; unicode-bidi: plaintext;
  }
  pre:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  @media (pointer: coarse) { button { min-block-size: 2.75rem; } }
  .tools, li { display:flex; gap:.4rem; flex-wrap:wrap; align-items:center; }
  .path, bdi, .folder { overflow-wrap:anywhere; }
  .path,small { color:var(--subtle); font-family:monospace; }
  button { font:inherit; color:inherit; border:1px solid var(--control-line); border-radius:.25rem; padding:.4rem .7rem; background:var(--panel); cursor:pointer; }
  button:disabled { opacity:.5; cursor:default; }
  .upload { background:var(--accent); color:var(--accent-on); }
  ul { list-style:none; padding:0; margin:0; }
  li { border-bottom:1px solid var(--line); padding:.4rem 0; }
  li bdi, .folder { flex:1; text-align:start; }
  .folder { color:var(--accent); background:none; border:none; }
</style>
