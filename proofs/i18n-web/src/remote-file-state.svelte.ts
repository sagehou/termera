// SPDX-License-Identifier: GPL-3.0-only
import { ApiError } from './workspace-client';
import { call, sha256, type Entry, type Profile } from './workstation';
import { PREVIEW_LIMIT, draftText, plainText, type Draft } from './file-draft';

type Operation = { action: string; path: string[]; file?: File; destination?: string[] };
type Request = { controller: AbortController; ticket: string; sent: boolean };

/** One owner and one authorized profile, retained independently of its view. */
export class RemoteFileState {
  folder = $state<string[]>([]);
  rows = $state<Entry[]>([]);
  busy = $state(false);
  draft = $state<Draft | null>(null);
  notice = $state('');
  retry = $state<Operation | null>(null);
  pending = $state<{ action: string; path: string[] } | null>(null);
  private current: Request | null = null;
  private disposed = false;
  private loaded = false;
  private token: string;
  readonly profileId: string;
  private readonly endpoint: Pick<Profile, 'host' | 'port' | 'username'>;
  private readonly fingerprint: string;
  private readonly onExpired: () => void;

  constructor(token: string, profile: Profile, onExpired: () => void) {
    this.token = token;
    this.profileId = profile.id;
    const {host, port, username} = profile;
    this.endpoint = {host, port, username};
    this.fingerprint = profile.fingerprint;
    this.onExpired = onExpired;
  }

  matches(profile: Profile): boolean {
    return this.profileId === profile.id && this.endpoint.host === profile.host &&
      this.endpoint.port === profile.port && this.endpoint.username === profile.username &&
      this.fingerprint === profile.fingerprint;
  }

  load(): void {
    if (!this.loaded && !this.retry) void this.run('list', this.folder);
  }

  cancel = (): void => {
    const request = this.current;
    if (!request) return;
    request.controller.abort();
    // No ticket has been registered if hashing was still in progress.
    if (request.sent) {
      void call(this.token, 'transfers/' + request.ticket, AbortSignal.timeout(5000), undefined, 'DELETE').catch(() => {});
    }
  };

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.cancel();
    this.draft = null;
    this.retry = null;
    this.rows = [];
    this.folder = [];
    this.pending = null;
    this.token = '';
  }

  retryLast = (): void => {
    const job = this.retry;
    if (job) void this.run(job.action, job.path, job.file, job.destination);
  };

  async save(copyName?: string): Promise<void> {
    const draft = this.draft;
    if (!draft || this.disposed || this.busy || (copyName === undefined && draft.copyOnly)) return;
    const value = draftText(draft);
    if (!plainText(value)) { this.notice = 'files-preview-not-text'; return; }
    const path = [...draft.path];
    if (copyName !== undefined) path[path.length - 1] = copyName;
    const file = new File([value], path.at(-1)!);
    if (file.size > PREVIEW_LIMIT) { this.notice = 'files-preview-too-large'; return; }
    await this.run(copyName === undefined ? 'replace' : 'save_copy', path, file);
  }

  async run(action: string, path: string[], file?: File, destination?: string[]): Promise<string | undefined> {
    if (this.busy || this.disposed) return;
    const editing = action === 'replace' || action === 'save_copy';
    if (editing !== !!this.draft) return;
    const original = action === 'replace' ? new Blob([this.draft!.original]) : undefined;
    const job: Operation = { action, path: [...path], file, destination: destination && [...destination] };
    this.retry = null;
    this.notice = '';
    if (file && file.size > 4194304) { this.notice = 'web-limit'; return; }
    const ticket = crypto.randomUUID().replaceAll('-', '');
    const controller = new AbortController();
    const request = { ticket, controller, sent: false };
    this.current = request;
    this.busy = true;
    this.pending = {action, path: job.path};
    let refresh = false;
    try {
      const digest = file ? await sha256(file) : undefined;
      if (this.disposed) return;
      controller.signal.throwIfAborted();
      const metadata = JSON.stringify({action, path: job.path, destination: job.destination,
        digest, endpoint: this.endpoint, original_size: original?.size}) + '\n';
      request.sent = true;
      const response = await call(this.token, 'files/' + this.profileId + '/' + ticket, controller.signal,
        new Blob(original ? [metadata, original, file!] : file ? [metadata, file] : [metadata]));
      if (action === 'list') {
        const entries = await response.json();
        if (this.disposed || controller.signal.aborted) return;
        this.rows = entries;
        this.folder = job.path;
        this.loaded = true;
      } else if (action === 'download' || action === 'preview') {
        const data = await response.blob();
        if (action === 'preview' && data.size > PREVIEW_LIMIT) {
          this.notice = 'files-preview-too-large';
          return;
        }
        if (await sha256(data) !== response.headers.get('x-content-sha256')) throw new ApiError('digest_mismatch', 409);
        if (this.disposed || controller.signal.aborted) return;
        if (action === 'preview') {
          const bytes = await data.arrayBuffer();
          if (this.disposed || controller.signal.aborted) return;
          // Preserve BOM bytes for exact comparison if the user starts editing.
          try {
            const text = new TextDecoder('utf-8', {fatal: true, ignoreBOM: true}).decode(bytes);
            if (plainText(text)) return text;
          } catch { /* malformed UTF-8 */ }
          this.notice = 'files-preview-not-text';
          return;
        }
        const link = document.createElement('a');
        link.download = job.path.at(-1)!;
        link.href = URL.createObjectURL(data);
        link.click();
        setTimeout(() => URL.revokeObjectURL(link.href), 1000);
        // The browser controls final placement; this only confirms handoff.
        this.notice = 'web-download-handed-off';
      } else {
        if (file && (await response.json()).digest !== digest) throw new ApiError('digest_mismatch', 409);
        if (this.disposed) return;
        controller.signal.throwIfAborted();
        if (editing) this.draft = null;
        refresh = true;
      }
    } catch (error) {
      if (this.disposed) return;
      const code = error instanceof ApiError ? error.code : 'network_error';
      if (code === 'unauthorized') { this.onExpired(); return; }
      if (action === 'replace' && this.draft) {
        this.draft.copyOnly = true;
        this.notice = code === 'conflict' || code === 'not_found' ? 'files-preview-original-conflict'
          : code === 'unsupported' ? 'files-preview-original-unsupported'
          : code === 'source_changed' ? 'web-file-changed' : 'files-preview-original-unconfirmed';
        return;
      }
      const errors: Record<string,string> = {
        conflict: 'files-destination-exists', source_changed: 'web-file-changed', invalid_input: 'files-entry-invalid-name',
        resource_exhausted: 'error-resource-exhausted', ssh_host_key_changed: 'shell-ssh-fingerprint-changed',
        authentication_failed: 'files-remote-auth-failed', unsupported: 'files-operation-unsupported',
        deadline_exceeded: 'error-deadline-exceeded', not_found: 'error-not-found',
      };
      this.notice = controller.signal.aborted ? (['download','preview'].includes(action) ? 'files-copy-cancelled' : 'web-refresh')
        : error instanceof ApiError && error.code === 'digest_mismatch' ? 'web-check' : errors[code] ?? 'error-unavailable';
      if (['upload','download','list'].includes(action)) this.retry = job;
    } finally {
      this.busy = false;
      this.current = null;
      this.pending = null;
    }
    if (refresh) {
      await this.run('list', this.folder);
      if (editing && !this.disposed) {
        const key = original ? 'files-preview-original-saved' : 'files-preview-saved';
        this.notice = this.notice ? key + '-refresh' : key;
      }
    }
  }
}
