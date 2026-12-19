// SPDX-License-Identifier: GPL-3.0-only

export const PREVIEW_LIMIT = 64 * 1024;
export const plainText = (value: string) =>
  value.isWellFormed() && !/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/u.test(value);

export function startDraft(path: string[], original: string) {
  const bom = original.startsWith('\ufeff') ? '\ufeff' : '';
  const endings = new Set(original.match(/\r\n|\r|\n/g) ?? []);
  const initial = original.slice(bom.length).replace(/\r\n?/g, '\n');
  return {
    path: [...path], original, initial, value: initial, bom,
    newline: endings.size === 1 ? [...endings][0] : '\n',
    // A textarea normalizes mixed line endings. Only offer a new copy
    // when a round trip could modify unrelated lines.
    copyOnly: endings.size > 1,
  };
}

export type Draft = ReturnType<typeof startDraft>;

export function draftText(draft: Draft) {
  return draft.bom + draft.value.replace(/\r\n?|\n/g, draft.newline);
}
