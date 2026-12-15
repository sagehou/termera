// SPDX-License-Identifier: GPL-3.0-only

export const API_PREFIX = '/api/v1';
export const DEFAULT_REQUEST_TIMEOUT_MS = 10_000;
export const DEFAULT_CONNECT_TIMEOUT_MS = 10_000;
export const MAX_INPUT_BYTES = 4_096;
export const MAX_BUFFERED_BYTES = 4_096;
export const MAX_OUTPUT_CHARS = 65_536;

export interface ErrorPayload {
  code: string;
}

export interface ConnectionSummary {
  id: string;
  name: string;
  protocol: string;
  capabilities: string[];
}

export interface SessionStateSnapshot {
  name: string;
  error: ErrorPayload | null;
}

export interface SessionSnapshot {
  id: string;
  connection_id: string;
  capability: string;
  state: SessionStateSnapshot;
}

export type StreamControlEvent =
  | {
      kind: 'session.state_changed';
      session_id: string;
      sequence: string;
      state: SessionStateSnapshot;
    }
  | {
      kind: 'terminal.stream_gap';
      skipped: string;
    }
  | {
      kind: 'error';
      code: string;
    }
  | {
      kind: 'unknown';
    };

export type EncodedInputResult =
  | { ok: true; bytes: Uint8Array }
  | { ok: false; reason: 'too_long'; byteLength: number };

export type SendInputResult =
  | { ok: true; byteLength: number }
  | { ok: false; reason: 'too_long' | 'not_connected' | 'queue_busy' };

export class ApiError extends Error {
  readonly code: string;
  readonly status: number;

  constructor(code: string, status: number) {
    super(`API error: ${code}`);
    this.name = 'ApiError';
    this.code = code;
    this.status = status;
  }
}

function readSessionSnapshot(data: unknown, status: number): SessionSnapshot {
  const record = (data ?? {}) as Record<string, unknown>;
  const state = normalizeStateSnapshot(record.state);
  if (
    typeof record.id !== 'string' ||
    typeof record.connection_id !== 'string' ||
    typeof record.capability !== 'string' ||
    state === null
  ) {
    throw new ApiError('internal', status);
  }
  return { id: record.id, connection_id: record.connection_id, capability: record.capability, state };
}

const TOKEN_PATTERN = /^[0-9a-fA-F]{64}$/;
const DECIMAL_SEQUENCE_PATTERN = /^\d+$/;

export function normalizeAccessToken(raw: string): string | null {
  const trimmed = raw.trim();
  return TOKEN_PATTERN.test(trimmed) ? trimmed : null;
}

export function stripBidiIsolates(text: string): string {
  return text.replace(/[\u2068\u2069]/g, '');
}

export function encodeTerminalInput(line: string): EncodedInputResult {
  const normalized = line.endsWith('\n') ? line : `${line}\n`;
  const bytes = new TextEncoder().encode(normalized);
  if (bytes.byteLength > MAX_INPUT_BYTES) {
    return { ok: false, reason: 'too_long', byteLength: bytes.byteLength };
  }
  return { ok: true, bytes };
}

// The live VT consumes each frame directly. Keep its separate text history in
// blocks so trimming a busy stream doesn't flatten the entire transcript for
// every WebSocket message. Only the text view, search and copy need a string.
export class TerminalTranscript {
  private readonly blocks: readonly string[];
  readonly length: number;
  readonly trimmed: boolean;

  constructor(blocks: readonly string[] = [], length = 0, trimmed = false) {
    this.blocks = blocks;
    this.length = length;
    this.trimmed = trimmed;
  }

  append(chunk: string): TerminalTranscript {
    if (!chunk) return this;
    const blocks = this.blocks.slice();
    const last = blocks.length - 1;
    // Coalesce short frames, including keystroke echoes. Adjacent complete
    // blocks always span more than 4096 code units, bounding the block count.
    if (last >= 0 && blocks[last].length + chunk.length <= 4096) blocks[last] += chunk;
    else blocks.push(chunk);

    const length = this.length + chunk.length;
    let drop = length - MAX_OUTPUT_CHARS;
    if (drop <= 0) return new TerminalTranscript(blocks, length);
    while (drop >= blocks[0].length) drop -= blocks.shift()!.length;
    const code = blocks[0].charCodeAt(drop);
    const skip = code >= 0xdc00 && code <= 0xdfff ? 1 : 0;
    blocks[0] = blocks[0].slice(drop + skip);
    if (!blocks[0]) blocks.shift();
    return new TerminalTranscript(blocks, MAX_OUTPUT_CHARS - skip, true);
  }

