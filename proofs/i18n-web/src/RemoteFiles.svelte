<!-- SPDX-License-Identifier: GPL-3.0-only -->
<script lang="ts">
  import { onMount } from 'svelte';
  import type { RemoteFileState } from './remote-file-state.svelte';
  import type { Entry, Profile } from './workstation';

  let { files, profile, msg }: {
    files: RemoteFileState;
    profile: Profile;
    msg: (key: string, args?: Record<string,string>) => string;
  } = $props();
  let picker: HTMLInputElement;
  const valid = (name: string) => !!name && !['.', '..'].includes(name) && !/[/\\:]/.test(name);
  onMount(() => { files.load(); });

  function change(action: string, entry?: Entry) {
    const name = window.prompt(msg('files-entry-name'), entry?.name ?? '');
    if (name === null) return;
    if (!valid(name)) { files.notice = 'files-entry-invalid-name'; return; }
    const target = [...files.folder, name];
    void files.run(action, entry ? [...files.folder, entry.name] : target, undefined, entry ? target : undefined);
  }

</script>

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

<style>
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
