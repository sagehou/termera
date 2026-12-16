<!-- SPDX-License-Identifier: GPL-3.0-only -->
<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { PREVIEW_LIMIT, type RemoteFileState } from './remote-file-state.svelte';
  import type { Entry, Profile } from './workstation';

  let { files, profile, msg }: {
    files: RemoteFileState;
    profile: Profile;
    msg: (key: string, args?: Record<string,string>) => string;
  } = $props();
  let picker: HTMLInputElement;
  const valid = (name: string) => !!name && !['.', '..'].includes(name) && !/[/\\:]/.test(name);
  let preview = $state<{ name: string; text: string } | null>(null);
  let invoker: HTMLButtonElement | undefined;
  let closeButton = $state<HTMLButtonElement>();
  let mounted = false;
  onMount(() => {
    mounted = true;
    const owner = files;
    owner.load();
    return () => {
      mounted = false;
      // A preview belongs to this view. Normal transfers continue in their
      // authenticated workspace even after switching the dock or profile.
      if (owner.pending?.action === 'preview') owner.cancel();
    };
  });

  async function openPreview(entry: Entry, button: HTMLButtonElement) {
    if (entry.size !== null && entry.size > PREVIEW_LIMIT) {
      files.notice = 'files-preview-too-large';
      return;
    }
    const text = await files.run('preview', [...files.folder, entry.name]);
    if (!mounted || text === undefined) return;
    invoker = button;
    preview = {name: entry.name, text};
    await tick();
    // Don't steal focus if the user went back to typing in the live VT.
    if (mounted && (document.activeElement === document.body || document.activeElement === button))
      closeButton?.focus();
  }

  async function closePreview() {
    preview = null;
    await tick();
    if (mounted) invoker?.focus();
    invoker = undefined;
  }

  function handlePreviewKey(event: KeyboardEvent) {
    if (event.key === 'Escape' && !event.isComposing) {
      event.stopPropagation();
      void closePreview();
    }
  }

  function change(action: string, entry?: Entry) {
    const name = window.prompt(msg('files-entry-name'), entry?.name ?? '');
    if (name === null) return;
    if (!valid(name)) { files.notice = 'files-entry-invalid-name'; return; }
    const target = [...files.folder, name];
    void files.run(action, entry ? [...files.folder, entry.name] : target, undefined, entry ? target : undefined);
  }

</script>

{#if preview}
  <div class="preview">
    <header>
      <bdi>{preview.name}</bdi>
      <button bind:this={closeButton} onclick={closePreview} onkeydown={handlePreviewKey}>{msg('files-preview-close')}</button>
    </header>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions (Keyboard scroll and local Escape return to the file row.) -->
    <pre tabindex="0" role="region" aria-label={msg('files-preview-content')} onkeydown={handlePreviewKey}><code>{preview.text}</code></pre>
  </div>
{/if}
<div hidden={!!preview}>
<div class="tools">
  <button disabled={files.busy || !files.folder.length} onclick={() => files.run('list', files.folder.slice(0,-1))}>{msg('files-go-up')}</button>
  <button disabled={files.busy} onclick={() => files.run('list', files.folder)}>{msg('files-refresh')}</button>
  <button disabled={files.busy} onclick={() => change('mkdir')}>{msg('files-entry-create')}</button>
  <input hidden type="file" bind:this={picker} onchange={() => {
    const file = picker.files?.[0];
    picker.value = '';
    if (file) void files.run('upload', [...files.folder,file.name],file);
  }}/>
  <button class="upload" disabled={files.busy} onclick={() => picker.click()}>{msg('files-scp-upload')}</button>
  {#if files.busy}<progress></progress><button onclick={files.cancel}>{msg('files-cancel-copy')}</button>{/if}
  {#if files.retry}<button onclick={files.retryLast}>{msg('files-retry-copy')}</button>{/if}
</div>
<div class="path"><bdi>{profile.name}</bdi> · ~/{files.folder.join('/')}</div>
<div role="status">{files.notice ? msg(files.notice) : ''}</div>
{#if !files.busy && !files.rows.length && !files.notice}<p>{msg('files-empty')}</p>{/if}
<ul>
  {#each files.rows as entry}
    {@const target = [...files.folder,entry.name]}
    <li>
      {#if entry.directory}
        <button class="folder" disabled={files.busy} onclick={() => files.run('list',target)}>{entry.name}/</button>
      {:else}
        <bdi>{entry.name}</bdi>
        {#if entry.regular}
          <small>{entry.size ?? '—'} B</small>
          <button disabled={files.busy} onclick={e => openPreview(entry, e.currentTarget)}>{msg('files-preview-action')}</button>
          <button disabled={files.busy} onclick={() => files.run('download',target)}>{msg('files-remote-download')}</button>
        {/if}
      {/if}
      <button disabled={files.busy} onclick={() => change('rename',entry)}>{msg('files-entry-rename')}</button>
      <button disabled={files.busy} onclick={() => {
        if (confirm(msg(entry.directory ? 'files-entry-delete-folder' : 'files-entry-delete-file', {name:entry.name})))
          void files.run(entry.directory ? 'rmdir' : 'remove',target);
      }}>{msg('files-entry-delete')}</button>
    </li>
  {/each}
</ul>
</div>

<style>
  .preview { min-inline-size: 0; }
  .preview header { display: flex; align-items: center; flex-wrap: wrap; gap: .5rem; margin-block-end: .5rem; }
  .preview header bdi { flex: 1; min-inline-size: 5rem; font-weight: 600; }
  pre {
    margin: 0; max-block-size: 65dvh; padding: .75rem; border-radius: .65rem;
    background: var(--canvas); overflow: auto; font-size: .875rem; line-height: 1.55;
    tab-size: 4; overscroll-behavior: contain; white-space: pre-wrap;
    overflow-wrap: anywhere; unicode-bidi: plaintext;
  }
  pre:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  @media (pointer: coarse) { button { min-block-size: 2.75rem; } }
  .tools, li { display:flex; gap:.4rem; flex-wrap:wrap; align-items:center; }
  .path, bdi, .folder { overflow-wrap:anywhere; }
  .path,small { color:var(--subtle); font-family:monospace; }
  button { font:inherit; color:inherit; border:1px solid var(--control-line); border-radius:.5rem; padding:.4rem .7rem; background:var(--panel); cursor:pointer; }
  button:disabled { opacity:.5; cursor:default; }
  .upload { background:var(--accent); color:var(--accent-on); }
  ul { list-style:none; padding:0; margin:0; }
  li { border-bottom:1px solid var(--line); padding:.4rem 0; }
  li bdi, .folder { flex:1; text-align:start; }
  .folder { color:var(--accent); background:none; border:none; }
</style>