  text(): string {
    return this.blocks.join('');
  }
}

export class TerminalStreamDecoder {
  private decoder: TextDecoder = new TextDecoder('utf-8');
  private generation: number | null = null;

  reset(): void {
    this.decoder = new TextDecoder('utf-8');
    this.generation = null;
  }

  decodeBinaryFrame(
    frame: ArrayBuffer | ArrayBufferView,
  ): { generation: number; text: string; generationChanged: boolean } | null {
    const bytes =
      frame instanceof Uint8Array
        ? frame
        : ArrayBuffer.isView(frame)
          ? new Uint8Array(frame.buffer, frame.byteOffset, frame.byteLength)
          : new Uint8Array(frame);

    if (bytes.byteLength < 2) {
      return null;
    }

    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const nextGeneration = view.getUint16(0, false);
    let generationChanged = false;

    if (this.generation === null) {
      this.generation = nextGeneration;
    } else if (nextGeneration !== this.generation) {
      generationChanged = true;
      this.decoder = new TextDecoder('utf-8');
      this.generation = nextGeneration;
    }

    const payload = bytes.subarray(2);
    const text = this.decoder.decode(payload, { stream: true });
    return { generation: nextGeneration, text, generationChanged };
  }
}

function normalizeStateSnapshot(raw: unknown): SessionStateSnapshot | null {
  if (!raw || typeof raw !== 'object') return null;
  const candidate = raw as Record<string, unknown>;
  if (typeof candidate.name !== 'string' || !candidate.name) return null;

  let error: ErrorPayload | null = null;
  if (candidate.error !== null && candidate.error !== undefined) {
    if (typeof candidate.error !== 'object') return null;
    const errRecord = candidate.error as Record<string, unknown>;
    if (typeof errRecord.code !== 'string' || !errRecord.code) return null;
    error = { code: errRecord.code };
  }
  return { name: candidate.name, error };
}

export function parseStreamControlEvent(rawText: string): StreamControlEvent {
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawText);
  } catch {
    return { kind: 'unknown' };
  }

  if (!parsed || typeof parsed !== 'object') {
    return { kind: 'unknown' };
  }

  const record = parsed as Record<string, unknown>;
  if (record.kind === 'session.state_changed') {
    const state = normalizeStateSnapshot(record.state);
    if (
      typeof record.session_id === 'string' &&
      typeof record.sequence === 'string' &&
      DECIMAL_SEQUENCE_PATTERN.test(record.sequence) &&
      state !== null
    ) {
      return {
        kind: 'session.state_changed',
        session_id: record.session_id,
        sequence: record.sequence,
        state,
      };
    }
    return { kind: 'unknown' };
  }

  if (record.kind === 'terminal.stream_gap') {
    if (typeof record.skipped === 'string' && DECIMAL_SEQUENCE_PATTERN.test(record.skipped)) {
      return { kind: 'terminal.stream_gap', skipped: record.skipped };
    }
    return { kind: 'unknown' };
  }

  if (record.kind === 'error') {
    if (typeof record.code === 'string' && record.code.length > 0) {
      return { kind: 'error', code: record.code };
    }
    return { kind: 'unknown' };
  }

  return { kind: 'unknown' };
}

export function advanceSequence(current: bigint | null, nextDecimal: string): bigint | null {
  if (!DECIMAL_SEQUENCE_PATTERN.test(nextDecimal)) return null;
  const parsed = BigInt(nextDecimal);
  if (current !== null && parsed < current) {
    return null;
  }
  return parsed;
}

export function buildSessionStreamUrl(origin: string, sessionId: string): string {
  const url = new URL(`${API_PREFIX}/sessions/${encodeURIComponent(sessionId)}/stream`, origin);
  url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
  return url.href;
}

