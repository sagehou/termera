// SPDX-License-Identifier: GPL-3.0-only

import { FluentBundle, FluentResource, type FluentVariable } from '@fluent/bundle';
import english from '../../../locales/en.ftl?raw';
import chinese from '../../../locales/zh-Hans.ftl?raw';
import type { Language } from './matching';

const sources: Record<Language, string> = { en: english, 'zh-Hans': chinese };

function pseudoText(text: string): string {
  const vowels: Record<string, string> = {
    a: 'áá', e: 'éé', i: 'íí', o: 'óó', u: 'úú',
    A: 'ÁÁ', E: 'ÉÉ', I: 'ÍÍ', O: 'ÓÓ', U: 'ÚÚ',
  };
  return text.replace(/[aeiou]/gi, character => vowels[character]);
}

function catalog(language: Language, pseudo: boolean): FluentBundle {
  const bundle = new FluentBundle(language, { transform: pseudo ? pseudoText : undefined });
  const errors = bundle.addResource(new FluentResource(sources[language]));
  if (errors.length) throw new Error('Invalid translation catalog');
  return bundle;
}

export function translator(language: Language, pseudo: boolean) {
  const selected = pseudo ? 'en' : language;
  const bundle = catalog(selected, pseudo);
  const fallback = selected === 'en' ? bundle : catalog('en', false);
  const number = new Intl.NumberFormat(selected);
  const date = new Intl.DateTimeFormat(selected, {
    calendar: 'gregory',
    dateStyle: 'medium',
    timeZone: 'UTC',
  });

  function message(id: string, args?: Record<string, FluentVariable>): string {
    const primary = bundle.getMessage(id)?.value;
    const pattern = primary ?? fallback.getMessage(id)?.value;
    if (!pattern) throw new Error(`Unknown translation: ${id}`);
    const errors: Error[] = [];
    const value = (primary ? bundle : fallback).formatPattern(pattern, args, errors);
    if (errors.length) throw new Error(`Invalid translation arguments: ${id}`);
    return pseudo ? `［${value}］` : value;
  }

  return { message, number, date };
}
