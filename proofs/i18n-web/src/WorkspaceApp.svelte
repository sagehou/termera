<!-- SPDX-License-Identifier: GPL-3.0-only -->

<script lang="ts">
  import type { FluentVariable } from '@fluent/bundle';
  import { catalogs, languages } from './catalog.generated.ts';
  import type { Language } from './catalog.generated.ts';
  import { resolveLanguage } from './matching';
  import { translator } from './messages';
  import {
    ApiError,
    MAX_OUTPUT_CHARS,
    SessionStreamConnection,
    WorkspaceApiClient,
    appendBoundedOutput,
    normalizeAccessToken,
    stripBidiIsolates,
    type ConnectionSummary,
    type SessionStateSnapshot,
  } from './workspace-client';

  type StreamStatus = 'connecting' | 'connected' | 'disconnected' | 'closed';
  type StatusTone = 'neutral' | 'error';
  type InputErrorKey =
    | 'terminal-input-too-long'
    | 'terminal-input-busy'
    | 'terminal-input-disconnected';

  interface StatusDescriptor {
    tone: StatusTone;
    key: string;
    args?: Record<string, FluentVariable>;
  }

  interface WorkspaceSession {
    id: string;
    connectionId: string;
    connectionName: string;
    capability: string;
    state: SessionStateSnapshot;
    streamStatus: StreamStatus;
    output: string;
    truncated: boolean;
    missedOutput: boolean;
    skippedChunks: string | null;
    draftInput: string;
    inputErrorKey: InputErrorKey | null;
    ending: boolean;
  }

  const preferenceKey = 'termera.i18n-proof.locale';
  const pseudo = new URLSearchParams(location.search).get('pseudo') === '1';
  const releaseDate = new Date('2026-12-03T00:00:00Z');
  const maxSessions = 32;
  const apiClient = new WorkspaceApiClient();
  const streamControllers = new Map<string, SessionStreamConnection>();
  const reconnectingSessions = new Set<string>();
  const pendingFocusSessions = new Set<string>();
  const inFlightRequests = new Set<AbortController>();

  let choice: string | null = $state(readPreference());
  let environment = $state([...navigator.languages]);
  let language = $derived(pseudo ? 'en' : resolveLanguage(choice, environment));
  let catalog = $derived(translator(language, pseudo));

  let notesOpen = $state(false);
  let notesTriggerEl: HTMLButtonElement | undefined = $state();
  let tokenInputEl: HTMLInputElement | undefined = $state();
  let terminalScreenEl: HTMLPreElement | undefined = $state();
  let terminalInputEl: HTMLInputElement | undefined = $state();

  let tokenInput = $state('');
  let tokenEdited = $state(false);
  let tokenInvalid = $state(false);
  let authToken: string | null = $state(null);
  let authBusy = $state(false);

  let connections: ConnectionSummary[] = $state([]);
  let connectionsBusy = $state(false);
  let openingConnectionId: string | null = $state(null);

  let sessions: WorkspaceSession[] = $state([]);
  let activeSessionId: string | null = $state(null);
  let statusDescriptor: StatusDescriptor | null = $state(null);

  let authenticated = $derived(authToken !== null);
  let activeSession = $derived(sessions.find(item => item.id === activeSessionId) ?? null);
  let primaryTerminalConnection = $derived(
    connections.find(item => item.capabilities.includes('terminal')) ?? null,
  );
  let statusMessage = $derived(
    statusDescriptor ? msg(statusDescriptor.key, statusDescriptor.args) : '',
  );
  let statusTone = $derived(statusDescriptor?.tone ?? 'neutral');

  $effect(() => {
    document.documentElement.lang = language;
  });

  $effect(() => {
    return () => {
      shutdownAll();
    };
  });

  function msg(id: string, args?: Record<string, FluentVariable>): string {
    return stripBidiIsolates(catalog.message(id, args));
  }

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
      if (statusDescriptor?.key === 'locale-save-error') {
        statusDescriptor = null;
      }
    } catch {
      event.currentTarget.value = choice ?? '';
      statusDescriptor = { tone: 'error', key: 'locale-save-error' };
    }
  }

  function trackRequest(): AbortController {
    const controller = new AbortController();
    inFlightRequests.add(controller);
    return controller;
  }

  function finishRequest(controller: AbortController): void {
    inFlightRequests.delete(controller);
  }

  function shutdownAll(): void {
    for (const controller of inFlightRequests) {
      controller.abort();
    }
    inFlightRequests.clear();
    for (const stream of streamControllers.values()) {
      stream.close();
    }
    streamControllers.clear();
    reconnectingSessions.clear();
    pendingFocusSessions.clear();
  }

  function clearWorkspace(): void {
    shutdownAll();
    authToken = null;
    connections = [];
    sessions = [];
    activeSessionId = null;
  }

  function removeSession(sessionId: string): void {
    streamControllers.get(sessionId)?.close();
    streamControllers.delete(sessionId);
    reconnectingSessions.delete(sessionId);
    pendingFocusSessions.delete(sessionId);
    sessions = sessions.filter(session => session.id !== sessionId);
    if (activeSessionId === sessionId) {
      activeSessionId = sessions.at(-1)?.id ?? null;
    }
  }

  function mapErrorDescriptor(code: string): StatusDescriptor {
    switch (code) {
      case 'unauthorized':
      case 'authentication_failed':
      case 'permission_denied':
        return { tone: 'error', key: 'error-unauthorized' };
      case 'not_found':
        return { tone: 'error', key: 'error-not-found' };
      case 'resource_exhausted':
        return { tone: 'error', key: 'error-resource-exhausted' };
      case 'conflict':
        return { tone: 'error', key: 'error-conflict' };
      case 'invalid_input':
        return { tone: 'error', key: 'error-invalid-input' };
      case 'unsupported':
        return { tone: 'error', key: 'error-unsupported' };
      case 'deadline_exceeded':
        return { tone: 'error', key: 'error-deadline-exceeded' };
      case 'unavailable':
        return { tone: 'error', key: 'error-unavailable' };
      case 'network_error':
        return { tone: 'error', key: 'error-network' };
      default:
        return { tone: 'error', key: 'error-unexpected', args: { code } };
    }
  }

  function handleApiFailure(error: unknown): void {
    if (error instanceof ApiError) {
      if (error.code === 'cancelled') return;
      if (
        error.code === 'unauthorized' ||
        error.code === 'authentication_failed' ||
        error.code === 'permission_denied'
      ) {
        clearWorkspace();
      }
      statusDescriptor = mapErrorDescriptor(error.code);
      return;
    }
    statusDescriptor = { tone: 'error', key: 'error-network' };
  }

  function handleTokenInput(): void {
    tokenEdited = true;
    if (tokenInvalid) {
      tokenInvalid = false;
    }
  }

  function handleTokenBlur(): void {
    if (tokenEdited && tokenInput.length > 0 && normalizeAccessToken(tokenInput) === null) {
      tokenInvalid = true;
    }
  }

  function focusTokenInput(): void {
    tokenInputEl?.focus();
  }

  async function handleEmptyTerminalAction(): Promise<void> {
    if (!authenticated) {
      statusDescriptor = { tone: 'neutral', key: 'connections-empty-unauthenticated' };
      tokenInputEl?.focus();
      return;
    }
    if (primaryTerminalConnection) {
      await openSession(primaryTerminalConnection);
      return;
    }
    await loadConnections();
  }

  async function submitAuth(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (authBusy) return;

    const normalized = normalizeAccessToken(tokenInput);
    if (normalized === null) {
      tokenInvalid = true;
      statusDescriptor = { tone: 'error', key: 'access-token-invalid' };
      tokenInputEl?.focus();
      return;
    }

    tokenInvalid = false;
    authBusy = true;
    const req = trackRequest();
    try {
      await apiClient.authenticate(normalized, req.signal);
      if (req.signal.aborted) return;
      if (authToken !== null && authToken !== normalized) clearWorkspace();
      authToken = normalized;
      tokenInput = '';
      tokenEdited = false;
      statusDescriptor = { tone: 'neutral', key: 'status-authenticated' };
      await loadConnections(normalized);
    } catch (error) {
      handleApiFailure(error);
      tokenInputEl?.focus();
    } finally {
      finishRequest(req);
      authBusy = false;
    }
  }

  function clearToken(): void {
    clearWorkspace();
    tokenInput = '';
    tokenEdited = false;
    tokenInvalid = false;
    statusDescriptor = { tone: 'neutral', key: 'status-token-cleared' };
    tokenInputEl?.focus();
  }

  async function loadConnections(explicitToken?: string): Promise<void> {
    const token = explicitToken ?? authToken;
    if (!token || connectionsBusy) return;

    connectionsBusy = true;
    const req = trackRequest();
    try {
      const loaded = await apiClient.listConnections(token, req.signal);
      if (!req.signal.aborted) connections = loaded;
    } catch (error) {
      handleApiFailure(error);
    } finally {
      finishRequest(req);
      connectionsBusy = false;
    }
  }

  function attachSessionStream(sessionId: string, token: string): void {
    let stream = streamControllers.get(sessionId);
    let reportedCycleError = false;

    if (!stream) {
      stream = new SessionStreamConnection(sessionId, {
        onOpen: () => {
          reportedCycleError = false;
          const target = sessions.find(item => item.id === sessionId);
          if (!target) return;
          target.streamStatus = 'connected';
          target.inputErrorKey = null;

          if (reconnectingSessions.delete(sessionId)) {
            statusDescriptor = {
              tone: 'neutral',
              key: 'status-session-reconnected',
              args: { profile: target.connectionName },
            };
          }

          if (pendingFocusSessions.delete(sessionId) && activeSessionId === sessionId) {
            queueMicrotask(() => {
              terminalInputEl?.focus();
            });
          }
        },
        onOutput: chunk => {
          const target = sessions.find(item => item.id === sessionId);
          if (!target || !chunk) return;

          const shouldStick =
            activeSessionId === sessionId && terminalScreenEl
              ? terminalScreenEl.scrollHeight -
                  terminalScreenEl.scrollTop -
                  terminalScreenEl.clientHeight <
                48
              : false;

          const updated = appendBoundedOutput(target.output, chunk, MAX_OUTPUT_CHARS);
          target.output = updated.text;
          if (updated.truncated) {
            target.truncated = true;
          }

          if (shouldStick) {
            queueMicrotask(() => {
              if (terminalScreenEl && activeSessionId === sessionId) {
                terminalScreenEl.scrollTop = terminalScreenEl.scrollHeight;
              }
            });
          }
        },
        onStateChanged: (_seq, nextState) => {
          const target = sessions.find(item => item.id === sessionId);
          if (!target) return;
          target.state = nextState;

          if (nextState.name === 'closed') {
            removeSession(sessionId);
            return;
          }

          if (nextState.name === 'failed') {
            reportedCycleError = true;
            statusDescriptor = mapErrorDescriptor(nextState.error?.code ?? 'unavailable');
          }
        },
        onStreamGap: skipped => {
          const target = sessions.find(item => item.id === sessionId);
          if (!target) return;
          target.missedOutput = true;
          target.skippedChunks = skipped;
          statusDescriptor = {
            tone: 'error',
            key: 'terminal-gap-skipped',
            args: { skipped },
          };
        },
        onControlError: code => {
          reportedCycleError = true;
          const target = sessions.find(item => item.id === sessionId);
          if (
            code === 'unauthorized' ||
            code === 'authentication_failed' ||
            code === 'permission_denied'
          ) {
            clearWorkspace();
          }
          if (target && code === 'not_found') {
            removeSession(sessionId);
          }
          statusDescriptor = mapErrorDescriptor(code);
        },
        onDisconnect: () => {
          const target = sessions.find(item => item.id === sessionId);
          if (!target) return;
          reconnectingSessions.delete(sessionId);

          if (target.ending || target.state.name === 'closed' || target.streamStatus === 'closed') {
            target.streamStatus = 'closed';
            return;
          }

          target.streamStatus = 'disconnected';
          target.missedOutput = true;
          if (!reportedCycleError) {
            statusDescriptor = {
              tone: 'error',
              key: 'status-session-disconnected',
              args: { profile: target.connectionName },
            };
          }
          reportedCycleError = false;
        },
      });
      streamControllers.set(sessionId, stream);
    }

    reportedCycleError = false;
    stream.connect(token);
  }

  async function openSession(connection: ConnectionSummary): Promise<void> {
    if (!authToken || openingConnectionId !== null) return;
    if (!connection.capabilities.includes('terminal')) return;
    if (sessions.length >= maxSessions) {
      statusDescriptor = mapErrorDescriptor('resource_exhausted');
      return;
    }

    openingConnectionId = connection.id;
    const token = authToken;
    const req = trackRequest();
    try {
      const created = await apiClient.openTerminalSession(token, connection.id, req.signal);
      if (req.signal.aborted) return;
      const entry: WorkspaceSession = {
        id: created.id,
        connectionId: created.connection_id,
        connectionName: connection.name,
        capability: created.capability,
        state: created.state,
        streamStatus: 'connecting',
        output: '',
        truncated: false,
        missedOutput: false,
        skippedChunks: null,
        draftInput: '',
        inputErrorKey: null,
        ending: false,
      };
      sessions.push(entry);
      activeSessionId = entry.id;
      pendingFocusSessions.add(entry.id);
      statusDescriptor = {
        tone: 'neutral',
        key: 'status-session-opened',
        args: { profile: connection.name },
      };
      attachSessionStream(entry.id, token);
    } catch (error) {
      handleApiFailure(error);
    } finally {
      finishRequest(req);
      openingConnectionId = null;
    }
  }

  function canReconnect(session: WorkspaceSession): boolean {
    return (
      !session.ending &&
      session.streamStatus === 'disconnected' &&
      session.state.name !== 'closed' &&
      session.state.name !== 'closing'
    );
  }

  function isSessionWritable(session: WorkspaceSession): boolean {
    return (
      !session.ending &&
      session.streamStatus === 'connected' &&
      session.state.name === 'active'
    );
  }

  function reconnectSession(sessionId: string): void {
    const target = sessions.find(item => item.id === sessionId);
    if (!target || !canReconnect(target)) return;

    if (!authToken) {
      statusDescriptor = { tone: 'error', key: 'error-unauthorized' };
      tokenInputEl?.focus();
      return;
    }

    target.missedOutput = true;
    target.streamStatus = 'connecting';
    target.inputErrorKey = null;
    reconnectingSessions.add(sessionId);
    attachSessionStream(sessionId, authToken);
  }

  async function endSession(sessionId: string): Promise<void> {
    const target = sessions.find(item => item.id === sessionId);
    if (!target || target.ending || target.state.name === 'closed') return;

    const stream = streamControllers.get(sessionId);
    stream?.close();
    streamControllers.delete(sessionId);
    reconnectingSessions.delete(sessionId);
    pendingFocusSessions.delete(sessionId);

    if (!authToken) {
      removeSession(sessionId);
      statusDescriptor = { tone: 'error', key: 'error-unauthorized' };
      tokenInputEl?.focus();
      return;
    }

    target.ending = true;
    const token = authToken;
    const req = trackRequest();
    try {
      await apiClient.deleteSession(token, sessionId, req.signal);
      if (req.signal.aborted) return;
      removeSession(sessionId);
      statusDescriptor = {
        tone: 'neutral',
        key: 'status-session-ended',
        args: { profile: target.connectionName },
      };
    } catch (error) {
      if (error instanceof ApiError && error.code === 'not_found') {
        removeSession(sessionId);
      } else {
        target.streamStatus = 'disconnected';
        target.missedOutput = true;
      }
      handleApiFailure(error);
    } finally {
      finishRequest(req);
      target.ending = false;
    }
  }

  function clearSessionInputError(sessionId: string): void {
    const target = sessions.find(item => item.id === sessionId);
    if (target && target.inputErrorKey !== null) {
      target.inputErrorKey = null;
    }
  }

  function submitTerminalInput(event: SubmitEvent): void {
    event.preventDefault();
    const current = activeSession;
    if (!current) return;

    const stream = streamControllers.get(current.id);
    if (!stream || !isSessionWritable(current)) {
      current.inputErrorKey = 'terminal-input-disconnected';
      statusDescriptor = { tone: 'error', key: 'terminal-input-disconnected' };
      terminalInputEl?.focus();
      return;
    }

    const result = stream.sendInput(current.draftInput);
    if (!result.ok) {
      const errorKey: InputErrorKey =
        result.reason === 'too_long'
          ? 'terminal-input-too-long'
          : result.reason === 'queue_busy'
            ? 'terminal-input-busy'
            : 'terminal-input-disconnected';
      current.inputErrorKey = errorKey;
      statusDescriptor = { tone: 'error', key: errorKey };
      terminalInputEl?.focus();
      return;
    }

    current.draftInput = '';
    current.inputErrorKey = null;
  }

  function formatProtocol(protocol: string): string {
    if (protocol === 'local_shell') return msg('protocol-local-shell');
    if (protocol === 'ssh') return msg('protocol-ssh');
    if (protocol === 'vnc') return msg('protocol-vnc');
    return protocol;
  }

  function formatSessionState(name: string): string {
    switch (name) {
      case 'created':
        return msg('session-state-created');
      case 'connecting':
        return msg('session-state-connecting');
      case 'active':
        return msg('session-state-active');
      case 'reconnecting':
        return msg('session-state-reconnecting');
      case 'closing':
        return msg('session-state-closing');
      case 'closed':
        return msg('session-state-closed');
      case 'failed':
        return msg('session-state-failed');
      default:
        return name;
    }
  }

  function formatStreamState(state: StreamStatus): string {
    switch (state) {
      case 'connecting':
        return msg('stream-state-connecting');
      case 'connected':
        return msg('stream-state-connected');
      case 'disconnected':
        return msg('stream-state-disconnected');
      case 'closed':
        return msg('stream-state-closed');
    }
  }

  function handleNotesKeydown(event: KeyboardEvent): void {
    if (event.key === 'Escape' && notesOpen) {
      event.stopPropagation();
      notesOpen = false;
      notesTriggerEl?.focus();
    }
  }
