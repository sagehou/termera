// SPDX-License-Identifier: GPL-3.0-only

// Generate the browser catalog table from the shared locale manifest.
// Adding a locale is a data change plus this reproducible generation step.

import { readFile, writeFile } from 'node:fs/promises';

const manifestUrl = new URL('../../../locales/catalog.json', import.meta.url);
const manifest = JSON.parse(await readFile(manifestUrl, 'utf8'));
if (!Array.isArray(manifest.catalogs) || manifest.catalogs.length === 0) {
  throw new Error('locales/catalog.json has no catalogs');
}
const tags = new Set();
for (const catalog of manifest.catalogs) {
  if (!catalog.tag || !catalog.label || !catalog.file) {
    throw new Error('every catalog needs tag, label and file');
  }
  if (tags.has(catalog.tag)) throw new Error(`duplicate catalog ${catalog.tag}`);
  tags.add(catalog.tag);
}
if (!tags.has(manifest.fallback)) throw new Error('fallback locale has no catalog');

const entries = manifest.catalogs
  .map(catalog => `  { tag: ${JSON.stringify(catalog.tag)}, label: ${JSON.stringify(catalog.label)} },`)
  .join('\n');
const generated = `// SPDX-License-Identifier: GPL-3.0-only
// Generated from locales/catalog.json by scripts/generate-catalog.mjs. Do not edit.

export const catalogs = [
${entries}
] as const;

export type Language = (typeof catalogs)[number]['tag'];

export const languages: readonly Language[] = catalogs.map(catalog => catalog.tag);

export const fallbackLanguage: Language = ${JSON.stringify(manifest.fallback)};
`;
await writeFile(new URL('../src/catalog.generated.ts', import.meta.url), generated);
