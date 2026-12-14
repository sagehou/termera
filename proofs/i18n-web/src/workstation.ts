// SPDX-License-Identifier: GPL-3.0-only
import { ApiError } from './workspace-client';

export type Profile = { id: string; name: string; host: string; port: number; username: string; fingerprint: string; personal: boolean };
export type Catalog = {
  instance: string; account: string; profiles: Profile[]; role: 'manage' | 'use';
  users: {user: string; role: string; expires_at: number | null}[];
};
export type Entry = { name: string; directory: boolean; regular: boolean; size: number | null };

export async function call(token: string, path: string, signal: AbortSignal, body?: object | Blob, method = body ? 'POST' : 'GET') {
  const response = await fetch('/api/v1/' + path, {
    method, signal: AbortSignal.any([signal, AbortSignal.timeout(path.startsWith('files/') ? 60000 : 10000)]),
    redirect: 'error', cache: 'no-store',
    headers: {Authorization: 'Bearer ' + token, 'Content-Type': body instanceof Blob ? 'application/octet-stream' : 'application/json'},
    body: body instanceof Blob ? body : JSON.stringify(body),
  });
  if (!response.ok) {
    const error = await response.json().catch(() => ({}));
    throw new ApiError(error.code ?? 'unavailable', response.status);
  }
  return response;
}

export async function sha256(blob: Blob) {
  const hash = await crypto.subtle.digest('SHA-256', await blob.arrayBuffer());
  return Array.from(new Uint8Array(hash), b => b.toString(16).padStart(2, '0')).join('');
}