export function buildStreamProtocols(token: string): [string, string] {
  return ['termera.v1', `termera.auth.${token}`];
}

function statusFallbackCode(status: number): string {
  if (status === 401) return 'unauthorized';
  if (status === 403) return 'permission_denied';
  if (status === 404) return 'not_found';
  if (status === 408 || status === 504) return 'deadline_exceeded';
  if (status === 409) return 'conflict';
  if (status === 429) return 'resource_exhausted';
  if (status === 503) return 'unavailable';
  return 'internal';
}

export interface WorkspaceApiOptions {
  origin?: string;
  fetchImpl?: typeof fetch;
  timeoutMs?: number;
}

export class WorkspaceApiClient {
  private readonly origin: string;
  private readonly fetchImpl: typeof fetch;
  private readonly timeoutMs: number;

  constructor(options: WorkspaceApiOptions = {}) {
    this.origin = options.origin ?? globalThis.location?.origin ?? 'http://127.0.0.1';
    this.fetchImpl = options.fetchImpl ?? globalThis.fetch.bind(globalThis);
    this.timeoutMs = options.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
  }

  private async request(
    path: string,
    init: RequestInit,
    callerSignal?: AbortSignal,
    readJson = false,
  ): Promise<{ status: number; data: unknown; workstation: boolean }> {
    const controller = new AbortController();
    let timedOut = false;

    const onCallerAbort = () => {
      controller.abort(callerSignal?.reason);
    };

    if (callerSignal) {
      if (callerSignal.aborted) {
        throw new ApiError('cancelled', 0);
      }
      callerSignal.addEventListener('abort', onCallerAbort, { once: true });
    }

    const timer = setTimeout(() => {
      timedOut = true;
      controller.abort();
    }, this.timeoutMs);

    try {
      const url = new URL(path, this.origin).href;
      const response = await this.fetchImpl(url, {
        ...init,
        signal: controller.signal,
      });

      if (!response.ok) {
        let code = statusFallbackCode(response.status);
        try {
          const text = await response.text();
          if (text) {
            const parsed = JSON.parse(text) as Record<string, unknown>;
            if (typeof parsed?.code === 'string' && parsed.code.length > 0) {
              code = parsed.code;
            }
          }
        } catch (error) {
          if (controller.signal.aborted) throw error;
          // Keep status-mapped fallback code when error payload is non-JSON.
        }
        throw new ApiError(code, response.status);
      }

      let data: unknown;
      if (readJson) {
        try {
          data = await response.json();
        } catch (error) {
          if (controller.signal.aborted) throw error;
          throw new ApiError('internal', response.status);
        }
      }
      return { status: response.status, data, workstation: response.headers?.get('x-termera-workstation') === '1' };
    } catch (error) {
      if (error instanceof ApiError) {
        throw error;
      }
      if (timedOut) {
        throw new ApiError('deadline_exceeded', 0);
      }
      if (callerSignal?.aborted) {
        throw new ApiError('cancelled', 0);
      }
      throw new ApiError('network_error', 0);
    } finally {
      clearTimeout(timer);
      callerSignal?.removeEventListener('abort', onCallerAbort);
    }
  }

  async authenticate(token: string, signal?: AbortSignal): Promise<boolean> {
    const result = await this.request(
      `${API_PREFIX}/auth`,
      {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${token}`,
        },
      },
      signal,
    );
    return result.workstation;
  }

  async listConnections(token: string, signal?: AbortSignal): Promise<ConnectionSummary[]> {
    const { data, status } = await this.request(
      `${API_PREFIX}/connections`,
      {
        method: 'GET',
        headers: {
          Authorization: `Bearer ${token}`,
          Accept: 'application/json',
        },
      },
      signal,
      true,
    );

    if (!Array.isArray(data)) {
      throw new ApiError('internal', status);
    }

    return data.map(entry => {
      const record = (entry ?? {}) as Record<string, unknown>;
      return {
        id: String(record.id ?? ''),
        name: String(record.name ?? ''),
        protocol: String(record.protocol ?? ''),
        capabilities: Array.isArray(record.capabilities)
          ? record.capabilities.map(cap => String(cap))
          : [],
      };
    });
  }

  async openTerminalSession(
    token: string,
    connectionId: string,
    signal?: AbortSignal,
  ): Promise<SessionSnapshot> {
    const { data, status } = await this.request(
      `${API_PREFIX}/sessions`,
      {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${token}`,
          'Content-Type': 'application/json',
          Accept: 'application/json',
        },
        body: JSON.stringify({
          connection_id: connectionId,
          capability: 'terminal',
        }),
      },
      signal,
      true,
    );

