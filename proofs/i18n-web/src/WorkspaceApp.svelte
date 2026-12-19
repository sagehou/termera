<!-- SPDX-License-Identifier: GPL-3.0-only -->

<script lang="ts">
  import type { FluentVariable } from '@fluent/bundle';
  import { tick } from 'svelte';
  import { dockWidth, pageOf } from './workspace-layout';
  import { Viewport } from './vt';
  import { call, type Catalog, type Profile } from './workstation';
  import RemoteFiles from './RemoteFiles.svelte';
  import AssistantDock from './AssistantDock.svelte';
  import { RemoteFileState } from './remote-file-state.svelte';
  import { palettes, cursors, defaultTerminalPreferences, readTerminalPreferences, storeTerminalPreferences, type TerminalPreferences } from './terminal-preferences';
  import { catalogs, languages } from './catalog.generated.ts';
  import type { Language } from './catalog.generated.ts';
  import { resolveLanguage } from './matching';
  import { translator } from './messages';
  import {
    ApiError,
    MAX_OUTPUT_CHARS,
    SessionStreamConnection,
    WorkspaceApiClient,
    TerminalTranscript,
    normalizeAccessToken,
    stripBidiIsolates,
    type ConnectionSummary,
    type SessionSnapshot,
    type SessionStateSnapshot,
  } from './workspace-client';

  type StreamStatus = 'connecting' | 'connected' | 'disconnected' | 'closed';
  type View = 'connections' | 'workspace' | 'activity' | 'settings';
  type Dock = 'files' | 'transfers' | 'ai';
  type Theme = 'system' | 'light' | 'dark';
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
    state: SessionStateSnapshot;
    streamStatus: StreamStatus;
    output: TerminalTranscript;
    truncated: boolean;
    missedOutput: boolean;
    skippedChunks: string | null;
    draftInput: string;
    inputErrorKey: InputErrorKey | null;
    ending: boolean;
    detached: boolean;
    scrollTop: number;
    followsOutput: boolean;
  }

  const preferenceKey = 'termera.i18n-proof.locale';
  const themeKey = 'termera.web.theme';
  const pseudo = new URLSearchParams(location.search).get('pseudo') === '1';
  const releaseDate = new Date('2026-12-03T00:00:00Z');
  const maxSessions = 32;
  const apiClient = new WorkspaceApiClient();
  const streamControllers = new Map<string, SessionStreamConnection>();
  const reconnectingSessions = new Set<string>();
  const pendingFocusSessions = new Set<string>();
  const inFlightRequests = new Set<AbortController>();
  const destinations = [
    { id: 'connections', label: 'connections-heading', icon: 'M4 4H20V10H4ZM4 14H20V20H4ZM7 7H8M7 17H8M12 7H17M12 17H17' },
    { id: 'workspace', label: 'shell-workspace', icon: 'M4 4H20V20H4ZM11 4V20' },
    { id: 'activity', label: 'shell-activity', icon: 'M3 12H7L9 6L13 18L16 12H21' },
    { id: 'settings', label: 'settings-title', icon: 'M4 6H20M4 12H20M4 18H20M8 3V9M16 9V15M10 15V21' },
  ] as const;

  let choice: string | null = $state(readPreference());
  let environment = $state([...navigator.languages]);
  let language = $derived(pseudo ? 'en' : resolveLanguage(choice, environment));
  let catalog = $derived(translator(language, pseudo));

  let notesOpen = $state(false);
  let notesTriggerEl: HTMLButtonElement | undefined = $state();
  let tokenInputEl: HTMLInputElement | undefined = $state();
  let mainHeadingEl: HTMLHeadingElement | undefined = $state();
  let terminalScreenEl: HTMLPreElement | undefined = $state();
  let terminalInputEl: HTMLInputElement | undefined = $state();
  let tabListEl: HTMLDivElement | undefined = $state();
  let terminalActions: HTMLDetailsElement | undefined = $state();
  let endDialog: HTMLDialogElement;
  let endTargetId: string | null = $state(null);
  let view: View = $state('connections');
  let theme: Theme = $state(readTheme());
  let systemDark = $state(window.matchMedia('(prefers-color-scheme: dark)').matches);
  let viewportHeight: string | undefined = $state();
  let query = $state('');
  let hostQuery = $state('');
  let hostPage = $state(0);
  let panelWidth = $state(356);
  let drag: { id: number; start: number; width: number } | null = null;
  let findOpen = $state(false);
  let findInputEl: HTMLInputElement | undefined = $state();
  let findQuery = $state('');
  let matchIndex = $state(-1);
  let searched = $state(false);
  let selectedOutput: string | null = $state(null);

  let tokenInput = $state('');
  let tokenEdited = $state(false);
  let tokenInvalid = $state(false);
  let authToken: string | null = $state(null);
  let authBusy = $state(false);
  let authGeneration = $state(0);

  let connections: ConnectionSummary[] = $state([]);
  let connectionsBusy = $state(false);
  let openingConnectionId: string | null = $state(null);
  let openingRequest: AbortController | null = null;

  let sessions: WorkspaceSession[] = $state([]);
  let activeSessionId: string | null = $state(null);
  let statusDescriptor: StatusDescriptor | null = $state(null);

  let service = $state<Catalog | null>(null);
  let production = $state(false);
  let fileProfile = $state('');
  let dock: Dock | null = $state(null);
  let fileStates = $state.raw<ReadonlyMap<string, RemoteFileState>>(new Map());
  let terminalPreferences = $state(readTerminalPreferences());
  const colors = $derived(palettes[terminalPreferences.palette]);
  let selectedFileProfile = $derived(service?.profiles.find(p => p.id === fileProfile));
  let selectedFileState = $derived(selectedFileProfile && fileStates.get(selectedFileProfile.id));
  let transferStates = $derived(Array.from(fileStates, ([id, state]) => ({
    state, profile: service?.profiles.find(p => p.id === id),
  })).filter(row => row.profile && (row.state.pending?.action === 'upload' || row.state.pending?.action === 'download' ||
    row.state.retry?.action === 'upload' || row.state.retry?.action === 'download')));

  function clearFileStates(): void {
    for (const state of fileStates.values()) state.dispose();
    fileStates = new Map();
  }

  function ensureFileState(id: string): void {
    const profile = service?.profiles.find(item => item.id === id);
    if (!authToken || fileStates.has(id) || !profile) return;
    fileStates = new Map(fileStates).set(id, new RemoteFileState(authToken, profile, clearWorkspace));
  }

  function selectFileProfile(id: string): void {
    if (!service?.profiles.some(item => item.id === id)) return;
    fileProfile = id;
    if (dock === 'files') ensureFileState(id);
  }

  function openFiles(id?: string): void {
    dock = 'files';
    selectFileProfile(id ?? fileProfile);
  }

  function toggleDock(next: Dock): void {
    if (dock === next) dock = null;
    else if (next === 'files') openFiles();
    else dock = next;
  }

  function updateTerminalPreferences(next: TerminalPreferences): void {
    try {
      terminalPreferences = storeTerminalPreferences(localStorage, next);
      for (const item of terminals.values()) item.setPreferences(terminalPreferences);
    } catch {
      statusDescriptor = { tone: 'error', key: 'shell-theme-save-error' };
    }
  }

  let approved = $derived(service?.profiles.filter(p => !p.personal) ?? []);
  let editing = $state<string | null>(null);
  let source = $state('');
  let profileName = $state('');
  let saving = $state(false);
  let history = $state(false);
  let ended = $state<string[]>([]);
  const terminals = new Map<string, Viewport>();

  function viewport(id: string) {
    let terminal = terminals.get(id);
    if (!terminal) {
      terminal = new Viewport(data => {
        const target = sessions.find(item => item.id === id);
        if (!target || !isSessionWritable(target)) return;
        const sent = streamControllers.get(id)?.sendRaw(data);
        target.inputErrorKey = sent?.ok ? null : sent?.reason === 'too_long' ? 'terminal-input-too-long' : 'terminal-input-busy';
      }, (cols, rows) => {
        const target = sessions.find(item => item.id === id);
        if (target && isSessionWritable(target)) streamControllers.get(id)?.resize(cols, rows);
      });
      terminal.setPreferences(terminalPreferences);
      terminals.set(id, terminal);
    }
    return terminal;
  }

  function mountVT(node: HTMLElement, id: string) {
    return viewport(id).attach(node);
  }

  function rememberSessions() {
    if (!service) return;
    try {
      sessionStorage.setItem('termera.sessions.' + service.account, JSON.stringify({
        instance: service.instance, profiles: sessions.map(item => item.connectionId),
      }));
    } catch { /* Private browsing can disable session storage. */ }
  }

  async function refreshService(token: string, signal: AbortSignal) {
    const catalog: Catalog = await (await call(token, 'workstation', signal)).json();
    if (signal.aborted || token !== authToken) return;
    try {
      const prior = JSON.parse(sessionStorage.getItem('termera.sessions.' + catalog.account) ?? 'null');
      if (prior && prior.instance !== catalog.instance && Array.isArray(prior.profiles)) {
        ended = catalog.profiles.filter(p => prior.profiles.includes(p.id)).map(p => p.id);
      }
    } catch { /* No recovery metadata. */ }
    // Also handle restart in an open tab with session storage disabled.
    for (const item of sessions) {
      if (item.id.startsWith(catalog.instance)) continue;
      item.state = { name: 'failed', error: {code:'not_found'} };
      item.streamStatus = 'closed';
      item.draftInput = '';
      reconnectingSessions.delete(item.id);
      if (!ended.includes(item.connectionId)) ended.push(item.connectionId);
    }
    if (service && (service.account !== catalog.account || service.instance !== catalog.instance)) {
      clearFileStates();
    } else {
      const remaining = new Map(fileStates);
      for (const [id, state] of fileStates) {
        if (catalog.profiles.some(profile => state.matches(profile))) continue;
        state.dispose();
        remaining.delete(id);
      }
      if (remaining.size !== fileStates.size) fileStates = remaining;
    }
    service = catalog;
    if (catalog.role !== 'manage') editing = null;
    if (!catalog.profiles.some(p => p.id === fileProfile)) fileProfile = catalog.profiles[0]?.id ?? '';
    if (dock === 'files') ensureFileState(fileProfile);
  }

  function edit(profile?: Profile) {
    editing = profile?.id ?? '';
    profileName = profile?.name ?? '';
    source = approved.find(p => p.host === profile?.host && p.port === profile.port && p.username === profile.username)?.id ?? approved[0]?.id ?? '';
  }

  async function update(path: 'profiles' | 'access', body: object) {
    if (!authToken || saving) return;
    const req = trackRequest();
    saving = true;
    try {
      await call(authToken, path, req.signal, body);
      if (req.signal.aborted) return;
      editing = null;
      await loadConnections();
    } catch (error) {
      if (!req.signal.aborted) handleApiFailure(error);
    } finally { saving = false; finishRequest(req); }
  }

  let authenticated = $derived(authToken !== null);
  let tabs = $derived(sessions.filter(item => !item.detached));
  let activeSession = $derived(tabs.find(item => item.id === activeSessionId) ?? null);
  let endTarget = $derived(sessions.find(item => item.id === endTargetId) ?? null);
  const profileById = $derived(new Map(service?.profiles.map(p => [p.id, p])));
  const sidebar = $derived.by(() => {
    const needle = hostQuery.trim().toLocaleLowerCase(language);
    return pageOf(connections.filter(connection => {
      const profile = profileById.get(connection.id);
      if (!profile || !connection.capabilities.includes('terminal')) return false;
      return [connection.name, profile.username ?? '', profile.host, String(profile.port)]
        .some(field => field.toLocaleLowerCase(language).includes(needle));
    }), hostPage);
  });
  const liveHosts = $derived(new Set(sessions.filter(item =>
    item.state.name === 'active' && !item.ending && item.streamStatus === 'connected',
  ).map(item => item.connectionId)));

  function adjustPanel(event: KeyboardEvent) {
    if (event.isComposing) return;
    switch (event.key) {
      case 'ArrowLeft': panelWidth = dockWidth(panelWidth + 16); break;
      case 'ArrowRight': panelWidth = dockWidth(panelWidth - 16); break;
      case 'Home': panelWidth = 292; break;
      case 'End': panelWidth = 510; break;
      default: return;
    }
    event.preventDefault();
  }

  let visibleConnections = $derived(
    connections.filter(item =>
      `${item.name} ${formatProtocol(item.protocol)}`.toLocaleLowerCase(language)
        .includes(query.trim().toLocaleLowerCase(language)),
    ),
  );
  let statusMessage = $derived(
    statusDescriptor ? msg(statusDescriptor.key, statusDescriptor.args) : '',
  );
  let statusTone = $derived(statusDescriptor?.tone ?? 'neutral');

  $effect(() => {
    document.documentElement.lang = language;
  });

  $effect(() => {
    const query = window.matchMedia('(prefers-color-scheme: dark)');
    const update = () => { systemDark = query.matches; };
    query.addEventListener('change', update);
    return () => query.removeEventListener('change', update);
  });

  $effect(() => {
    document.documentElement.dataset.termeraTheme =
      theme === 'system' ? (systemDark ? 'dark' : 'light') : theme;
  });

  $effect(() => {
    const viewport = window.visualViewport;
    if (!viewport) return;
    const updateHeight = () => {
      viewportHeight = viewport.scale === 1 ? `${viewport.height}px` : undefined;
    };
    updateHeight();
    viewport.addEventListener('resize', updateHeight);
    return () => viewport.removeEventListener('resize', updateHeight);
  });

  $effect(() => {
    const status = statusDescriptor;
    if (!status || status.tone !== 'neutral') return;
    const timer = window.setTimeout(() => {
      if (statusDescriptor === status) statusDescriptor = null;
    }, 4000);
    return () => window.clearTimeout(timer);
  });

  $effect(() => {
    const screen = terminalScreenEl;
    const sessionId = activeSessionId;
    if (screen && sessionId) {
      void tick().then(() => {
        const session = activeSession;
        if (screen === terminalScreenEl && session?.id === sessionId) {
          screen.scrollTop = session.followsOutput ? screen.scrollHeight : session.scrollTop;
        }
      });
    }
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

  function readTheme(): Theme {
    try {
      const saved = localStorage.getItem(themeKey);
      if (saved === 'light' || saved === 'dark') return saved;
    } catch {
      // The system theme is available when storage is unavailable.
    }
    return 'system';
  }

  function changeTheme(event: Event & { currentTarget: HTMLSelectElement }): void {
    const next = event.currentTarget.value;
    if (next !== 'system' && next !== 'light' && next !== 'dark') return;
    try {
      if (next === 'system') localStorage.removeItem(themeKey);
      else localStorage.setItem(themeKey, next);
      theme = next;
    } catch {
      event.currentTarget.value = theme;
      statusDescriptor = { tone: 'error', key: 'shell-theme-save-error' };
    }
  }

  function resetTerminalTools(): void {
    history = false;
    findOpen = false;
    findQuery = '';
    matchIndex = -1;
    searched = false;
    selectedOutput = null;
  }

  function goTo(next: View): void {
    if (view === next) return;
    resetTerminalTools();
    view = next;
    void tick().then(() => {
      if (next === 'workspace') {
        const activeTab = tabListEl?.querySelector<HTMLButtonElement>('[aria-selected="true"]');
        const mobileBack = document.querySelector<HTMLButtonElement>('.mobile-back');
        if (activeTab?.getClientRects().length) activeTab.focus({ preventScroll: true });
        else if (mobileBack?.getClientRects().length) mobileBack.focus();
        else document.getElementById('open-connection')?.focus();
      } else {
        mainHeadingEl?.focus();
      }
    });
  }

  function activateSession(id: string, focusTab = false): void {
    const session = sessions.find(item => item.id === id);
    if (!session) return;
    if (id !== activeSessionId) resetTerminalTools();
    session.detached = false;
    activeSessionId = id;
    selectFileProfile(session.connectionId);
    goTo('workspace');

    void tick().then(() => {
      if (activeSessionId !== id || view !== 'workspace') return;
      const tab = document.getElementById(`tab-${id}`);
      if (!tab || !tabListEl) return;
      if (focusTab) tab.focus({ preventScroll: true });
      const bounds = tabListEl.getBoundingClientRect();
      const item = tab.getBoundingClientRect();
      if (item.left < bounds.left) tabListEl.scrollLeft += item.left - bounds.left;
      if (item.right > bounds.right) tabListEl.scrollLeft += item.right - bounds.right;
    });
  }

  function handleTabKey(event: KeyboardEvent, index: number): void {
    const last = tabs.length - 1;
    let next: number;
    switch (event.key) {
      case 'ArrowLeft': next = index === 0 ? last : index - 1; break;
      case 'ArrowRight': next = index === last ? 0 : index + 1; break;
      case 'Home': next = 0; break;
      case 'End': next = last; break;
      default: return;
    }
    event.preventDefault();
    const tab = tabs[next];
    if (tab) activateSession(tab.id, true);
  }

  function hasDuplicateTabName(session: WorkspaceSession): boolean {
    return tabs.some(other => other.id !== session.id && other.connectionName === session.connectionName);
  }

  function recoverTabFocus(next: string | undefined): void {
    if (next) {
      activateSession(next, true);
    } else {
      activeSessionId = null;
      resetTerminalTools();
      void tick().then(() => document.getElementById('open-connection')?.focus());
    }
  }

  function detachTab(session: WorkspaceSession): void {
    const index = tabs.indexOf(session);
    const next = tabs[index + 1] ?? tabs[index - 1];
    session.detached = true;
    pendingFocusSessions.delete(session.id);
    recoverTabFocus(next?.id);
  }

  function reattachSession(session: WorkspaceSession): void {
    activateSession(session.id);
    if (canReconnect(session)) reconnectSession(session.id);
  }

  function requestEnd(session: WorkspaceSession): void {
    closeTerminalActions();
    endTargetId = session.id;
    void tick().then(() => {
      if (endTarget?.id === session.id && !endDialog.open) endDialog.showModal();
    });
  }

  function closeTerminalActions(): void {
    if (!terminalActions?.open) return;
    terminalActions.open = false;
    terminalActions.querySelector('summary')?.focus();
  }

  function dismissOutsideMenu(event: PointerEvent): void {
    if (terminalActions?.open && event.target instanceof Node && !terminalActions.contains(event.target)) {
      terminalActions.open = false;
    }
  }

  function confirmEnd(): void {
    const id = endTargetId;
    endDialog.close();
    if (id) void endSession(id);
  }

  function rememberScroll(event: Event & { currentTarget: HTMLPreElement }): void {
    if (!activeSession) return;
    const screen = event.currentTarget;
    activeSession.scrollTop = screen.scrollTop;
    activeSession.followsOutput = selectedOutput === null &&
      screen.scrollHeight - screen.scrollTop - screen.clientHeight <= 24;
  }

  function followOutput(): void {
    if (!activeSession || !terminalScreenEl) return;
    const selection = document.getSelection();
    if (selection?.anchorNode && terminalScreenEl.contains(selection.anchorNode)) {
      selection.removeAllRanges();
    }
    selectedOutput = null;
    activeSession.followsOutput = true;
    const screen = terminalScreenEl;
    void tick().then(() => { screen.scrollTop = screen.scrollHeight; });
  }

  function holdSelection(): void {
    const selection = document.getSelection();
    if (terminalScreenEl && activeSession && selection && !selection.isCollapsed &&
        selection.anchorNode && terminalScreenEl.contains(selection.anchorNode)) {
      selectedOutput ??= activeSession.output.text();
      activeSession.followsOutput = false;
    } else {
      selectedOutput = null;
    }
  }

  function toggleFind(): void {
    closeTerminalActions();
    findOpen = !findOpen;
    if (findOpen) {
      void tick().then(() => findInputEl?.focus());
    } else {
      matchIndex = -1;
      searched = false;
      void tick().then(() => terminalActions?.querySelector('summary')?.focus());
    }
  }

  function findInOutput(event: SubmitEvent): void {
    event.preventDefault();
    if (!activeSession || !findQuery) return;
    searched = true;
    const output = selectedOutput ?? activeSession.output.text();
    const previous = matchIndex > 0 ? output.lastIndexOf(findQuery, matchIndex - 1) : -1;
    matchIndex = previous < 0 ? output.lastIndexOf(findQuery) : previous;
    if (matchIndex >= 0) {
      void tick().then(() => {
        terminalScreenEl?.querySelector('mark')?.scrollIntoView({ block: 'nearest' });
      });
    }
  }

  async function copyOutput(): Promise<void> {
    if (!activeSession) return;
    const screen = terminalScreenEl;
    const selected = terminals.get(activeSession.id)?.selection();
    const selection = document.getSelection();
    const text = selected || (selection?.anchorNode && screen?.contains(selection.anchorNode)
      ? selection.toString() || activeSession.output.text()
      : activeSession.output.text());
    closeTerminalActions();
    try {
      await navigator.clipboard.writeText(text);
      statusDescriptor = { tone: 'neutral', key: 'workspace-output-copied' };
    } catch {
      if (screen === terminalScreenEl) {
        screen?.focus();
        statusDescriptor = { tone: 'error', key: 'workspace-copy-unavailable' };
      }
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
    clearFileStates();
    for (const controller of inFlightRequests) {
      controller.abort();
    }
    inFlightRequests.clear();
    for (const stream of streamControllers.values()) {
      stream.close();
    }
    streamControllers.clear();
    for (const terminal of terminals.values()) terminal.dispose();
    terminals.clear();
    reconnectingSessions.clear();
    pendingFocusSessions.clear();
  }

  function clearWorkspace(): void {
    shutdownAll();
    authGeneration += 1;
    if (service) {
      try { sessionStorage.removeItem('termera.sessions.' + service.account); } catch { /* unavailable */ }
    }
    service = null;
    production = false;
    editing = null;
    profileName = '';
    source = '';
    ended = [];
    fileProfile = '';
    dock = null;
    authToken = null;
    connections = [];
    sessions = [];
    activeSessionId = null;
    openingConnectionId = null;
    openingRequest = null;
    view = 'connections';
    query = '';
    hostQuery = '';
    hostPage = 0;
    drag = null;
    panelWidth = 356;
    resetTerminalTools();
    if (endDialog?.open) endDialog.close();
  }

  function removeSession(sessionId: string): void {
    const index = tabs.findIndex(session => session.id === sessionId);
    const next = tabs[index + 1] ?? tabs[index - 1];
    streamControllers.get(sessionId)?.close();
    streamControllers.delete(sessionId);
    terminals.get(sessionId)?.dispose();
    terminals.delete(sessionId);
    reconnectingSessions.delete(sessionId);
    pendingFocusSessions.delete(sessionId);
    sessions = sessions.filter(session => session.id !== sessionId);
    rememberSessions();
    if (activeSessionId === sessionId) {
      if (view === 'workspace') recoverTabFocus(next?.id);
      else activeSessionId = next?.id ?? null;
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
      case 'ssh_host_unknown':
      case 'ssh_host_key_changed':
        return { tone: 'error', key: 'workspace-host-trust-error' };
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

  async function submitAuth(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (authBusy) return;

    const normalized = normalizeAccessToken(tokenInput);
    if (normalized === null) {
      tokenInvalid = true;
      statusDescriptor = null;
      tokenInputEl?.focus();
      return;
    }

    tokenInvalid = false;
    authBusy = true;
    const req = trackRequest();
    try {
      const available = await apiClient.authenticate(normalized, req.signal);
      if (req.signal.aborted) return;
      if (authToken !== null && authToken !== normalized) clearWorkspace();
      production = available;
      authToken = normalized;
      tokenInput = '';
      tokenEdited = false;
      statusDescriptor = { tone: 'neutral', key: 'status-authenticated' };
      void tick().then(() => mainHeadingEl?.focus());
      await loadConnections(normalized);
      if (authToken === normalized) await restoreSessions(normalized, req.signal);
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
    void tick().then(focusTokenInput);
  }

  async function loadConnections(explicitToken?: string): Promise<void> {
    const token = explicitToken ?? authToken;
    if (!token || connectionsBusy) return;

    connectionsBusy = true;
    const req = trackRequest();
    try {
      const loaded = await apiClient.listConnections(token, req.signal);
      if (production) await refreshService(token, req.signal);
      if (!req.signal.aborted) connections = loaded;
    } catch (error) {
      handleApiFailure(error);
    } finally {
      finishRequest(req);
      connectionsBusy = false;
    }
  }

  async function restoreSessions(token: string, signal: AbortSignal): Promise<void> {
    try {
      const attachable = await apiClient.listAttachableSessions(token, signal);
      if (signal.aborted || authToken !== token) return;
      const restored = attachable.filter(item =>
        item.capability === 'terminal' && !sessions.some(session => session.id === item.id),
      );
      for (const item of restored.slice(0, maxSessions - sessions.length)) {
        const name = connections.find(profile => profile.id === item.connection_id)?.name ?? item.connection_id;
        sessions.push(newSession(item, name, true));
      }
      if (restored.length) {
        rememberSessions();
        if (view === 'connections') goTo('activity');
      }
    } catch (error) {
      if (!(error instanceof ApiError && error.code === 'not_found')) handleApiFailure(error);
    }
  }

  function newSession(snapshot: SessionSnapshot, name: string, detached = false): WorkspaceSession {
    return {
      id: snapshot.id,
      connectionId: snapshot.connection_id,
      connectionName: name,
      state: snapshot.state,
      streamStatus: detached ? 'disconnected' : 'connecting',
      output: new TerminalTranscript(),
      truncated: false,
      missedOutput: detached,
      skippedChunks: null,
      draftInput: '',
      inputErrorKey: null,
      ending: false,
      detached,
      scrollTop: 0,
      followsOutput: true,
    };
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

          focusReadySession(target);
        },
        onOutput: chunk => {
          const target = sessions.find(item => item.id === sessionId);
          if (!target || !chunk) return;

          if (production && !viewport(sessionId).write(chunk)) {
            target.missedOutput = true;
            streamControllers.get(sessionId)?.close();
            target.streamStatus = 'disconnected';
            return;
          }
          target.output = target.output.append(chunk);
          if (target.output.trimmed) {
            target.truncated = true;
            if (sessionId === activeSessionId) matchIndex = -1;
          }

          if (terminalScreenEl && target.followsOutput && activeSessionId === sessionId && selectedOutput === null) {
            void tick().then(() => {
              if (terminalScreenEl && activeSessionId === sessionId &&
                  target.followsOutput && selectedOutput === null) {
                terminalScreenEl.scrollTop = terminalScreenEl.scrollHeight;
              }
            });
          }
        },
        onStateChanged: (_seq, nextState) => {
          const target = sessions.find(item => item.id === sessionId);
          if (!target) return;
          target.state = nextState;
          if (production && nextState.name === 'active') viewport(sessionId).report();

          if (nextState.name === 'closed') {
            removeSession(sessionId);
            return;
          }

          if (nextState.name === 'failed') {
            target.draftInput = '';
            reportedCycleError = true;
            statusDescriptor = mapErrorDescriptor(nextState.error?.code ?? 'unavailable');
          }
          focusReadySession(target);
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
          target.draftInput = '';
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

  function focusReadySession(session: WorkspaceSession): void {
    if (!isSessionWritable(session) || !pendingFocusSessions.delete(session.id)) return;
    if (window.matchMedia('(pointer: coarse)').matches) return;
    void tick().then(() => {
      if (view === 'workspace' && activeSessionId === session.id) {
        if (production) viewport(session.id).focus();
        else terminalInputEl?.focus();
      }
    });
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
    openingRequest = req;
    void tick().then(() => {
      if (openingRequest === req && (view === 'connections' || view === 'workspace')) {
        document.getElementById(`cancel-${connection.id}`)?.focus();
      }
    });
    try {
      const created = await apiClient.openTerminalSession(token, connection.id, req.signal);
      if (req.signal.aborted) return;
      const entry = newSession(created, connection.name);
      sessions.push(entry);
      ended = ended.filter(id => id !== connection.id);
      rememberSessions();
      activateSession(entry.id);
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
      if (openingRequest === req) {
        const focusWasOnCancel = document.activeElement?.id === `cancel-${connection.id}`;
        openingRequest = null;
        openingConnectionId = null;
        if (focusWasOnCancel) {
          void tick().then(() => document.getElementById(`connect-${connection.id}`)?.focus());
        }
      }
    }
  }

  function cancelOpening(): void {
    const id = openingConnectionId;
    openingRequest?.abort();
    openingRequest = null;
    openingConnectionId = null;
    void tick().then(() => { if (id) document.getElementById(`connect-${id}`)?.focus(); });
  }

  function canReconnect(session: WorkspaceSession): boolean {
    return (
      !session.ending &&
      session.streamStatus === 'disconnected' &&
      session.state.name !== 'closed' &&
      session.state.name !== 'failed' &&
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
    if (production) {
      const token = authToken;
      const req = trackRequest();
      void refreshService(token, req.signal).then(() => {
        if (!req.signal.aborted && service && sessionId.startsWith(service.instance)) attachSessionStream(sessionId, token);
      }).catch(error => {
        target.streamStatus = 'disconnected';
        if (!req.signal.aborted) handleApiFailure(error);
      }).finally(() => finishRequest(req));
    } else attachSessionStream(sessionId, authToken);
  }

  async function endSession(sessionId: string, cancelConnection = false): Promise<void> {
    const target = sessions.find(item => item.id === sessionId);
    if (!target || target.ending || target.state.name === 'closed') return;

    const stream = streamControllers.get(sessionId);
    stream?.close();
    streamControllers.delete(sessionId);
    terminals.get(sessionId)?.dispose();
    terminals.delete(sessionId);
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
        key: cancelConnection ? 'shell-ssh-connect-cancelled' : 'status-session-ended',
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

  function handleEscape(event: KeyboardEvent): void {
    if (event.key !== 'Escape' || endDialog?.open || event.isComposing) return;
    if (terminalActions?.open) {
      closeTerminalActions();
    } else if (findOpen) {
      toggleFind();
    } else if (notesOpen) {
      notesOpen = false;
      notesTriggerEl?.focus();
    }
  }
</script>

<svelte:window onlanguagechange={() => { environment = [...navigator.languages]; }} onkeydown={handleEscape} onpointerdown={dismissOutsideMenu} />
<svelte:document onselectionchange={holdSelection} />

<svelte:head>
  <title>{msg('workspace-page-title')}</title>
</svelte:head>

{#snippet languagePicker(id: string)}
  <label for={id}>{msg('language-label')}</label>
  <select {id} name="language" value={choice ?? ''} onchange={changeLanguage}>
    <option value="">{msg('language-system-default')}</option>
    {#each catalogs as entry (entry.tag)}
      <option value={entry.tag} lang={entry.tag}>{entry.label}</option>
    {/each}
  </select>
{/snippet}

{#snippet icon(path: string)}
  <svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round">
    <path d={path}></path>
  </svg>
{/snippet}

<a class="skip-link visually-hidden" href="#main-content">{msg('workspace-skip-main')}</a>

<div class="shell" style:--visible-height={viewportHeight} data-terminal={authenticated && view === 'workspace'}>
  <p class="status-banner" data-tone={statusTone} class:visually-hidden={!statusMessage} role="status">
    {statusMessage}
  </p>

  {#if !authenticated}
    <header class="access-top">
      <h1><span class="brand-mark" aria-hidden="true">T</span>{msg('workspace-heading')}</h1>
      <div class="access-tools">
        <div class="language-control">
          {@render languagePicker('workspace-language')}
        </div>
        <button type="button" class="icon-btn" aria-label={msg('workspace-notes-toggle')} aria-expanded={notesOpen} aria-controls="workspace-notes" bind:this={notesTriggerEl} onclick={() => { notesOpen = !notesOpen; }}>
          <span aria-hidden="true">ⓘ</span>
        </button>
        <div class="note" id="workspace-notes" hidden={!notesOpen}>{msg('workspace-note-token')}</div>
      </div>
    </header>

    <main id="main-content" class="access-main" tabindex="-1">
      <section class="access-panel" aria-labelledby="access-heading">
        <h2 id="access-heading">{msg('access-heading')}</h2>
        <form class="stack" method="post" action="/api/v1/auth" novalidate onsubmit={submitAuth}>
          <div class="field">
            <label for="access-token">{msg('access-token-label')}</label>
            <input id="access-token" name="token" type="password" autocomplete="current-password"
              autocorrect="off" autocapitalize="none" spellcheck="false" enterkeyhint="go"
              required aria-invalid={tokenInvalid || undefined}
              aria-describedby={tokenInvalid ? 'access-token-error' : undefined}
              bind:value={tokenInput} bind:this={tokenInputEl}
              oninput={handleTokenInput} onblur={handleTokenBlur} />
            {#if tokenInvalid}
              <p id="access-token-error" class="field-error">{msg('access-token-invalid')}</p>
            {/if}
          </div>
          <button type="submit" class="primary" disabled={authBusy} aria-busy={authBusy}>
            {msg('access-submit')}
          </button>
        </form>
      </section>
    </main>
  {:else}
    <div class="workbench" style:--panel-width={panelWidth + 'px'} data-view={view} data-dock={view === 'settings' ? null : dock}>
      <aside class="rail" class:with-hosts={service && view === 'workspace'}>
        <div class="brand"><span class="brand-mark" aria-hidden="true">T</span><span class="rail-text">{msg('workspace-heading')}</span></div>
        {#if service && view === 'workspace'}
          <section class="hosts" aria-label={msg('shell-hosts')}>
            <header>
              <h2>{msg('shell-hosts')}</h2>
              {#if service.role === 'manage' && approved.length}
                <button type="button" aria-label={msg('shell-create-connection')} title={msg('shell-create-connection')}
                  onclick={() => { goTo('connections'); edit(); }}>
                  {@render icon('M5 12H19M12 5V19')}
                </button>
              {/if}
            </header>
            <label class="host-filter">
              {@render icon('M10 4A6 6 0 1 0 10 16A6 6 0 1 0 10 4M14.5 14.5L20 20')}
              <input type="search" aria-label={msg('shell-find-hosts')} placeholder={msg('shell-find-hosts')}
                bind:value={hostQuery} oninput={() => hostPage = 0} disabled={!!openingConnectionId} />
            </label>
            <div class="host-list">
              {#each sidebar.rows as host (host.id)}
                {@const profile = profileById.get(host.id)}
                {#if profile}
                  {@const endpoint = profile.username + '@' + profile.host + ':' + profile.port}
                  {#if openingConnectionId === host.id}
                    <button id={'cancel-' + host.id} onclick={cancelOpening}>{msg('workspace-cancel-connection')}</button>
                  {:else}
                    <button type="button" class="host" id={'connect-' + host.id}
                      aria-current={activeSession?.connectionId === host.id ? 'true' : undefined}
                      aria-label={msg('shell-open-terminal') + ' · ' + host.name}
                      title={msg('shell-open-terminal') + ' · ' + endpoint}
                      disabled={openingConnectionId !== null} onclick={() => void openSession(host)}>
                      {@render icon('M3 5H21V11H3ZM3 14H21V20H3ZM6 8H7M6 17H7')}
                      <span><bdi>{host.name}</bdi><small dir="auto">{endpoint}</small></span>
                      {#if liveHosts.has(host.id)}<i title={msg('stream-state-connected')}></i>{/if}
                    </button>
                  {/if}
                {/if}
              {:else}
                <div class="empty">
                  <p>{msg(hostQuery ? 'workspace-no-matches' : 'connections-empty')}</p>
                  {#if hostQuery}
                    <button onclick={() => { hostQuery = ''; hostPage = 0; }}>{msg('workspace-clear-search')}</button>
                  {:else}
                    <button onclick={() => void loadConnections()}>{msg('connections-refresh')}</button>
                  {/if}
                </div>
              {/each}
            </div>
            {#if sidebar.count > 1}
              <header>
                <button disabled={!sidebar.index || !!openingConnectionId} aria-label={msg('web-page-prev')}
                  onclick={() => hostPage = sidebar.index - 1}>‹</button>
                <span>{sidebar.index + 1} / {sidebar.count}</span>
                <button disabled={sidebar.index === sidebar.count - 1 || !!openingConnectionId} aria-label={msg('web-page-next')}
                  onclick={() => hostPage = sidebar.index + 1}>›</button>
              </header>
            {/if}
          </section>
        {/if}
        <nav aria-label={msg('workspace-destinations')}>
          {#each destinations as destination (destination.id)}
            <button type="button" data-destination={destination.id}
              aria-label={msg(destination.label)} aria-current={view === destination.id ? 'page' : undefined}
              onclick={() => goTo(destination.id)}>
              {@render icon(destination.icon)}
              <span class="rail-text">{msg(destination.label)}</span>
            </button>
          {/each}
        </nav>
      </aside>

      <main id="main-content" class="content" data-view={view} tabindex="-1">
        {#if view === 'connections'}
          <header class="page-bar">
            <h1 tabindex="-1" bind:this={mainHeadingEl}>{msg('connections-heading')}</h1>
            {#if service?.role === 'manage' && approved.length}
              <button class="primary" onclick={() => edit()}>{msg('shell-create-connection')}</button>
            {/if}
            {#if visibleConnections.length}
              <button type="button" aria-label={msg('connections-refresh')} class="icon-btn" disabled={connectionsBusy} onclick={() => void loadConnections()}>
                {@render icon('M20 12A8 8 0 1 1 17 6M20 4V12H12')}
              </button>
            {/if}
          </header>
          <div class="page-body" aria-busy={connectionsBusy}>
            {#if editing !== null}
              <form class="editor" onsubmit={event => {
                event.preventDefault();
                void update('profiles', {action:'save', id:editing || null, source, name:profileName});
              }}>
                <label>{msg('shell-name')}<input required maxlength="128" bind:value={profileName}/></label>
                <label>{msg('web-approved')}
                  <select bind:value={source}>
                    {#each approved as p}<option value={p.id}>{p.name} · {p.username}@{p.host}:{p.port}</option>{/each}
                  </select>
                </label>
                <code>{approved.find(p => p.id === source)?.fingerprint}</code>
                <div class="record-actions">
                  <button type="submit" class="primary" disabled={saving || !profileName.trim()}>{msg('shell-save')}</button>
                  <button type="button" onclick={() => editing = null}>{msg('shell-cancel')}</button>
                </div>
              </form>
            {/if}
            {#if connections.length}
              <label class="search-field">
                {@render icon('M10 4A6 6 0 1 0 10 16A6 6 0 1 0 10 4M14.5 14.5L20 20')}
                <span class="visually-hidden">{msg('shell-search-connections')}</span>
                <input type="search" placeholder={msg('shell-search-connections')} bind:value={query} />
              </label>
            {/if}
            {#if visibleConnections.length}
              <ul class="record-list">
                {#each visibleConnections as connection (connection.id)}
                  {@const profile = service?.profiles.find(p => p.id === connection.id)}
                  <li>
                    <div class="record-name">
                      <bdi title={connection.name}>{connection.name}</bdi>
                      <span>{formatProtocol(connection.protocol)}</span>
                    </div>
                    {#if profile}
                      {#if ended.includes(profile.id)}<span>{msg('web-ended')}</span>{/if}
                      <details><summary>{profile.username}@{profile.host}:{profile.port}</summary>
                        <code>{msg('shell-ssh-fingerprint')} · {profile.fingerprint}</code>
                      </details>
                      {#if profile.personal && service?.role === 'manage'}
                        <button onclick={() => edit(profile)}>{msg('shell-edit-connection')}</button>
                        <button class="danger" disabled={saving} onclick={() => {
                          if (confirm(msg('web-delete'))) void update('profiles', {action:'delete',id:profile.id});
                        }}>{msg('shell-delete-connection')}</button>
                      {/if}
                      <button onclick={() => openFiles(profile.id)}>{msg('shell-open-files')}</button>
                    {/if}
                    {#if openingConnectionId === connection.id}
                      <div class="record-actions">
                        <span class="record-state">{msg('session-state-connecting')}</span>
                        <button id={'cancel-' + connection.id} type="button" onclick={cancelOpening}>{msg('workspace-cancel-connection')}</button>
                      </div>
                    {:else if connection.capabilities.includes('terminal')}
                      <button type="button" id={'connect-' + connection.id} class="quiet record-action" disabled={openingConnectionId !== null}
                        aria-label={msg('shell-open-terminal') + ' · ' + connection.name}
                        onclick={() => void openSession(connection)}>
                        {msg('shell-open-terminal')}
                      </button>
                    {:else}
                      <span class="record-state">{msg('capability-terminal-unavailable')}</span>
                    {/if}
                  </li>
                {/each}
              </ul>
            {:else if connectionsBusy}
              <progress class="list-busy" aria-label={msg('connections-refresh')}></progress>
            {:else}
              <div class="empty">
                <p>{msg(query.trim() ? 'workspace-no-matches' : 'connections-empty')}</p>
                {#if query.trim()}
                  <button type="button" class="primary" onclick={() => { query = ''; }}>{msg('workspace-clear-search')}</button>
                {:else}
                  <button type="button" class="primary" onclick={() => void loadConnections()}>{msg('connections-refresh')}</button>
                {/if}
              </div>
            {/if}
          </div>
        {:else if view === 'workspace'}
          <header class="workbar">
            <h1 class="visually-hidden" tabindex="-1" bind:this={mainHeadingEl}>{msg('shell-workspace')}</h1>
            <button class="icon-btn mobile-back" type="button" aria-label={msg('workspace-back-connections')} onclick={() => goTo('connections')}>
              {@render icon('M20 12H4M11 5L4 12L11 19')}
            </button>
            <div class="session-tabs" role="tablist" aria-label={msg('sessions-list-label')} bind:this={tabListEl}>
              {#each tabs as session, index (session.id)}
                <button type="button" role="tab" id={'tab-' + session.id} tabindex={activeSessionId === session.id ? 0 : -1}
                  aria-selected={activeSessionId === session.id} aria-controls={'panel-' + session.id}
                  title={session.connectionName} onclick={() => activateSession(session.id)}
                  onkeydown={event => handleTabKey(event, index)}>
                  {@render icon('M5 6L10 11L5 16M12 17H20')}
                  <bdi>{session.connectionName}</bdi>
                  {#if hasDuplicateTabName(session)}
                    <code>{session.id.slice(-8)}</code>
                  {/if}
                </button>
              {/each}
            </div>
            <div class="mobile-session">
              {#if tabs.length > 1}
                <select aria-label={msg('sessions-list-label')} value={activeSessionId ?? ''} onchange={event => activateSession(event.currentTarget.value)}>
                  {#each tabs as session (session.id)}
                    <option value={session.id}>{session.connectionName}{hasDuplicateTabName(session) ? ` · ${session.id.slice(-8)}` : ''}</option>
                  {/each}
                </select>
              {:else if activeSession}
                <bdi>{activeSession.connectionName}</bdi>
              {:else}
                {msg('shell-workspace')}
              {/if}
            </div>
            <div class="bar-actions">
              {#if activeSession}
                {@const session = activeSession}
                <button type="button" class="icon-btn new-tab" aria-label={msg('shell-open-connection')} onclick={() => goTo('connections')}>
                  {@render icon('M12 5V19M5 12H19')}
                </button>
                <details class="terminal-actions" bind:this={terminalActions}>
                  <summary class="icon-btn" aria-label={msg('workspace-session-actions')}>
                    {@render icon('M5 12H6M11.5 12H12.5M18 12H19')}
                  </summary>
                  <div class="action-menu">
                    {#if production}
                      <div class="mobile-tools">
                        <button type="button" onclick={() => { closeTerminalActions(); toggleDock('ai'); }}>{msg('web-ai-title')}</button>
                        <button type="button" onclick={() => { closeTerminalActions(); openFiles(session.connectionId); }}>{msg('files-title')}</button>
                        <button type="button" onclick={() => { closeTerminalActions(); toggleDock('transfers'); }}>{msg('web-transfer-title')}</button>
                      </div>
                      <button onclick={() => { history = !history; closeTerminalActions(); }}>{msg(history ? 'web-vt':'web-transcript')}</button>
                    {/if}
                    <button type="button" onclick={toggleFind}>{msg('shell-terminal-find')}</button>
                    <button type="button" disabled={!session.output.length} onclick={() => void copyOutput()}>{msg('workspace-copy-output')}</button>
                    <button type="button" onclick={() => { closeTerminalActions(); detachTab(session); }}>{msg('shell-close-tab')}</button>
                    <button type="button" class="danger" onclick={() => requestEnd(session)} disabled={session.ending}>{msg('session-end')}</button>
                  </div>
                </details>
              {/if}
            </div>
          </header>
          {#each tabs as session (session.id)}
            {#if session.id !== activeSessionId}
              <div id={'panel-' + session.id} role="tabpanel" aria-labelledby={'tab-' + session.id} hidden></div>
            {/if}
          {/each}
          {#if activeSession}
            {@const session = activeSession}
            {#key session.id}
              <div id={'panel-' + session.id} class="terminal-pane" role="tabpanel" aria-labelledby={'tab-' + session.id}>
                {#if findOpen}
                  <form class="find-bar" onsubmit={findInOutput}>
                    <label class="visually-hidden" for="find-text">{msg('shell-terminal-find')}</label>
                    <input id="find-text" type="search" placeholder={msg('shell-terminal-find')} bind:this={findInputEl}
                      bind:value={findQuery} oninput={() => { matchIndex = -1; searched = false; }} />
                    <button type="submit">{msg('shell-terminal-find')}</button>
                    <button type="button" class="icon-btn" aria-label={msg('shell-cancel')} onclick={toggleFind}>
                      {@render icon('M6 6L18 18M18 6L6 18')}
                    </button>
                    {#if searched && matchIndex < 0}<span aria-live="polite">{msg('shell-terminal-no-matches')}</span>{/if}
                  </form>
                {/if}
                <div class="terminal-viewport">
                  {#if production && !history && !findOpen}
                    <div class="live-vt" style:background={colors.background} role="region" aria-label={msg('terminal-output-label', {profile:session.connectionName})} use:mountVT={session.id}></div>
                  {:else}
                  {@const output = selectedOutput ?? session.output.text()}
                  <!-- svelte-ignore a11y_no_noninteractive_tabindex (Scrollable terminal output supports keyboard scrolling and selection.) -->
                  <pre class="terminal-screen" role="region" aria-label={msg('terminal-output-label', { profile: session.connectionName })}
                    tabindex="0" bind:this={terminalScreenEl} onscroll={rememberScroll}><code>{#if matchIndex >= 0}{output.slice(0, matchIndex)}<mark>{output.slice(matchIndex, matchIndex + findQuery.length)}</mark>{output.slice(matchIndex + findQuery.length)}{:else}{output}{/if}</code></pre>
                  {#if !session.followsOutput || selectedOutput !== null}
                    <button type="button" class="jump-latest" onclick={followOutput}>{msg('workspace-output-latest')}</button>
                  {/if}
                  {/if}
                </div>
                {#if session.inputErrorKey}
                  <p class="field-error terminal-error" id="terminal-input-error">{msg(session.inputErrorKey)}</p>
                {/if}
                <form class="terminal-form" autocomplete="off" method="post" action="/api/v1/sessions" novalidate onsubmit={submitTerminalInput}>
                  <label class="visually-hidden" for="terminal-input">{msg('terminal-input-label')}</label>
                  <input id="terminal-input" name="command" type="text" placeholder={msg('terminal-input-label')}
                    autocorrect="off" autocapitalize="none" spellcheck="false" enterkeyhint="send"
                    disabled={!isSessionWritable(session)} aria-invalid={session.inputErrorKey !== null || undefined}
                    aria-describedby={session.inputErrorKey ? 'terminal-input-error' : undefined}
                    bind:value={session.draftInput} bind:this={terminalInputEl}
                    oninput={() => clearSessionInputError(session.id)} />
                  <button type="submit" class="primary" disabled={!isSessionWritable(session)}>{msg('terminal-send')}</button>
                </form>
                <div class="terminal-status" class:connected={isSessionWritable(session)}>
                  <span class="terminal-state"><bdi>{session.connectionName}</bdi> · {formatSessionState(session.state.name)}</span>
                  {#if canReconnect(session)}
                    <button type="button" onclick={() => reconnectSession(session.id)}>{msg('session-reconnect')}</button>
                  {:else if session.state.name === 'created' || session.state.name === 'connecting' || session.state.name === 'reconnecting'}
                    <button type="button" disabled={session.ending} onclick={() => void endSession(session.id, true)}>{msg('workspace-cancel-connection')}</button>
                  {:else if session.state.name === 'failed'}
                    {@const connection = connections.find(item => item.id === session.connectionId)}
                    {#if connection}
                      <button type="button" disabled={openingConnectionId !== null} onclick={() => void openSession(connection)}>{msg('workspace-reopen-host')}</button>
                    {/if}
                  {:else if session.streamStatus === 'connecting'}
                    <span>{formatStreamState(session.streamStatus)}</span>
                  {/if}
                </div>
                {#if session.missedOutput}
                  <p class="terminal-notice">
                    {msg('terminal-missed-output')}
                    {#if session.skippedChunks !== null}{msg('terminal-gap-skipped', { skipped: session.skippedChunks })}{/if}
                  </p>
                {/if}
                {#if session.truncated}
                  <p class="terminal-notice">{msg('terminal-output-truncated', { limit: catalog.number.format(MAX_OUTPUT_CHARS) })}</p>
                {/if}
              </div>
            {/key}
          {:else}
            <div class="empty workspace-empty">
              <p>{msg('terminal-empty')}</p>
              <button id="open-connection" type="button" class="primary" onclick={() => goTo('connections')}>{msg('shell-open-connection')}</button>
            </div>
          {/if}
        {:else if view === 'activity'}
          <header class="page-bar"><h1 tabindex="-1" bind:this={mainHeadingEl}>{msg('shell-activity')}</h1></header>
          <div class="page-body">
            {#if sessions.length}
              <ul class="record-list">
                {#each sessions as session (session.id)}
                  <li>
                    <div class="record-name">
                      <bdi title={session.connectionName}>{session.connectionName}</bdi>
                      <span>{formatSessionState(session.state.name)} · {session.id.slice(-8)}</span>
                    </div>
                    <div class="record-actions">
                      <button type="button" class="quiet" onclick={() => reattachSession(session)}>
                        {msg(session.detached ? 'shell-reattach' : 'shell-workspace')}
                      </button>
                      <button type="button" class="danger" disabled={session.ending} onclick={() => requestEnd(session)}>{msg('session-end')}</button>
                    </div>
                  </li>
                {/each}
              </ul>
            {:else}
              <div class="empty">
                <p>{msg('shell-no-activity')}</p>
                <button type="button" class="primary" onclick={() => goTo('connections')}>{msg('shell-open-connection')}</button>
              </div>
            {/if}
          </div>
        {:else}
          <header class="page-bar"><h1 tabindex="-1" bind:this={mainHeadingEl}>{msg('settings-title')}</h1></header>
          <div class="page-body settings">
            {#if service?.users.length}
              <h2>{msg('web-users')}</h2>
              {#each service.users as user}
                <label class="setting-row"><code>{user.user}</code>
                  <select disabled={saving} value={user.role} onchange={e => {
                    const role = e.currentTarget.value;
                    e.currentTarget.value = user.role;
                    void update('access',{user:user.user,role});
                  }}>
                    {#each ['manage','use','disabled'] as role}<option value={role}>{msg('web-'+role)}</option>{/each}
                  </select>
                </label>
              {/each}
            {/if}
            <h2>{msg('web-settings-appearance')}</h2>
            <div class="setting-row">
              {@render languagePicker('workspace-language')}
            </div>
            <div class="setting-row">
              <label for="workspace-theme">{msg('shell-theme')}</label>
              <select id="workspace-theme" value={theme} onchange={changeTheme}>
                <option value="system">{msg('shell-theme-system')}</option>
                <option value="light">{msg('shell-theme-light')}</option>
                <option value="dark">{msg('shell-theme-dark')}</option>
              </select>
            </div>
            <h2>{msg('web-settings-terminal')}</h2>
            <div class="type-sample" aria-hidden="true" style:color={colors.foreground}
              style:background={colors.background} style:font-size={terminalPreferences.fontSize + 'px'}>
              <span style:color={colors.cursor}>$</span> Termera 0123456789<i data-style={terminalPreferences.cursorStyle} style:background={colors.cursor}></i>
            </div>
            <label class="setting-row">{msg('web-terminal-palette')}
              <select value={terminalPreferences.palette} onchange={event =>
                updateTerminalPreferences({...terminalPreferences, palette:event.currentTarget.value as TerminalPreferences['palette']})}>
                {#each Object.keys(palettes) as name}<option value={name}>{msg('web-palette-' + name)}</option>{/each}
              </select>
            </label>
            <label class="setting-row">{msg('web-terminal-font')}
              <select value={terminalPreferences.fontSize} onchange={event =>
                updateTerminalPreferences({...terminalPreferences, fontSize:Number(event.currentTarget.value)})}>
                {#each [11,12,13,14,15,16,17,18,19,20,21,22] as size}<option value={size}>{size} px</option>{/each}
              </select>
            </label>
            <label class="setting-row">{msg('web-terminal-scrollback')}
              <select value={terminalPreferences.scrollback} onchange={event =>
                updateTerminalPreferences({...terminalPreferences, scrollback:Number(event.currentTarget.value)})}>
                {#each [300,750,1500] as lines}<option value={lines}>{lines}</option>{/each}
              </select>
            </label>
            <label class="setting-row">{msg('web-terminal-cursor-style')}
              <select value={terminalPreferences.cursorStyle} onchange={event =>
                updateTerminalPreferences({...terminalPreferences, cursorStyle:event.currentTarget.value as TerminalPreferences['cursorStyle']})}>
                {#each cursors as name}<option value={name}>{msg('web-cursor-' + name)}</option>{/each}
              </select>
            </label>
            <label class="setting-row">{msg('web-terminal-cursor-blink')}
              <input type="checkbox" checked={terminalPreferences.cursorBlink} onchange={event =>
                updateTerminalPreferences({...terminalPreferences, cursorBlink:event.currentTarget.checked})} />
            </label>
            <div class="setting-row">
              <button type="button" onclick={() => updateTerminalPreferences(defaultTerminalPreferences())}>{msg('web-terminal-reset')}</button>
            </div>
            <h2>{msg('files-title')}</h2>
            <p>{msg('web-settings-files-note')}</p>
            <h2>{msg('web-settings-session')}</h2>
            <div class="setting-row">
              <button type="button" onclick={clearToken}>{msg('access-clear')}</button>
            </div>
          </div>
        {/if}
      </main>
      {#if service && dock && view !== 'settings'}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions (Focusable splitters handle arrows, Home and End.) -->
        <div class="splitter" role="separator" tabindex="0" aria-orientation="vertical"
          aria-label={msg('web-dock-width')} aria-valuemin="292" aria-valuemax="510" aria-valuenow={panelWidth}
          aria-controls={dock === 'ai' ? 'workspace-ai-dock' : 'workspace-dock'}
          onkeydown={adjustPanel} ondblclick={() => panelWidth = 356}
          onpointerdown={event => {
            if (event.button !== 0 || !event.isPrimary) return;
            event.currentTarget.setPointerCapture(event.pointerId);
            drag = {id:event.pointerId, start:event.clientX, width:panelWidth};
          }}
          onpointermove={event => {
            if (drag?.id === event.pointerId && event.currentTarget.hasPointerCapture(event.pointerId))
              panelWidth = dockWidth(drag.width + drag.start - event.clientX);
          }}
          onlostpointercapture={() => drag = null}></div>
      {/if}
      {#if authToken && service}
        {#key JSON.stringify([service.account, service.instance, authGeneration])}
          <aside id="workspace-ai-dock" class="right-dock ai-dock" aria-label={msg('web-ai-title')} hidden={dock !== 'ai' || view === 'settings'}>
            <header class="dock-header">
              <h2>{msg('web-ai-title')}</h2>
              <button type="button" class="icon-btn" aria-label={msg('web-dock-close')} onclick={() => { dock = null; }}>
                {@render icon('M6 6L18 18M18 6L6 18')}
              </button>
            </header>
            <AssistantDock token={authToken} account={service.account} instance={service.instance}
              targets={sessions.filter(session => !session.ending && session.state.name === 'active' &&
                service?.profiles.some(profile => profile.id === session.connectionId)).map(session => ({
                  id: session.id, name: session.connectionName,
                }))}
              {activeSessionId} {msg} onExpired={clearWorkspace}
              canDraft={view === 'workspace' && !!activeSession && isSessionWritable(activeSession) && !activeSession.draftInput}
              onDraft={(id, line) => {
                const session = activeSession;
                if (view !== 'workspace' || !session || session.id !== id || session.draftInput || !isSessionWritable(session)) return;
                session.draftInput = line;
                session.inputErrorKey = null;
                if (window.matchMedia('(max-width: 42rem), (pointer: coarse) and (max-width: 45rem)').matches) dock = null;
              }}
              onJump={id => {
                if (sessions.some(s => s.id === id && s.state.name === 'active' && !s.ending)) {
                  activateSession(id, true);
                  if (window.matchMedia('(max-width: 42rem), (pointer: coarse) and (max-width: 45rem)').matches) dock = null;
                }
              }} />
          </aside>
        {/key}
      {/if}
      {#if service && view !== 'settings'}
        {#if dock === 'files' || dock === 'transfers'}
          <aside id="workspace-dock" class="right-dock" aria-label={msg(dock === 'files' ? 'files-title' : 'web-transfer-title')}>
            <header class="dock-header">
              <h2>{msg(dock === 'files' ? 'files-title' : 'web-transfer-title')}</h2>
              <button type="button" class="icon-btn" aria-label={msg('web-dock-close')} onclick={() => { dock = null; }}>
                {@render icon('M6 6L18 18M18 6L6 18')}
              </button>
            </header>
            {#if dock === 'files'}
              {#if selectedFileProfile && selectedFileState}
                <div class="dock-body">
                  <select aria-label={msg('files-remote-choose')} value={fileProfile} onchange={e => selectFileProfile(e.currentTarget.value)}>
                    {#each service.profiles as p}<option value={p.id}>{p.name}</option>{/each}
                  </select>
                  {#key selectedFileState}<RemoteFiles files={selectedFileState} profile={selectedFileProfile} {msg}/>{/key}
                </div>
              {:else}
                <p class="dock-body">{msg('connections-empty')}</p>
              {/if}
            {:else}
              <div class="dock-body">
                {#if transferStates.length}
                  <ul class="record-list">
                    {#each transferStates as {state,profile} (state.profileId)}
                      {@const job = state.pending ?? state.retry}
                      <li>
                        <div class="record-name">
                          <bdi>{profile?.name}</bdi>
                          <code>{job?.path.join('/')}</code>
                        </div>
                        {#if state.pending}
                          <progress aria-label={msg('web-transfer-title')}></progress>
                          <button type="button" onclick={state.cancel}>{msg('files-cancel-copy')}</button>
                        {:else}
                          {#if state.notice}<p>{msg(state.notice)}</p>{/if}
                          <button type="button" onclick={state.retryLast}>{msg('files-retry-copy')}</button>
                        {/if}
                      </li>
                    {/each}
                  </ul>
                {:else}
                  <div class="empty">
                    <p>{msg('web-transfer-empty')}</p>
                    <button class="primary" onclick={() => openFiles()}>{msg('shell-open-files')}</button>
                  </div>
                {/if}
              </div>
            {/if}
          </aside>
        {/if}
        <nav class="tool-dock" aria-label={msg('web-dock-tools')}>
          <button type="button" class="icon-btn" aria-label={msg('web-ai-title')} title={msg('web-ai-title')}
            aria-expanded={dock === 'ai'} aria-controls="workspace-ai-dock" onclick={() => toggleDock('ai')}>
            {@render icon('M12 2L14.5 9.5L22 12L14.5 14.5L12 22L9.5 14.5L2 12L9.5 9.5Z')}
          </button>
          <button type="button" class="icon-btn" aria-label={msg('files-title')} title={msg('files-title')}
            aria-expanded={dock === 'files'} aria-controls={dock === 'files' ? 'workspace-dock' : undefined} onclick={() => toggleDock('files')}>
            {@render icon('M3 5H10L12 8H21V19H3Z')}
          </button>
          <button type="button" class="icon-btn" aria-label={msg('web-transfer-title')} title={msg('web-transfer-title')}
            aria-expanded={dock === 'transfers'} aria-controls={dock === 'transfers' ? 'workspace-dock' : undefined} onclick={() => toggleDock('transfers')}>
            {@render icon('M5 8H19L15 4M19 8L15 12M19 16H5L9 12M5 16L9 20')}
          </button>
        </nav>
      {/if}
    </div>
  {/if}

  {#if !authenticated || view === 'settings'}
    <footer class="workspace-footer">
      <p>{msg('workspace-footer', { date: catalog.date.format(releaseDate) })} <span aria-hidden="true">·</span> <a href="/LICENSE">{msg('workspace-license-link')}</a> · <a href="/THIRD_PARTY_NOTICES.md">THIRD_PARTY_NOTICES.md</a> · <a href="/assets/terminal-licenses.txt">xterm.js (MIT)</a></p>
    </footer>
  {/if}
</div>

<dialog bind:this={endDialog} aria-labelledby="end-title" aria-describedby="end-description" onclose={() => { if (!endDialog.open) endTargetId = null; }}>
  <h2 id="end-title">{msg('session-end')}</h2>
  <p id="end-description">{msg('shell-end-confirmation', { profile: endTarget?.connectionName ?? '' })}</p>
  <div class="dialog-actions">
    <button type="button" onclick={() => endDialog.close()}>{msg('shell-cancel')}</button>
    <button type="button" class="danger" onclick={confirmEnd}>{msg('session-end')}</button>
  </div>
</dialog>

<style>
  :global(:root) {
    color-scheme: light;
    --canvas: #f4f6f8;
    --rail: #edf1f4;
    --panel: #ffffff;
    --surface: #e8edf1;
    --hover: #dce5ea;
    --line: #cbd5dc;
    --control-line: #677b88;
    --text: #17232b;
    --subtle: #4f626f;
    --accent: #086f5e;
    --accent-on: #ffffff;
    --accent-muted: #d9eee8;
    --danger: #a31d16;
    --danger-muted: #f8e4e1;
    --terminal: #1d1e1c;
    --terminal-text: #e8eff4;
    font-family: system-ui, sans-serif;
    background: var(--canvas);
  }

  :global(:root[data-termera-theme='dark']) {
    color-scheme: dark;
    --canvas: #191917;
    --rail: #222220;
    --panel: #292925;
    --surface: #302f2a;
    --hover: #38362e;
    --line: #42413a;
    --control-line: #696659;
    --text: #f0eee6;
    --subtle: #b7b5a9;
    --accent: #decba0;
    --accent-on: #242018;
    --accent-muted: #39372e;
    --terminal: #1d1e1c;
    --danger: #ffaaa0;
    --danger-muted: #3b2325;
  }

  :global(body) { margin: 0; color: var(--text); }
  :global(*) { box-sizing: border-box; }

  h1, h2, p { margin: 0; }
  h1, h2 { font-size: 1rem; line-height: 1.35; }
  :where(button, input, select, summary) { font: inherit; }
  :where(button, input, select) {
    color: var(--text);
    min-block-size: 2rem;
    border: 1px solid var(--control-line);
    border-radius: .25rem;
    background: var(--panel);
    padding: .25rem .625rem;
    min-inline-size: 0;
  }
  :where(button, summary):not(:disabled) { cursor: pointer; }
  :where(button):disabled { opacity: .55; }
  :where(button, input, select, summary, a, [tabindex]):focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .rail button:focus-visible, .session-tabs button:focus-visible, .terminal-screen:focus-visible { outline-offset: -2px; }
  .primary { background: var(--accent); color: var(--accent-on); border-color: var(--accent); font-weight: 650; }
  .quiet, .icon-btn { border-color: transparent; background: transparent; }
  .danger { color: var(--danger); }
  .dialog-actions .danger { background: var(--danger); border-color: var(--danger); color: var(--panel); font-weight: 650; }
  .icon-btn { display: inline-grid; place-items: center; inline-size: 2rem; block-size: 2rem; padding: 0; flex: none; }
  svg { flex: none; }
  @media (hover: hover) and (pointer: fine) {
    :where(button:not(:disabled), summary):hover { background: var(--hover); }
    .primary:hover, .dialog-actions .danger:hover { filter: brightness(.92); }
    .primary:hover { background: var(--accent); }
    .dialog-actions .danger:hover { background: var(--danger); }
  }

  .visually-hidden:not(:focus-visible) {
    position: absolute;
    inline-size: 1px;
    block-size: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
    padding: 0;
    border: 0;
  }
  .skip-link:focus-visible { position: absolute; z-index: 5; inset: .5rem auto auto .5rem; background: var(--panel); padding: .5rem; }
  .shell {
    min-block-size: 100svh;
    block-size: var(--visible-height, 100dvh);
    position: relative;
    display: flex;
    flex-direction: column;
    font-size: .875rem;
    padding: env(safe-area-inset-top, 0px) env(safe-area-inset-right, 0px)
      env(safe-area-inset-bottom, 0px) env(safe-area-inset-left, 0px);
  }
  .shell[data-terminal='true'] { min-block-size: 0; }
  .status-banner {
    position: absolute;
    z-index: 3;
    inset: auto max(.75rem, env(safe-area-inset-right, 0px)) .5rem auto;
    max-inline-size: min(30rem, calc(100% - 1.5rem));
    padding: .5rem .75rem;
    border: 1px solid var(--control-line);
    border-radius: .375rem;
    background: var(--panel);
    color: var(--subtle);
    pointer-events: none;
    overflow-wrap: anywhere;
  }
  .status-banner[data-tone='error'] { background: var(--danger-muted); color: var(--danger); }
  .shell[data-terminal='true'] .status-banner { inset-block-end: 5rem; }
  .brand, .access-top, .access-top h1 { display: flex; align-items: center; gap: .625rem; }
  .brand-mark {
    display: inline-grid;
    place-items: center;
    flex: none;
    inline-size: 1.625rem;
    block-size: 1.625rem;
    border-radius: .375rem;
    background: var(--accent);
    color: var(--accent-on);
    font-weight: 800;
  }
  .access-top { padding: .5rem .75rem; justify-content: space-between; flex-wrap: wrap; }
  .access-tools, .language-control { display: flex; align-items: center; gap: .5rem; flex-wrap: wrap; }
  .access-tools { position: relative; }
  .language-control select { max-inline-size: 11rem; }
  .note {
    position: absolute;
    z-index: 2;
    inset: calc(100% + .25rem) 0 auto auto;
    inline-size: min(20rem, calc(100vw - 1.5rem));
    border: 1px solid var(--control-line);
    border-radius: .375rem;
    padding: .75rem;
    background: var(--panel);
  }
  .access-main { flex: 1; display: grid; align-content: center; justify-items: center; padding: 1rem; }
  .access-panel {
    inline-size: min(100%, 25rem);
    background: var(--panel);
    border: 1px solid var(--line);
    border-radius: .375rem;
    padding: 1.25rem;
  }
  .access-panel h2 { margin-block-end: 1rem; }
  .stack { display: grid; gap: 1rem; justify-items: start; }
  .field { display: grid; gap: .375rem; inline-size: 100%; }
  .field-error { color: var(--danger); overflow-wrap: anywhere; }
  .workspace-footer {
    flex: none;
    font-size: .75rem;
    color: var(--subtle);
    border-block-start: 1px solid var(--line);
    padding: .625rem .75rem;
    overflow-wrap: anywhere;
  }
  .workspace-footer a { color: var(--accent); }

  .workbench { display: grid; grid-template-columns: 3.25rem minmax(0, 1fr); flex: 1; min-block-size: 0; }
  .rail { display: flex; flex-direction: column; background: var(--rail); border-inline-end: 1px solid var(--line); padding: .5rem .25rem; overflow: auto; }
  .brand { min-block-size: 2.625rem; justify-content: center; margin-block-end: .375rem; font-weight: 750; }
  .rail nav { display: flex; flex: 1; flex-direction: column; gap: .25rem; }
  .rail button[data-destination='settings'] { margin-block-start: auto; }
  .workbench { --rail-width: 3.25rem; --tool-width: 2.625rem; border-radius: .875rem; gap: .375rem; padding: .25rem; }
  .workbench:has(.tool-dock) { grid-template-columns: var(--rail-width) minmax(0, 1fr) var(--tool-width); }
  .workbench:has(.right-dock:not([hidden])) { grid-template-columns: var(--rail-width) minmax(0, 1fr) minmax(15rem, 29vw) var(--tool-width); }
  .rail, .content, .right-dock, .tool-dock { border: 1px solid var(--line); border-radius: .875rem; }
  .right-dock { min-inline-size: 0; min-block-size: 0; display: flex; flex-direction: column; overflow: hidden; background: var(--panel); }
  .right-dock[hidden] { display: none; }
  .ai-dock > :global(section) { flex: 1; min-block-size: 0; }
  .dock-header { display: flex; gap: .25rem; align-items: center; justify-content: space-between; padding: .25rem .5rem; border-block-end: 1px solid var(--line); }
  .dock-body { padding: .5rem; overflow: auto; min-inline-size: 0; overflow-wrap: anywhere; }
  .dock-body > select { margin-block-end: .5rem; max-inline-size: 100%; }
  .tool-dock { min-block-size: 0; display: flex; align-items: center; flex-direction: column; gap: .25rem; padding-block: .375rem; background: var(--rail); }
  .tool-dock button[aria-expanded='true'] { background: var(--accent-muted); color: var(--accent); }
  @media (max-width: 42rem) {
    .workbench:has(.right-dock:not([hidden])) { grid-template-columns: var(--rail-width) minmax(0, 1fr) var(--tool-width); }
    .workbench:has(.right-dock:not([hidden])) .content { display: none; }
  }
  .rail button {
    display: flex;
    justify-content: center;
    align-items: center;
    gap: .625rem;
    text-align: start;
    min-block-size: 2.125rem;
    border-color: transparent;
    background: transparent;
    padding-inline: .25rem;
  }
  .rail button[aria-current='page'] { background: var(--accent-muted); font-weight: 700; }
  .rail button[aria-current='page'] svg { color: var(--accent); }
  .rail-text { display: none; overflow-wrap: anywhere; }
  @media (min-width: 45rem) {
    .workbench { --rail-width: 10rem; grid-template-columns: var(--rail-width) minmax(0, 1fr); }
    .rail { padding-inline: .5rem; }
    .brand, .rail button { justify-content: flex-start; padding-inline: .625rem; }
    .rail-text { display: inline; }
  }

  .hosts, .splitter { display: none; }
  @media (min-width: 64rem) {
    .workbench { --rail-width: 13.125rem; padding: .625rem; gap: .5rem; }
    .workbench:has(.right-dock:not([hidden])) {
      grid-template-columns: var(--rail-width) minmax(0, 1fr) 0 var(--panel-width) var(--tool-width);
    }
    .splitter {
      display: grid; place-items: center; inline-size: 14px; margin-inline: -7px;
      touch-action: none; cursor: col-resize; outline-offset: -3px; border-radius: 6px;
    }
    .splitter::before { content: ''; block-size: 2.5rem; inline-size: 2px; background: var(--control-line); }
    .splitter:is(:hover,:focus-visible)::before { background: var(--accent); }
    .rail.with-hosts { padding: .5rem; }
    .with-hosts nav { flex: none; border-block-start: 1px solid var(--line); padding-block-start: .375rem; }
    .hosts { display: flex; flex-direction: column; gap: .5rem; min-block-size: 8rem; flex: 1; }
    .hosts header, .host-filter { display: flex; align-items: center; justify-content: space-between; padding-inline-start: .5rem; }
    .hosts header button { min-inline-size: 2.125rem; padding: .25rem; justify-content: center; }
    .host-filter { border: 1px solid var(--line); border-radius: .625rem; color: var(--subtle); }
    .host-filter input { background: transparent; border: 0; inline-size: 100%; padding-inline: .375rem; }
    .host-list { overflow: auto; flex: 1; overscroll-behavior: contain; scrollbar-width: thin; }
    .host-list .host {
      inline-size: 100%; gap: .5rem; padding: .5rem .375rem; border-radius: .625rem;
    }
    .host-list .host:hover:not(:disabled) { background: var(--hover); }
    .host-list .host[aria-current] { color: var(--accent); background: var(--accent-muted); }
    .host span { display: grid; gap: .125rem; min-inline-size: 0; flex: 1; }
    .host :is(small,bdi) { text-overflow: ellipsis; white-space: nowrap; overflow: clip; }
    .host bdi { font-weight: 600; }
    .host small { color: var(--subtle); font-size: .7rem; }
    .host i { inline-size: .4rem; block-size: .4rem; background: var(--accent); border-radius: 50%; }
  }
  .content { min-inline-size: 0; min-block-size: 0; overflow: auto; }
  .content[data-view='workspace'] { display: flex; flex-direction: column; overflow: hidden; }
  .page-bar, .workbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: .375rem;
    padding-inline: .75rem;
    background: var(--panel);
    border-block-end: 1px solid var(--line);
    min-block-size: 2.625rem;
  }
  .live-vt { position:absolute; inset:0; overflow:hidden; padding:.5rem; background:var(--terminal); }
  .editor { display:grid; gap:.75rem; max-width:36rem; padding:1rem; background:var(--panel); border:1px solid var(--line); }
  .editor label { display:grid; gap:.25rem; }
  .editor code, .setting-row code, .record-list details { overflow-wrap:anywhere; min-width:0; }
  .page-body { padding: .75rem; display: grid; gap: 1rem; }
  .search-field { display: flex; align-items: center; gap: .5rem; max-inline-size: 24rem; color: var(--subtle); }
  .search-field input { inline-size: 100%; }
  .record-list { list-style: none; margin: 0; padding: 0; }
  .record-list li {
    display: flex;
    flex-wrap: wrap;
    gap: .375rem;
    align-items: center;
    justify-content: space-between;
    min-block-size: 2.375rem;
    padding-inline: .5rem;
    border-block-end: 1px solid var(--line);
  }
  .record-name { display: flex; gap: .625rem; flex: 1; align-items: center; min-inline-size: 8rem; }
  .record-name bdi { min-inline-size: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 600; }
  .record-name span, .record-state { color: var(--subtle); font-size: .8125rem; }
  .record-actions { display: flex; flex-wrap: wrap; gap: .375rem; }
  .empty { display: grid; gap: .75rem; justify-items: start; padding-block: 1rem; }
  .workspace-empty { padding-inline: .75rem; }
  .list-busy { inline-size: min(15rem, 100%); accent-color: var(--accent); }
  .settings { max-inline-size: 35rem; }
  .type-sample {
    padding: 1.25rem 1rem; border-radius:.75rem; font-family:ui-monospace, monospace;
    line-height:1.6; overflow-wrap:anywhere; border:1px solid var(--line);
  }
  .type-sample i { display:inline-block; inline-size:1ch; block-size:1em; vertical-align:text-bottom; margin-inline-start:.25ch; }
  .type-sample i[data-style=bar] { inline-size:2px; }
  .type-sample i[data-style=underline] { block-size:2px; }
  .setting-row { display: flex; flex-wrap: wrap; gap: .5rem; align-items: center; justify-content: space-between; }
  .setting-row select { min-inline-size: min(12rem, 100%); max-inline-size: 100%; }

  .workbar { min-block-size: 2rem; padding-inline: .25rem; flex: none; }
  .session-tabs {
    display: flex;
    align-self: stretch;
    flex: 1;
    min-inline-size: 0;
    overflow-x: auto;
    scrollbar-width: thin;
    gap: .125rem;
  }
  .session-tabs button {
    display: flex;
    align-items: center;
    gap: .375rem;
    flex: 0 0 auto;
    border-color: var(--control-line);
    background: var(--surface);
    max-inline-size: 14rem;
    border-radius: .25rem;
  }
  .session-tabs button[aria-selected='true'] { background: var(--accent-muted); border-color: var(--accent); color: var(--accent); font-weight: 650; }
  .session-tabs bdi, .mobile-session bdi, .terminal-state { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .session-tabs code { color: var(--subtle); font-size: .6875rem; }
  .bar-actions { display: flex; align-items: center; gap: .125rem; flex: none; }
  .mobile-back, .mobile-session, .mobile-tools { display: none; }
  .terminal-actions { position: relative; }
  .terminal-actions summary { list-style: none; }
  .terminal-actions summary::-webkit-details-marker { display: none; }
  .action-menu {
    position: absolute;
    z-index: 2;
    inset: calc(100% + .25rem) 0 auto auto;
    display: grid;
    min-inline-size: 10rem;
    max-inline-size: min(14rem, calc(100vw - 1rem));
    background: var(--panel);
    padding: .25rem;
    border: 1px solid var(--control-line);
    border-radius: .375rem;
  }
  .action-menu button { text-align: start; background: transparent; border-color: transparent; overflow-wrap: anywhere; }
  .action-menu .danger { border-block-start: 1px solid var(--line); }
  @media (hover: hover) and (pointer: fine) {
    .rail button:hover:not([aria-current='page']), .session-tabs button:hover:not([aria-selected='true']),
    .action-menu button:hover:not(:disabled) { background: var(--hover); }
  }
  .terminal-pane { display: flex; flex-direction: column; flex: 1; min-block-size: 0; min-inline-size: 0; }
  .find-bar, .terminal-form, .terminal-status {
    flex: none;
    display: flex;
    align-items: center;
    gap: .375rem;
    padding: .25rem;
    background: var(--panel);
  }
  .find-bar input, .terminal-form input { flex: 1; }
  .terminal-form input, .terminal-screen { font-family: ui-monospace, 'Courier New', monospace; }
  .terminal-error, .terminal-notice { flex: none; padding: .25rem .5rem; font-size: .75rem; }
  .terminal-notice { color: var(--subtle); background: var(--panel); border-block-start: 1px solid var(--line); }
  .terminal-viewport { display: grid; position: relative; flex: 1; min-block-size: 0; min-inline-size: 0; }
  .terminal-screen {
    margin: 0;
    padding: .625rem;
    min-block-size: 0;
    font-size: .875rem;
    line-height: 1.4;
    color: var(--terminal-text);
    background: var(--terminal);
    color-scheme: dark;
    overflow: auto;
    overscroll-behavior: contain;
    scrollbar-gutter: stable;
    overflow-anchor: none;
  }
  .terminal-screen code { font: inherit; }
  .jump-latest { position: absolute; inset: auto .75rem .5rem auto; }
  .terminal-status {
    min-block-size: 1.375rem;
    padding: 0 .5rem;
    font-size: .75rem;
    color: var(--subtle);
    justify-content: space-between;
    border-block-start: 1px solid var(--line);
  }
  .terminal-status > button { flex: none; }
  .terminal-state { min-inline-size: 0; }

  dialog {
    inline-size: min(28rem, calc(100% - 1.5rem));
    padding: 1rem;
    background: var(--panel);
    color: var(--text);
    border: 1px solid var(--control-line);
    border-radius: .375rem;
    font-size: .875rem;
    overflow-wrap: anywhere;
    overscroll-behavior: contain;
  }
  dialog::backdrop { background: #05090dbb; }
  dialog p { margin-block: .75rem; color: var(--subtle); }
  .dialog-actions { display: flex; gap: .5rem; justify-content: flex-end; flex-wrap: wrap; }

  @media (pointer: coarse) {
    button, input, select, summary { min-block-size: 2.75rem; }
    .icon-btn { inline-size: 2.75rem; block-size: 2.75rem; }
    .rail { padding-inline: .125rem; }
    .terminal-form input { font-size: 1rem; }
    .workspace-footer a { display: inline-flex; align-items: center; min-block-size: 2.75rem; }
  }
  @media (max-width: 44.999rem) and (pointer: coarse), (max-height: 31rem) and (pointer: coarse) {
    /* Live workspaces include a tools rail even when the dock is closed.
       Don't let that rail create an implicit second row on touch screens. */
    .workbench[data-view='workspace'],
    .workbench[data-view='workspace']:has(.right-dock:not([hidden])) {
      grid-template-columns: minmax(0, 1fr);
      grid-template-rows: minmax(0, 1fr);
    }
    .workbench[data-view='workspace']:has(.right-dock:not([hidden])) .content,
    .workbench[data-view='workspace'] .splitter,
    .workbench[data-view='workspace'] .tool-dock,
    .workbench[data-view='workspace'] .rail, .session-tabs, .new-tab,
    .terminal-status.connected { display: none; }
    .mobile-tools { display: grid; border-block-end: 1px solid var(--line); }
    .action-menu { max-block-size: calc(100dvh - 4rem); overflow: auto; border-radius: .75rem; }
    .mobile-back { display: inline-grid; }
    .mobile-session { display: block; flex: 1; min-inline-size: 0; }
    .mobile-session bdi { display: block; }
    .mobile-session select { inline-size: 100%; }
    .record-name { flex-basis: 8rem; }
    .terminal-screen { white-space: pre-wrap; overflow-wrap: anywhere; }
  }
  @media (forced-colors: active) {
    .session-tabs [aria-selected='true'], .rail [aria-current='page'] { border-color: ButtonText; }
    .terminal-screen { color: CanvasText; background: Canvas; }
  }
</style>