</script>

<svelte:window
  onlanguagechange={() => {
    environment = [...navigator.languages];
  }}
  onkeydown={handleNotesKeydown}
/>

<svelte:head>
  <title>{msg('workspace-page-title')}</title>
</svelte:head>

<a class="skip-link visually-hidden" href="#access-heading">{msg('workspace-skip-main')}</a>

<div class="shell">
  <header class="topbar">
    <div class="topbar-row">
      <h1 class="brand-title">{msg('workspace-heading')}</h1>

      <div class="topbar-controls">
        <div class="locale-control">
          <label for="workspace-language">{msg('language-label')}</label>
          <select id="workspace-language" name="language" value={choice ?? ''} onchange={changeLanguage}>
            <option value="">{msg('language-system-default')}</option>
            {#each catalogs as catalog (catalog.tag)}
              <option value={catalog.tag} lang={catalog.tag}>{catalog.label}</option>
            {/each}
          </select>
        </div>

        <button
          type="button"
          class="icon-btn"
          aria-label={msg('workspace-notes-toggle')}
          aria-expanded={notesOpen}
          aria-controls="workspace-notes"
          bind:this={notesTriggerEl}
          onclick={() => {
            notesOpen = !notesOpen;
          }}
        >
          <span aria-hidden="true">ⓘ</span>
        </button>
      </div>
    </div>

    <div id="workspace-notes" class="notes-panel" hidden={!notesOpen}>
      <ul>
        <li>{msg('workspace-note-token')}</li>
        <li>{msg('workspace-note-session')}</li>
      </ul>
    </div>
  </header>

  <p class="status-banner" data-tone={statusTone} data-empty={statusMessage === ''} role="status">
    {#if statusMessage}
      {#if statusTone === 'error'}
        <span class="status-glyph" aria-hidden="true">!</span>
      {/if}
      <span>{statusMessage}</span>
    {/if}
  </p>

  <main class="workspace-grid">
    <div class="workspace-rail">
      <div class="panel">
        <div class="panel-header">
          <h2 id="access-heading" tabindex="-1">{msg('access-heading')}</h2>
          {#if authenticated}
            <span class="badge" data-state="ok">● {msg('access-authenticated')}</span>
          {/if}
        </div>

        <form
          class="stack-form"
          aria-labelledby="access-heading"
          method="post"
          action="/api/v1/auth"
          novalidate
          onsubmit={submitAuth}
        >
          <div class="field">
            <label for="access-token">{msg('access-token-label')}</label>
            <input
              id="access-token"
              name="token"
              type="password"
              autocomplete="current-password"
              autocorrect="off"
              autocapitalize="none"
              spellcheck="false"
              enterkeyhint="go"
              required
              aria-invalid={tokenInvalid ? 'true' : undefined}
              aria-describedby={tokenInvalid ? 'access-token-error' : undefined}
              bind:value={tokenInput}
              bind:this={tokenInputEl}
              oninput={handleTokenInput}
              onblur={handleTokenBlur}
            />
            {#if tokenInvalid}
              <p id="access-token-error" class="field-error">
                <span aria-hidden="true">!</span>
                <span>{msg('access-token-invalid')}</span>
              </p>
            {/if}
          </div>

          <div class="button-row">
            <button type="submit" class="btn-primary" disabled={authBusy}>
              {msg('access-submit')}
            </button>
            {#if authenticated}
              <button type="button" class="btn-secondary" onclick={clearToken}>
                {msg('access-clear')}
              </button>
            {/if}
          </div>
        </form>
      </div>

      <div class="panel">
        <div class="panel-header">
          <h2 id="connections-heading">{msg('connections-heading')}</h2>
          {#if authenticated && connections.length > 0}
            <span class="meta-count">
              {msg('connection-count', {
                count: connections.length,
                number: catalog.number.format(connections.length),
              })}
            </span>
          {/if}
        </div>

        {#if !authenticated}
          <div class="empty-state">
            <p>{msg('connections-empty-unauthenticated')}</p>
            <button type="button" class="btn-secondary" onclick={focusTokenInput}>
              {msg('connections-focus-token')}
            </button>
          </div>
        {:else if connections.length === 0}
          <div class="empty-state">
            <p>{msg('connections-empty')}</p>
            <button
              type="button"
              class="btn-secondary"
              disabled={connectionsBusy}
              onclick={() => loadConnections()}
            >
              {msg('connections-refresh')}
            </button>
          </div>
        {:else}
          <ul class="connection-list" role="list">
            {#each connections as conn (conn.id)}
              <li class="connection-card">
                <div class="connection-meta">
                  <strong class="connection-name"><bdi>{conn.name}</bdi></strong>
                  <span class="protocol-tag">{formatProtocol(conn.protocol)}</span>
                </div>
                {#if conn.capabilities.includes('terminal')}
                  <button
                    type="button"
                    class="btn-primary"
                    disabled={openingConnectionId !== null}
                    onclick={() => openSession(conn)}
                  >
                    {msg('connection-open', { profile: conn.name })}
                  </button>
                {:else}
                  <span class="badge" data-state="muted">{msg('capability-terminal-unavailable')}</span>
                {/if}
              </li>
            {/each}
          </ul>

          <div class="panel-actions">
            <button
              type="button"
              class="btn-secondary"
              disabled={connectionsBusy}
              onclick={() => loadConnections()}
            >
              {msg('connections-refresh')}
            </button>
          </div>
        {/if}
      </div>
    </div>

    <div class="panel terminal-panel">
      <div class="panel-header">
        <h2 id="terminal-heading">{msg('terminal-heading')}</h2>
      </div>

      {#if sessions.length === 0 || !activeSession}
        <div class="empty-state terminal-empty">
          <p>{msg('terminal-empty')}</p>
          <button
            type="button"
            class="btn-primary"
            disabled={openingConnectionId !== null || connectionsBusy}
            onclick={handleEmptyTerminalAction}
          >
            {msg('terminal-open-action')}
          </button>
        </div>
      {:else}
        {#if sessions.length > 1}
          <div class="session-switcher" role="group" aria-label={msg('sessions-list-label')}>
            {#each sessions as item (item.id)}
              <button
                type="button"
                class="session-pill"
                aria-pressed={item.id === activeSession.id}
                onclick={() => {
                  activeSessionId = item.id;
                }}
              >
                <bdi>{item.connectionName}</bdi> · <code>{item.id.slice(-8)}</code>
              </button>
            {/each}
          </div>
        {/if}

        <div class="session-toolbar">
          <div class="session-identity">
            <strong class="session-title"><bdi>{activeSession.connectionName}</bdi></strong>
            <code class="session-id">{activeSession.id.slice(-8)}</code>
            <span
              class="badge"
              data-state={activeSession.state.name === 'active'
                ? 'ok'
                : activeSession.state.name === 'failed'
                  ? 'error'
                  : 'muted'}
            >
              {formatSessionState(activeSession.state.name)}
            </span>
            <span
              class="badge"
              data-state={activeSession.streamStatus === 'connected'
                ? 'ok'
                : activeSession.streamStatus === 'disconnected'
                  ? 'warn'
                  : 'muted'}
            >
              {formatStreamState(activeSession.streamStatus)}
            </span>
          </div>

          <div class="button-row">
            <button
              type="button"
              class="btn-secondary"
              disabled={!canReconnect(activeSession)}
              onclick={() => reconnectSession(activeSession.id)}
            >
              {msg('session-reconnect')}
            </button>
            <button
              type="button"
              class="btn-danger"
              disabled={activeSession.state.name === 'closed' || activeSession.ending}
              onclick={() => endSession(activeSession.id)}
            >
              {msg('session-end')}
            </button>
          </div>
        </div>

        {#if activeSession.missedOutput}
          <p class="session-notice" data-tone="warn">
            <span aria-hidden="true">!</span>
            <span>{msg('terminal-missed-output')}</span>
          </p>
        {/if}

        {#if activeSession.skippedChunks !== null}
          <p class="session-notice" data-tone="warn">
            <span aria-hidden="true">!</span>
            <span>{msg('terminal-gap-skipped', { skipped: activeSession.skippedChunks })}</span>
          </p>
        {/if}

        {#if activeSession.truncated}
          <p class="session-notice" data-tone="muted">
            <span>
              {msg('terminal-output-truncated', {
                limit: catalog.number.format(MAX_OUTPUT_CHARS),
              })}
            </span>
          </p>
        {/if}

        <pre
          class="terminal-screen"
          role="region"
          aria-label={msg('terminal-output-label', { profile: activeSession.connectionName })}
          bind:this={terminalScreenEl}
        ><code>{activeSession.output}</code></pre>

        <form
          class="terminal-form"
          aria-labelledby="terminal-heading"
          method="post"
          action="/api/v1/sessions"
          novalidate
          onsubmit={submitTerminalInput}
        >
          <div class="terminal-input-row">
            <div class="field terminal-field">
              <label for="terminal-input">{msg('terminal-input-label')}</label>
              <input
                id="terminal-input"
                name="command"
                type="text"
                autocomplete="off"
                autocorrect="off"
                autocapitalize="none"
                spellcheck="false"
                enterkeyhint="send"
                disabled={!isSessionWritable(activeSession)}
                aria-invalid={activeSession.inputErrorKey ? 'true' : undefined}
                aria-describedby={activeSession.inputErrorKey ? 'terminal-input-error' : undefined}
                bind:value={activeSession.draftInput}
                bind:this={terminalInputEl}
                oninput={() => clearSessionInputError(activeSession.id)}
              />
            </div>

            <button
              type="submit"
              class="btn-primary send-btn"
              disabled={!isSessionWritable(activeSession)}
            >
              {msg('terminal-send')}
            </button>
          </div>

          {#if activeSession.inputErrorKey}
            <p id="terminal-input-error" class="field-error">
              <span aria-hidden="true">!</span>
              <span>{msg(activeSession.inputErrorKey)}</span>
            </p>
          {/if}
        </form>
      {/if}
    </div>
  </main>

  <footer class="workspace-footer">
    <p>
      {msg('workspace-footer', { date: catalog.date.format(releaseDate) })}
      <span aria-hidden="true">·</span>
      <a class="footer-link" href="/LICENSE">{msg('workspace-license-link')}</a>
    </p>
  </footer>
</div>

<style>
  :global(:root) {
    --bg-canvas-light: #f3f5f8;
    --bg-canvas-dark: #0d1117;
    --bg-panel-light: #ffffff;
    --bg-panel-dark: #151b23;
    --bg-subtle-light: #e8edf3;
    --bg-subtle-dark: #1f2733;
    --text-primary-light: #131820;
    --text-primary-dark: #e6edf3;
    --text-muted-light: #475261;
    --text-muted-dark: #9ba7b6;
    --border-strong-light: #6a7686;
    --border-strong-dark: #697789;
    --border-panel-light: #c3ccd8;
    --border-panel-dark: #303946;
    --accent-light: #0f5cc0;
    --accent-dark: #58a6ff;
    --accent-contrast-light: #ffffff;
    --accent-contrast-dark: #08111d;
    --danger-light: #b42318;
    --danger-dark: #ff7b72;
    --danger-contrast-light: #ffffff;
    --danger-contrast-dark: #1f0705;
    --ok-text-light: #085d3a;
    --ok-text-dark: #56d364;
    --warn-text-light: #8a3800;
    --warn-text-dark: #f0b44c;
    --error-bg-light: #fef3f2;
    --error-bg-dark: #2c1214;
    --focus-ring-light: #0b57d0;
    --focus-ring-dark: #79c0ff;

    --bg-canvas: var(--bg-canvas-light);
    --bg-panel: var(--bg-panel-light);
    --bg-subtle: var(--bg-subtle-light);
    --text-primary: var(--text-primary-light);
    --text-muted: var(--text-muted-light);
    --border-strong: var(--border-strong-light);
    --border-panel: var(--border-panel-light);
    --accent: var(--accent-light);
    --accent-contrast: var(--accent-contrast-light);
    --danger: var(--danger-light);
    --danger-contrast: var(--danger-contrast-light);
    --ok-text: var(--ok-text-light);
    --warn-text: var(--warn-text-light);
    --error-bg: var(--error-bg-light);
    --focus-ring: var(--focus-ring-light);

    --terminal-scroll-track: #161b22;
    --terminal-scroll-thumb: #768390;

    color-scheme: light dark;
    accent-color: var(--accent);
  }

  @media (prefers-color-scheme: dark) {
    :global(:root) {
      --bg-canvas: var(--bg-canvas-dark);
      --bg-panel: var(--bg-panel-dark);
      --bg-subtle: var(--bg-subtle-dark);
      --text-primary: var(--text-primary-dark);
      --text-muted: var(--text-muted-dark);
      --border-strong: var(--border-strong-dark);
      --border-panel: var(--border-panel-dark);
      --accent: var(--accent-dark);
      --accent-contrast: var(--accent-contrast-dark);
      --danger: var(--danger-dark);
      --danger-contrast: var(--danger-contrast-dark);
      --ok-text: var(--ok-text-dark);
      --warn-text: var(--warn-text-dark);
      --error-bg: var(--error-bg-dark);
      --focus-ring: var(--focus-ring-dark);
    }
  }

  @supports (color: light-dark(white, black)) {
    :global(:root) {
      --bg-canvas: light-dark(var(--bg-canvas-light), var(--bg-canvas-dark));
      --bg-panel: light-dark(var(--bg-panel-light), var(--bg-panel-dark));
      --bg-subtle: light-dark(var(--bg-subtle-light), var(--bg-subtle-dark));
      --text-primary: light-dark(var(--text-primary-light), var(--text-primary-dark));
      --text-muted: light-dark(var(--text-muted-light), var(--text-muted-dark));
      --border-strong: light-dark(var(--border-strong-light), var(--border-strong-dark));
      --border-panel: light-dark(var(--border-panel-light), var(--border-panel-dark));
      --accent: light-dark(var(--accent-light), var(--accent-dark));
      --accent-contrast: light-dark(var(--accent-contrast-light), var(--accent-contrast-dark));
      --danger: light-dark(var(--danger-light), var(--danger-dark));
      --danger-contrast: light-dark(var(--danger-contrast-light), var(--danger-contrast-dark));
      --ok-text: light-dark(var(--ok-text-light), var(--ok-text-dark));
      --warn-text: light-dark(var(--warn-text-light), var(--warn-text-dark));
      --error-bg: light-dark(var(--error-bg-light), var(--error-bg-dark));
      --focus-ring: light-dark(var(--focus-ring-light), var(--focus-ring-dark));
    }
  }

  :global(*),
  :global(*::before),
  :global(*::after) {
    box-sizing: border-box;
  }

  :global(body) {
    margin: 0;
    background-color: var(--bg-canvas);
    color: var(--text-primary);
    font-family: ui-sans-serif, system-ui, -apple-system, 'Segoe UI', sans-serif;
    line-height: 1.5;
  }

  .visually-hidden:where(:not(:focus-within, :active)) {
    position: absolute !important;
    clip-path: inset(50%) !important;
    overflow: hidden !important;
    width: 1px !important;
    height: 1px !important;
    margin: -1px !important;
    padding: 0 !important;
    border: 0 !important;
    white-space: nowrap !important;
  }

  .skip-link:is(:focus-within, :active) {
    position: fixed;
    inset-block-start: 0.5rem;
    inset-inline-start: 0.5rem;
    z-index: 20;
    padding: 0.625rem 0.875rem;
    border: 2px solid var(--focus-ring);
    border-radius: 0.375rem;
    background-color: var(--bg-panel);
    color: var(--text-primary);
    font-weight: 600;
    text-decoration: none;
  }

  :where(a:any-link, button, input, select, .terminal-screen):focus-visible {
    outline: 3px solid var(--focus-ring);
    outline-offset: 2px;
  }

  .shell {
    min-block-size: 100dvh;
    max-inline-size: 84rem;
    margin-inline: auto;
    padding: 0.75rem 1rem;
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
    overflow-wrap: anywhere;
  }

  .topbar {
    background-color: var(--bg-panel);
    border: 1px solid var(--border-panel);
    border-radius: 0.5rem;
    padding: 0.625rem 0.875rem;
  }

  .topbar-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 0.75rem;
  }

  .brand-title {
    margin: 0;
    font-size: 1.1875rem;
    font-weight: 700;
    letter-spacing: -0.01em;
  }

  .topbar-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.625rem;
    min-inline-size: 0;
    max-inline-size: 100%;
  }

  .locale-control {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.5rem;
    min-inline-size: 0;
    max-inline-size: 100%;
  }

  .locale-control label {
    font-size: 0.9375rem;
    font-weight: 500;
  }

  .notes-panel {
    margin-block-start: 0.625rem;
    padding-block-start: 0.625rem;
    border-block-start: 1px solid var(--border-panel);
    color: var(--text-muted);
    font-size: 0.9375rem;
  }

  .notes-panel ul {
    margin: 0;
    padding-inline-start: 1.25rem;
    display: grid;
    gap: 0.25rem;
  }

  .status-banner {
    margin: 0;
    padding: 0.625rem 0.875rem;
    border-radius: 0.5rem;
    border: 1px solid var(--border-strong);
    background-color: var(--bg-panel);
    display: flex;
    align-items: center;
    gap: 0.5rem;
    font-size: 0.9375rem;
  }

  .status-banner[data-empty='true'] {
    display: none;
  }

  .status-banner[data-tone='error'] {
    border-color: var(--danger);
    background-color: var(--error-bg);
  }

  .status-glyph {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-inline-size: 1.25rem;
    min-block-size: 1.25rem;
    border-radius: 999px;
    background-color: var(--danger);
    color: var(--danger-contrast);
    font-weight: 700;
    font-size: 0.8125rem;
    flex-shrink: 0;
  }

  .workspace-grid {
    flex: 1;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 0.75rem;
    align-items: start;
  }

  @media (min-width: 56rem) {
    .workspace-grid {
      grid-template-columns: minmax(18rem, 22rem) minmax(0, 1fr);
      align-items: stretch;
    }
  }

  .workspace-rail {
    display: grid;
    gap: 0.75rem;
    min-inline-size: 0;
    align-content: start;
  }

  .panel {
    background-color: var(--bg-panel);
    border: 1px solid var(--border-panel);
    border-radius: 0.5rem;
    padding: 0.875rem;
    min-inline-size: 0;
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
  }

  .terminal-panel {
    min-block-size: 26rem;
  }

  .panel-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 0.5rem;
  }

  .panel-header h2 {
    margin: 0;
    font-size: 1rem;
    font-weight: 650;
  }

  .meta-count {
    font-size: 0.875rem;
    color: var(--text-muted);
  }

  .stack-form {
    display: flex;
    flex-direction: column;
    gap: 0.875rem;
  }

  .field {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 0.25rem;
    min-inline-size: 0;
  }

  .field label {
    font-size: 0.9375rem;
    font-weight: 500;
  }

  input,
  select,
  button {
    font: inherit;
    font-size: max(1rem, 1em);
    min-block-size: 2.75rem;
    border-radius: 0.375rem;
    max-inline-size: 100%;
  }

  input,
  select {
    padding: 0.5rem 0.625rem;
    border: 1px solid var(--border-strong);
    background-color: var(--bg-panel);
    color: var(--text-primary);
  }

  #terminal-input,
  #access-token {
    font-family: ui-monospace, 'SFMono-Regular', Menlo, Consolas, monospace;
  }

  input[aria-invalid='true'],
  input:user-invalid {
    border-color: var(--danger);
    border-width: 2px;
  }

  input:disabled,
  button:disabled,
  select:disabled {
    opacity: 0.58;
    cursor: not-allowed;
  }

  .field-error {
    margin: 0.125rem 0 0;
    color: var(--danger);
    font-size: 0.875rem;
    display: flex;
    align-items: baseline;
    gap: 0.375rem;
  }

  .button-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.5rem;
  }

  button {
    padding: 0.5rem 0.875rem;
    border: 1px solid var(--border-strong);
    cursor: pointer;
    font-weight: 550;
  }

  .btn-primary {
    background-color: var(--accent);
    border-color: var(--accent);
    color: var(--accent-contrast);
  }

  .btn-secondary {
    background-color: var(--bg-subtle);
    border-color: var(--border-strong);
    color: var(--text-primary);
  }

  .btn-danger {
    background-color: var(--danger);
    border-color: var(--danger);
    color: var(--danger-contrast);
  }

  .icon-btn {
    min-inline-size: 2.75rem;
    padding-inline: 0.625rem;
    background-color: var(--bg-subtle);
    color: var(--text-primary);
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }

  @media (pointer: coarse) {
    input,
    select,
    button {
      min-block-size: 3rem;
    }

    .icon-btn {
      min-inline-size: 3rem;
    }
  }

  .empty-state {
    padding: 1rem 0.75rem;
    border: 1px dashed var(--border-strong);
    border-radius: 0.375rem;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 0.625rem;
  }

  .terminal-empty {
    flex: 1;
    justify-content: center;
  }

  .empty-state p {
    margin: 0;
    color: var(--text-muted);
  }

  .connection-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 0.625rem;
  }

  .connection-card {
    padding: 0.625rem;
    border: 1px solid var(--border-panel);
    border-radius: 0.375rem;
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }

  .connection-meta {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 0.375rem;
  }

  .connection-name {
    font-weight: 600;
  }

  .protocol-tag {
    font-size: 0.8125rem;
    padding: 0.125rem 0.5rem;
    border-radius: 0.25rem;
    border: 1px solid var(--border-strong);
    color: var(--text-muted);
  }

  .panel-actions {
    display: flex;
    flex-wrap: wrap;
  }

  .session-switcher {
    display: flex;
    flex-wrap: wrap;
    gap: 0.375rem;
  }

  .session-pill {
    padding: 0.375rem 0.625rem;
    background-color: var(--bg-subtle);
    color: var(--text-primary);
    font-size: 0.875rem;
  }

  .session-pill[aria-pressed='true'] {
    background-color: var(--accent);
    border-color: var(--accent);
    color: var(--accent-contrast);
  }

  .session-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 0.625rem;
    padding-block-end: 0.5rem;
    border-block-end: 1px solid var(--border-panel);
  }

  .session-identity {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.5rem;
    min-inline-size: 0;
  }

  .session-title {
    font-weight: 600;
  }

  .session-id {
    font-family: ui-monospace, 'SFMono-Regular', Menlo, Consolas, monospace;
    font-size: 0.8125rem;
    color: var(--text-muted);
  }

  .badge {
    display: inline-flex;
    align-items: center;
    gap: 0.25rem;
    padding: 0.125rem 0.5rem;
    border-radius: 999px;
    border: 1px solid var(--border-strong);
    font-size: 0.8125rem;
    font-weight: 550;
  }

  .badge[data-state='ok'] {
    color: var(--ok-text);
    border-color: currentColor;
  }

  .badge[data-state='warn'] {
    color: var(--warn-text);
    border-color: currentColor;
  }

  .badge[data-state='error'] {
    color: var(--danger);
    border-color: currentColor;
  }

  .badge[data-state='muted'] {
    color: var(--text-muted);
  }

  .session-notice {
    margin: 0;
    padding: 0.5rem 0.625rem;
    border-radius: 0.375rem;
    border: 1px solid var(--border-strong);
    background-color: var(--bg-subtle);
    font-size: 0.875rem;
    display: flex;
    align-items: baseline;
    gap: 0.375rem;
  }

  .session-notice[data-tone='warn'] {
    color: var(--warn-text);
    border-color: currentColor;
  }

  .session-notice[data-tone='muted'] {
    color: var(--text-muted);
  }

  .terminal-screen {
    margin: 0;
    flex: 1;
    min-block-size: 16rem;
    max-block-size: 32rem;
    padding: 0.75rem;
    border-radius: 0.375rem;
    border: 1px solid var(--border-strong);
    background-color: #0e1319;
    color: #e6edf3;
    color-scheme: dark;
    accent-color: var(--accent);
    font-family: ui-monospace, 'SFMono-Regular', Menlo, Consolas, monospace;
    font-size: 0.9375rem;
    line-height: 1.45;
    overflow: auto;
    white-space: pre-wrap;
    word-break: break-word;
    scrollbar-width: thin;
    scrollbar-color: var(--terminal-scroll-thumb) var(--terminal-scroll-track);
  }

  @supports not (scrollbar-color: auto) {
    .terminal-screen::-webkit-scrollbar {
      width: 10px;
      height: 10px;
    }

    .terminal-screen::-webkit-scrollbar-thumb {
      background: var(--terminal-scroll-thumb);
    }

    .terminal-screen::-webkit-scrollbar-track {
      background: var(--terminal-scroll-track);
    }
  }

  .terminal-screen code {
    font-family: inherit;
    background: transparent;
    color: inherit;
  }

  .terminal-form {
    display: flex;
    flex-direction: column;
    gap: 0.375rem;
  }

  .terminal-input-row {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 0.5rem;
  }

  .terminal-field {
    flex: 1 1 14rem;
  }

  .send-btn {
    flex: 0 0 auto;
  }

  .workspace-footer {
    padding-block: 0.25rem;
    color: var(--text-muted);
    font-size: 0.8125rem;
  }

  .workspace-footer p {
    margin: 0;
    text-wrap: pretty;
  }

  .footer-link {
    display: inline-block;
    min-block-size: 1.5rem;
    padding-block: 0.125rem;
    max-inline-size: 100%;
    border-radius: 0.1875rem;
    color: var(--accent);
    font-weight: 550;
    text-decoration: underline;
    text-underline-offset: 0.18em;
  }

  .footer-link:hover {
    text-decoration-thickness: 2px;
  }

  @media (pointer: coarse) {
    .footer-link {
      min-block-size: 2.75rem;
      padding-block: 0.6875rem;
    }
  }

  @media (forced-colors: active) {
    .topbar,
    .panel,
    .connection-card,
    .terminal-screen,
    .status-banner,
    .session-notice,
    .badge {
      border: 1px solid CanvasText;
    }

    .btn-primary,
    .btn-secondary,
    .btn-danger,
    .icon-btn,
    .session-pill {
      border: 1px solid ButtonText;
    }
  }
</style>