    return readSessionSnapshot(data, status);
  }

  async listAttachableSessions(token: string, signal?: AbortSignal): Promise<SessionSnapshot[]> {
    const { data, status } = await this.request(
      `${API_PREFIX}/sessions`,
      { method: 'GET', headers: { Authorization: `Bearer ${token}`, Accept: 'application/json' } },
      signal,
      true,
    );
    if (!Array.isArray(data)) throw new ApiError('internal', status);
    return data.map(entry => readSessionSnapshot(entry, status));
  }

  async deleteSession(token: string, sessionId: string, signal?: AbortSignal): Promise<void> {
    await this.request(
      `${API_PREFIX}/sessions/${encodeURIComponent(sessionId)}`,
      {
        method: 'DELETE',
        headers: {
          Authorization: `Bearer ${token}`,
        },
      },
      signal,
    );
  }
}

export interface WebSocketLike {
  readonly readyState: number;
  readonly bufferedAmount: number;
  readonly protocol: string;
  binaryType: BinaryType;
  onopen: ((event: Event) => void) | null;
  onmessage: ((event: MessageEvent) => void) | null;
  onerror: ((event: Event) => void) | null;
  onclose: ((event: CloseEvent) => void) | null;
  send(data: Uint8Array | string): void;
  close(code?: number, reason?: string): void;
}

export type WebSocketFactory = (url: string, protocols: string[]) => WebSocketLike;

export interface SessionStreamCallbacks {
  onOpen: () => void;
  onOutput: (text: string, generation: number, generationChanged: boolean) => void;
  onStateChanged: (sequence: bigint, state: SessionStateSnapshot) => void;
  onStreamGap: (skipped: string) => void;
  onControlError: (code: string) => void;
  onDisconnect: () => void;
}

export interface SessionStreamOptions {
  origin?: string;
  connectTimeoutMs?: number;
  maxBufferedBytes?: number;
  createWebSocket?: WebSocketFactory;
}

const WS_CONNECTING = 0;
const WS_OPEN = 1;

export class SessionStreamConnection {
  readonly sessionId: string;
  private readonly origin: string;
  private readonly connectTimeoutMs: number;
  private readonly maxBufferedBytes: number;
  private readonly createWebSocket: WebSocketFactory;
  private readonly callbacks: SessionStreamCallbacks;
  private readonly decoder = new TerminalStreamDecoder();

  private attachmentId = 0;
  private socket: WebSocketLike | null = null;
  private connectTimer: ReturnType<typeof setTimeout> | null = null;
  private lastSequence: bigint | null = null;

  constructor(
    sessionId: string,
    callbacks: SessionStreamCallbacks,
    options: SessionStreamOptions = {},
  ) {
    this.sessionId = sessionId;
    this.callbacks = callbacks;
    this.origin = options.origin ?? globalThis.location?.origin ?? 'http://127.0.0.1';
    this.connectTimeoutMs = options.connectTimeoutMs ?? DEFAULT_CONNECT_TIMEOUT_MS;
    this.maxBufferedBytes = options.maxBufferedBytes ?? MAX_BUFFERED_BYTES;
    this.createWebSocket =
      options.createWebSocket ?? ((url, protocols) => new WebSocket(url, protocols));
  }

  private clearConnectTimer(): void {
    if (this.connectTimer !== null) {
      clearTimeout(this.connectTimer);
      this.connectTimer = null;
    }
  }

  private isolateCurrentSocket(): void {
    this.clearConnectTimer();
    this.decoder.reset();
    const previous = this.socket;
    this.socket = null;
    if (previous) {
      previous.onopen = null;
      previous.onmessage = null;
      previous.onerror = null;
      previous.onclose = null;
      try {
        previous.close(1000);
      } catch {
        // Ignore errors when closing a stale or already-closed socket.
      }
    }
  }

