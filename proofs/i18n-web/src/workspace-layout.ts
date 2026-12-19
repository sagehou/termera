// SPDX-License-Identifier: GPL-3.0-only

// Keep one narrow, bounded page of controls mounted for long host and file lists.
export function pageOf<T>(values: T[], requested: number, size = 32) {
  const count = Math.max(1, Math.ceil(values.length / size));
  const index = Math.max(0, Math.min(count - 1, requested));
  return {index, count, rows: values.slice(index * size, (index + 1) * size)};
}

export function dockWidth(value: number) {
  return Math.max(292, Math.min(510, Math.round(value)));
}

export function copyName(name: string, names: Iterable<string>): string {
  const taken = new Set(names);
  const dot = name.lastIndexOf('.');
  const extension = dot > 0 ? name.slice(dot) : '';
  const stem = Array.from(dot > 0 ? name.slice(0, dot) : name);
  const encoder = new TextEncoder();
  for (let n = 2; n <= taken.size + 2; n++) {
    const suffix = ' (' + n + ')' + extension;
    while (stem.length && encoder.encode(stem.join('') + suffix).length > 255) stem.pop();
    if (!stem.length) return '';
    const candidate = stem.join('') + suffix;
    if (!taken.has(candidate)) return candidate;
  }
  return '';
}
