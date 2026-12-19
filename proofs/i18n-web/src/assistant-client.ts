// SPDX-License-Identifier: GPL-3.0-only

// These bindings are plain values, not references to tabs, PTYs or credentials.
// A profile can have many concurrent sessions with the same display name.
export type Target = { id: string; name: string };
export type Binding = Readonly<Target & { account: string; instance: string }>;
export type Request = (path: string, signal: AbortSignal, body?: object, method?: string) => Promise<Response>;

export function bindTarget(account: string, instance: string, target: Target): Binding {
  if (!account || !instance || !target.id.startsWith(instance) ||
      !/^[a-zA-Z0-9_-]{1,128}$/.test(target.id) || target.id === instance) {
    throw new Error('invalid binding');
  }
  return Object.freeze({account, instance, id: target.id, name: target.name});
}

export function available(binding: Binding, account: string, instance: string, targets: Target[]) {
  return account === binding.account && instance === binding.instance &&
    targets.some(target => target.id === binding.id);
}

function numeric(value: unknown): string {
  if (typeof value !== 'string' || !/^[1-9][0-9]{0,19}$/.test(value)) throw new Error('invalid id');
  return value;
}

function route(binding: Binding) {
  return 'sessions/' + encodeURIComponent(binding.id) + '/assistant/';
}

export async function openChat(request: Request, binding: Binding, signal: AbortSignal) {
  const response = await request(route(binding) + 'conversations', signal, {});
  const { id, model, models = [model] } = await response.json();
  if (typeof model !== 'string' || !model.trim() ||
      !Array.isArray(models) || models.length < 1 || models.length > 16 ||
      models[0] !== model || new Set(models).size !== models.length ||
      models.some(value => typeof value !== 'string' || !value.trim() || value.length > 128)) {
    throw new Error('invalid provider');
  }
  return { id: numeric(id), model: model as string, models: models as string[] };
}

export async function closeChat(request: Request, binding: Binding, id: string) {
  await request(route(binding) + 'conversations/' + numeric(id), AbortSignal.timeout(5000), undefined, 'DELETE');
}

function wait(signal: AbortSignal) {
  signal.throwIfAborted();
  return new Promise<void>((resolve, reject) => {
    const stop = () => { clearTimeout(timer); reject(signal.reason); };
    const timer = setTimeout(() => {
      signal.removeEventListener('abort', stop);
      resolve();
    }, 450);
    signal.addEventListener('abort', stop, {once: true});
  });
}

// Only follow an explicitly submitted run: the server exposes bounded cursor
// snapshots, not a push channel. Never retry a POST on an ambiguous failure.
export async function ask(request: Request, binding: Binding, conversation: string, text: string,
  cancel: AbortSignal, update: (answer: string) => void, model?: string) {
  if (!text.trim() || text.length > 8192) throw new Error('invalid prompt');
  const signal = AbortSignal.any([cancel, AbortSignal.timeout(125000)]);
  const runs = route(binding) + 'runs';
  signal.throwIfAborted();
  // Once dispatched we need the accepted run ID to cancel server work.
  // Keep this step independently bounded even if Stop was already pressed.
  const started = await request(runs, AbortSignal.timeout(10000), { conversation: numeric(conversation), text, ...(model ? {model} : {}) });
  const path = runs + '/' + numeric((await started.json()).run);
  let after = '0';
  let answer = '';
  let done = false;
  try {
    for (;;) {
      signal.throwIfAborted();
      const snapshot = await (await request(path + '?after=' + after, signal)).json();
      signal.throwIfAborted();
      if (!Array.isArray(snapshot.events) || snapshot.events.length > 128) throw new Error('invalid events');
      if (snapshot.cancelled) return 'web-ai-stopped';
      for (const event of snapshot.events) {
        if (event.kind === 'failed') {
          done = true;
          return event.code === 'deadline_exceeded' ? 'error-deadline-exceeded' : 'web-ai-failed';
        }
        if (event.kind === 'usage') continue;
        if (event.kind !== 'completed' && event.kind !== 'text') throw new Error('unexpected event');
        if (typeof event.text !== 'string') throw new Error('invalid reply');
        // Completed is a full authoritative message, not another delta. A
        // truncated delta stream is repaired by this final snapshot too.
        answer = event.kind === 'completed' ? event.text : answer + event.text;
        if (answer.length > 65536) throw new Error('reply too long');
        if (event.kind === 'completed') {
          done = true;
          update(answer);
          return '';
        }
      }
      if (snapshot.finished) throw new Error('incomplete reply');
      after = snapshot.next === '0' ? '0' : numeric(snapshot.next);
      if (answer && !snapshot.truncated) update(answer);
      await wait(signal);
    }
  } finally {
    if (!done) {
      // The cancelled request signal can no longer be used for cleanup.
      await request(path + '/cancel', AbortSignal.timeout(5000), {}).catch(() => {});
    }
  }
}

// Only offer a complete, single-line shell block as editable text. Never
// interpret markup, strip terminal escapes or infer commands from prose.
export function shellDraft(reply: string, byteLimit: number): string | null {
  const lines = reply.split(/\r?\n/);
  const fences = lines.filter(line => line.trimStart().startsWith('```'));
  if (fences.length !== 2 || !/^```(?:sh|bash|zsh|shell|powershell|pwsh)$/.test(fences[0]) ||
    fences[1] !== '```') return null;
  const index = lines.indexOf(fences[0]);
  if (lines[index + 2] !== fences[1]) return null;
  const line = lines[index + 1];
  if (!line.trim() || !line.isWellFormed() || /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u.test(line) ||
    new TextEncoder().encode(line).byteLength + 1 > byteLimit) return null;
  return line;
}