  connect(token: string): void {
    const currentAttachment = ++this.attachmentId;
    this.isolateCurrentSocket();

    const url = buildSessionStreamUrl(this.origin, this.sessionId);
    const protocols = buildStreamProtocols(token);
    const ws = this.createWebSocket(url, protocols);
    ws.binaryType = 'arraybuffer';
    this.socket = ws;

    const isActive = () => this.attachmentId === currentAttachment && this.socket === ws;

    this.connectTimer = setTimeout(() => {
      if (!isActive() || ws.readyState !== WS_CONNECTING) return;
      this.attachmentId += 1;
      this.isolateCurrentSocket();
      this.callbacks.onControlError('deadline_exceeded');
      this.callbacks.onDisconnect();
    }, this.connectTimeoutMs);

    ws.onopen = () => {
      if (!isActive()) return;
      this.clearConnectTimer();
      if (ws.protocol !== 'termera.v1') {
        this.attachmentId += 1;
        this.isolateCurrentSocket();
        this.callbacks.onControlError('unsupported');
        this.callbacks.onDisconnect();
        return;
      }
      this.callbacks.onOpen();
    };

    ws.onmessage = (event: MessageEvent) => {
      if (!isActive()) return;
      const payload = event.data;

      if (payload instanceof ArrayBuffer || ArrayBuffer.isView(payload)) {
        const decoded = this.decoder.decodeBinaryFrame(payload);
        if (decoded && (decoded.text.length > 0 || decoded.generationChanged)) {
          this.callbacks.onOutput(decoded.text, decoded.generation, decoded.generationChanged);
        }
        return;
      }

      if (typeof payload === 'string') {
        const control = parseStreamControlEvent(payload);
        if (control.kind === 'session.state_changed') {
          if (control.session_id !== this.sessionId) return;
          const nextSeq = advanceSequence(this.lastSequence, control.sequence);
          if (nextSeq === null) return;
          this.lastSequence = nextSeq;
          this.callbacks.onStateChanged(nextSeq, control.state);
          if (control.state.name === 'closed') {
            this.close();
          }
          return;
        }
        if (control.kind === 'terminal.stream_gap') {
          this.decoder.reset();
          this.callbacks.onStreamGap(control.skipped);
          return;
        }
        if (control.kind === 'error') {
          this.callbacks.onControlError(control.code);
        }
      }
    };

    ws.onerror = () => {
      // Browser WebSockets always follow error with close; handle state transition in onclose.
    };

    ws.onclose = () => {
      if (!isActive()) return;
      this.clearConnectTimer();
      this.decoder.reset();
      this.socket = null;
      this.callbacks.onDisconnect();
    };
  }

  resize(columns: number, rows: number): void {
    const frame = JSON.stringify({kind: 'terminal.resize', columns, rows});
    const ws = this.socket;
    if (ws?.readyState === WS_OPEN && ws.bufferedAmount + frame.length <= this.maxBufferedBytes) ws.send(frame);
  }

  sendRaw(text: string): SendInputResult {
    const bytes = new TextEncoder().encode(text);
    if (!bytes.length || bytes.byteLength > MAX_INPUT_BYTES) return {ok: false, reason: 'too_long'};
    return this.sendBytes(bytes);
  }

  sendInput(rawLine: string): SendInputResult {
    const encoded = encodeTerminalInput(rawLine);
    if (!encoded.ok) {
      return { ok: false, reason: 'too_long' };
    }
    return this.sendBytes(encoded.bytes);
  }

  private sendBytes(bytes: Uint8Array): SendInputResult {
    const ws = this.socket;
    if (!ws || ws.readyState !== WS_OPEN) {
      return { ok: false, reason: 'not_connected' };
    }
    if (ws.bufferedAmount + bytes.byteLength > this.maxBufferedBytes) {
      return { ok: false, reason: 'queue_busy' };
    }
    ws.send(bytes);
    return { ok: true, byteLength: bytes.byteLength };
  }

  close(): void {
    this.attachmentId += 1;
    this.isolateCurrentSocket();
  }
}
