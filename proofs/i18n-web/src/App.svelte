<!-- SPDX-License-Identifier: GPL-3.0-only -->

<script lang="ts">
  import { catalogs, languages } from './catalog.generated.ts';
  import type { Language } from './catalog.generated.ts';
  import { resolveLanguage } from './matching';
  import { translator } from './messages';

  const preferenceKey = 'termera.i18n-proof.locale';
  const pseudo = new URLSearchParams(location.search).get('pseudo') === '1';
  const sampleDate = new Date('2026-12-02T00:00:00Z');
  const sampleCount = 1234;

  let saveError = $state(false);
  let choice: string | null = $state(readPreference());
  let environment = $state([...navigator.languages]);
  let language = $derived(pseudo ? 'en' : resolveLanguage(choice, environment));
  let text = $derived(translator(language, pseudo));

  $effect(() => {
    document.documentElement.lang = language;
  });

  function readPreference(): string | null {
    try {
      const stored = localStorage.getItem(preferenceKey);
      return stored !== null && languages.includes(stored as Language) ? stored : null;
    } catch {
      return null;
    }
  }

  function changeLanguage(event: Event & { currentTarget: HTMLSelectElement }) {
    const next = event.currentTarget.value;
    try {
      if (next) localStorage.setItem(preferenceKey, next);
      else localStorage.removeItem(preferenceKey);
      choice = next || null;
      saveError = false;
    } catch {
      event.currentTarget.value = choice ?? '';
      saveError = true;
    }
  }
</script>

<svelte:window onlanguagechange={() => { environment = [...navigator.languages]; }} />
<svelte:head>
  <title>{text.message('settings-title')} · Termera</title>
</svelte:head>

<main>
  <h1>{text.message('settings-title')}</h1>
  <label for="interface-language">{text.message('language-label')}</label>
  <select id="interface-language" value={choice ?? ''} onchange={changeLanguage}>
    <option value="">{text.message('language-system-default')}</option>
    {#each catalogs as catalog (catalog.tag)}
      <option value={catalog.tag} lang={catalog.tag}>{catalog.label}</option>
    {/each}
  </select>
  <p role="status">{saveError ? text.message('locale-save-error') : ''}</p>
  <p>{text.message('connection-count', { count: sampleCount, number: text.number.format(sampleCount) })}</p>
  <p>{text.message('recent-activity', { date: text.date.format(sampleDate) })}</p>
</main>

<style>
  main {
    max-inline-size: 36rem;
    margin-inline: auto;
    padding: 1rem;
    overflow-wrap: anywhere;
  }

  label {
    display: block;
    margin-block-end: 0.25rem;
  }

  select {
    font: inherit;
    min-block-size: 2.75rem;
    max-inline-size: 100%;
  }
</style>
