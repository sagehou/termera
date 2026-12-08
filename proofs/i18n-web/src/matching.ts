// SPDX-License-Identifier: GPL-3.0-only

import { fallbackLanguage, languages } from './catalog.generated.ts';
import type { Language } from './catalog.generated.ts';

export { languages };
export type { Language };

function available(tag: string): Language | undefined {
  return languages.find(language => language === tag);
}

function matching(tag: string): Language | undefined {
  if (tag.length > 255) return undefined;

  let locale: Intl.Locale;
  try {
    locale = new Intl.Locale(tag);
  } catch {
    return undefined;
  }

  const exact = available(locale.baseName);
  if (exact) return exact;

  const chinese = locale.language === 'zh';
  const traditional = ['TW', 'HK', 'MO'].includes(locale.region ?? '');
  const script = locale.script ?? (chinese ? (traditional ? 'Hant' : 'Hans') : undefined);
  const prefix = [locale.language, script].filter(Boolean).join('-');
  const regional = [prefix, locale.region].filter(Boolean).join('-');
  return available(regional) ?? available(prefix) ?? (chinese ? undefined : available(locale.language));
}

export function resolveLanguage(override: string | null, environment: readonly string[]): Language {
  if (override !== null) return matching(override) ?? fallbackLanguage;

  for (const tag of environment) {
    const supported = matching(tag);
    if (supported) return supported;
  }
  return fallbackLanguage;
}
