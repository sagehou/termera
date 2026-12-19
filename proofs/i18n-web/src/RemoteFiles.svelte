<!-- SPDX-License-Identifier: GPL-3.0-only -->
<script lang="ts">
  import { copyName, pageOf } from './workspace-layout';
  import { onMount, tick } from 'svelte';
  import type { RemoteFileState } from './remote-file-state.svelte';
  import { PREVIEW_LIMIT, draftText, startDraft } from './file-draft';
  import type { Entry, Profile } from './workstation';

  let { files, profile, msg }: {
    files: RemoteFileState;
    profile: Profile;
    msg: (key: string, args?: Record<string,string>) => string;
  } = $props();
  let picker = $state<HTMLInputElement>();
  let filter = $state('');
  let descending = $state(false);
  let page = $state(0);
  const compare = new Intl.Collator(undefined, {numeric: true, sensitivity: 'base'});
  const listing = $derived.by(() => {
    const needle = filter.trim().toLowerCase();
    const visible = files.rows.filter(entry => entry.name.toLowerCase().includes(needle));
    visible.sort((a,b) => Number(b.directory) - Number(a.directory) ||
      (descending ? -1 : 1) * compare.compare(a.name, b.name));
    return pageOf(visible, page);
  });
  const conflict = $derived(files.notice === 'files-destination-exists' &&
    files.retry?.action === 'upload' && files.retry.file ? files.retry : null);
  const alternate = $derived(conflict
    ? copyName(conflict.path.at(-1)!, files.rows.map(row => row.name)) : '');

  async function navigate(folder: string[]) {
    await files.run('list', folder);
    if (!files.notice) { filter = ''; page = 0; }
  }

  function keepBoth() {
    const job = conflict;
    if (!job?.file || !alternate || files.busy) return;
    // Use the original ticket's folder and this profile. Publication is
    // still create-only if another client claims the suggested name first.
    void files.run('upload', [...job.path.slice(0,-1), alternate], job.file);
  }

  const valid = (name: string) => !!name && !['.', '..'].includes(name) && !/[/\\:]/.test(name);
  let preview = $state<{ name: string; text: string } | null>(null);
  let editor: HTMLTextAreaElement | undefined = $state();
  const bytes = $derived(files.draft ? new Blob([draftText(files.draft)]).size : 0);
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

  async function editPreview() {
    if (!preview) return;
    files.draft = startDraft([...files.folder, preview.name], preview.text);
    if (files.draft.copyOnly) files.notice = 'web-file-mixed';
    preview = null;
    await tick();
    editor?.focus();
  }

  function saveDraft(copy: boolean) {
    const draft = files.draft;
    if (!draft || files.busy) return;
    const name = draft.path.at(-1)!;
    if (copy) {
      const next = window.prompt(msg('files-preview-name'), copyName(name, files.rows.map(row => row.name)));
      if (next === null) return;
      if (!valid(next) || new Blob([next]).size > 255) { files.notice = 'files-entry-invalid-name'; return; }
      void files.save(next);
    } else if (!draft.copyOnly && window.confirm(msg('web-file-confirm', {name: profile.name + ' · ~/' + draft.path.join('/')}))) {
      void files.save();
    }
  }

  function discardDraft() {
    const draft = files.draft;
    if (!draft || files.busy) return;
    if (draft.value !== draft.initial && !window.confirm(msg('web-file-discard'))) return;
    files.draft = null;
    files.notice = '';
    void closePreview();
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

{#if files.draft}
  {@const draft = files.draft}
  <div class="preview">
    <header>
      <bdi>~/{draft.path.join('/')}</bdi>
      <small class:over={bytes > PREVIEW_LIMIT}>{bytes} / {PREVIEW_LIMIT} B</small>
    </header>
    <textarea bind:this={editor} aria-label={msg('files-preview-content')}
      autocapitalize="off" autocomplete="off" spellcheck="false" maxlength={PREVIEW_LIMIT + 1}
      disabled={files.busy} value={draft.value} oninput={e => draft.value = e.currentTarget.value}></textarea>
    <div role="status">{bytes > PREVIEW_LIMIT ? msg('files-preview-too-large') : files.notice ? msg(files.notice) : ''}</div>
    <div class="tools">
      {#if files.busy}
        <progress></progress><button onclick={files.cancel}>{msg('files-cancel-copy')}</button>
      {:else}
        {#if !draft.copyOnly}
          <button class="upload" disabled={bytes > PREVIEW_LIMIT || draft.initial === draft.value}
            onclick={() => saveDraft(false)}>{msg('files-preview-save-original')}</button>
        {/if}
        <button class:upload={draft.copyOnly} disabled={bytes > PREVIEW_LIMIT}
          onclick={() => saveDraft(true)}>{msg('files-preview-save')}</button>
        <button onclick={discardDraft}>{msg('files-preview-discard')}</button>
      {/if}
    </div>
  </div>
{:else if preview}
  <div class="preview">
    <header>
      <bdi>{preview.name}</bdi>
      <button onclick={editPreview} onkeydown={handlePreviewKey}>{msg('files-preview-edit-original')}</button>
      <button bind:this={closeButton} onclick={closePreview} onkeydown={handlePreviewKey}>{msg('files-preview-close')}</button>
    </header>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions (Keyboard scroll and local Escape return to the file row.) -->
    <pre tabindex="0" role="region" aria-label={msg('files-preview-content')} onkeydown={handlePreviewKey}><code>{preview.text}</code></pre>
  </div>
{/if}
<div hidden={!!preview || !!files.draft}>
<div class="path"><bdi>{profile.name}</bdi> · ~/{files.folder.join('/')}</div>
{#if conflict}
  <div class="conflict">
    <strong>{msg('files-destination-exists')}</strong>
    <bdi>{profile.name} · ~/{conflict.path.join('/')}</bdi>
    {#if alternate}<code>{alternate}</code>{/if}
    <div class="tools">
      <button onclick={() => { files.retry = null; files.notice = ''; }}>{msg('shell-cancel')}</button>
      {#if alternate}<button class="upload" onclick={keepBoth}>{msg('web-file-both')}</button>{/if}
    </div>
  </div>
{:else}
<div class="tools">
  <button disabled={files.busy || !files.folder.length} onclick={() => navigate(files.folder.slice(0,-1))}>{msg('files-go-up')}</button>
  <button disabled={files.busy} onclick={() => files.run('list', files.folder)}>{msg('files-refresh')}</button>
  <button disabled={files.busy} onclick={() => change('mkdir')}>{msg('files-entry-create')}</button>
  <input hidden type="file" bind:this={picker} onchange={event => {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = '';
    if (file) void files.run('upload', [...files.folder,file.name],file);
  }}/>
  <button class="upload" disabled={files.busy} onclick={() => picker?.click()}>{msg('files-scp-upload')}</button>
  {#if files.busy}<progress></progress><button onclick={files.cancel}>{msg('files-cancel-copy')}</button>{/if}
  {#if files.retry}<button onclick={files.retryLast}>{msg('files-retry-copy')}</button>{/if}
</div>
<div class="filter">
  <input type="search" aria-label={msg('web-file-filter')} placeholder={msg('web-file-filter')}
    bind:value={filter} oninput={() => page = 0}/>
  <button aria-label={msg(descending ? 'web-name-asc' : 'web-name-desc')}
    onclick={() => { descending = !descending; page = 0; }}>
    {msg('files-entry-name')} {descending ? '↓' : '↑'}
  </button>
</div>
<div role="status">{!files.draft && files.notice ? msg(files.notice) : ''}</div>
{#if !files.busy && !files.rows.length && !files.notice}<p>{msg('files-empty')}</p>{/if}
<ul>
  {#each listing.rows as entry}
    {@const target = [...files.folder,entry.name]}
    <li>
      {#if entry.directory}
        <button class="folder" disabled={files.busy} onclick={() => navigate(target)}>{entry.name}/</button>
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
{#if files.rows.length && !listing.rows.length}
  <p>{msg('web-file-none')}</p>
  <button onclick={() => { filter = ''; page = 0; }}>{msg('workspace-clear-search')}</button>
{/if}
{#if listing.count > 1}
  <div class="pages">
    <button disabled={!listing.index} aria-label={msg('web-page-prev')} onclick={() => page = listing.index - 1}>‹</button>
    <span>{listing.index + 1} / {listing.count}</span>
    <button disabled={listing.index === listing.count - 1} aria-label={msg('web-page-next')} onclick={() => page = listing.index + 1}>›</button>
  </div>
{/if}
{/if}
</div>

<style>
  .conflict { display:grid; gap:.625rem; border:1px solid var(--line); padding:.75rem; border-radius:.75rem; }
  .conflict .tools, .pages { justify-content:space-between; }
  .path { margin-block-end:.5rem; padding-block:.4rem; border-block:1px solid var(--line); }
  .filter, .pages { display:flex; gap:.5rem; align-items:center; margin-block:.5rem; }
  .filter input { flex:1; min-inline-size:0; border-radius:.5rem; border:1px solid var(--line);
    font:inherit; color:inherit; background:var(--canvas); padding:.45rem; }
  .pages button { min-inline-size:2rem; }
  :is(button, input, textarea):focus-visible { outline:2px solid var(--accent); }
  textarea {
    inline-size:100%; block-size:clamp(10rem, 45dvh, 40rem); box-sizing:border-box;
    resize:vertical; border:1px solid var(--control-line); border-radius:.625rem;
    background:var(--canvas); color:inherit; padding:.625rem; font:.875rem/1.5 monospace;
    tab-size:4; overscroll-behavior:contain;
  }
  small.over { font-weight:bold; color:var(--accent); }
  .preview .tools { margin-block-start:.5rem; }
  button:hover:not(:disabled) { border-color:var(--accent); }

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
  button { font:inherit; color:inherit; border:1px solid var(--line); border-radius:.5rem; padding:.35rem .5rem; background:var(--panel); cursor:pointer; }
  button:disabled { opacity:.5; cursor:default; }
  .upload { background:var(--accent); color:var(--accent-on); }
  ul { list-style:none; padding:0; margin:0; }
  li { border-bottom:1px solid var(--line); padding:.4rem 0; }
  li bdi, .folder { flex:1 1 55%; text-align:start; }
  li button:not(.folder) { font-size:.8rem; min-block-size:1.875rem; }
  @media (pointer: coarse) { li button:not(.folder) { min-block-size:2.75rem; } }
  .folder { color:var(--accent); background:none; border:none; }
</style>
