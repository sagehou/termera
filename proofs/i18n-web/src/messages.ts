// SPDX-License-Identifier: GPL-3.0-only

import { FluentBundle, FluentResource, type FluentVariable } from '@fluent/bundle';
import { fallbackLanguage, languages } from './catalog.generated.ts';
import type { Language } from './catalog.generated.ts';

const modules = import.meta.glob('../../../locales/*.ftl', {
  eager: true,
  query: '?raw',
  import: 'default',
}) as Record<string, string>;

const sources: Record<string, string> = {};
for (const [path, text] of Object.entries(modules)) {
  const name = path.split('/').pop();
  if (!name?.endsWith('.ftl')) continue;
  sources[name.slice(0, -4)] = text;
}
for (const language of languages) {
  if (!sources[language]) throw new Error(`Missing translation catalog: ${language}`);
}

function pseudoText(text: string): string {
  const vowels: Record<string, string> = {
    a: 'áá', e: 'éé', i: 'íí', o: 'óó', u: 'úú',
    A: 'ÁÁ', E: 'ÉÉ', I: 'ÍÍ', O: 'ÓÓ', U: 'ÚÚ',
  };
  return text.replace(/[aeiou]/gi, character => vowels[character]);
}

function catalog(language: Language, pseudo: boolean): FluentBundle {
  const source = sources[language];
  if (source === undefined) throw new Error(`Missing translation catalog: ${language}`);
  const bundle = new FluentBundle(language, { transform: pseudo ? pseudoText : undefined });
  const errors = bundle.addResource(new FluentResource(source));
  if (errors.length) throw new Error('Invalid translation catalog');
  return bundle;
}

export function translator(
  language: Language,
  pseudo: boolean,
  fallback: Language = fallbackLanguage,
) {
  const selected: Language = pseudo ? 'en' : language;
  const bundle = catalog(selected, pseudo);
  const tags = [...new Set<Language>([selected, fallback, fallbackLanguage])];
  const bundles = tags.map(tag => (tag === selected ? bundle : catalog(tag, false)));
  const number = new Intl.NumberFormat(selected);
  const date = new Intl.DateTimeFormat(selected, {
    calendar: 'gregory',
    dateStyle: 'medium',
    timeZone: 'UTC',
  });

  function message(id: string, args?: Record<string, FluentVariable>): string {
    for (const candidate of bundles) {
      const pattern = candidate.getMessage(id)?.value;
      if (!pattern) continue;
      const errors: Error[] = [];
      const value = candidate.formatPattern(pattern, args, errors);
      if (errors.length) throw new Error(`Invalid translation arguments: ${id}`);
      return pseudo ? `［${value}］` : value;
    }
    throw new Error(`Unknown translation: ${id}`);
  }

  return { message, number, date };
}
