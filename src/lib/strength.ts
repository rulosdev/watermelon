// A rough master-password strength estimate for the meter in the prompt window. It only
// guides the user: the core's rule is at least 8 characters.

import { t } from './i18n.svelte';

const COMMON = ['password', 'passw0rd', '123456', '12345678', 'qwerty', 'letmein', 'welcome', 'admin', 'iloveyou', 'watermelon', 'abc123', 'monkey', 'dragon'];

export interface Strength {
  /** 0 (empty) to 4. */
  score: 0 | 1 | 2 | 3 | 4;
  label: string;
  hint: string;
}

export function strength(pw: string): Strength {
  if (!pw) return { score: 0, label: '', hint: '' };
  let pool = 0;
  if (/[a-z]/.test(pw)) pool += 26;
  if (/[A-Z]/.test(pw)) pool += 26;
  if (/\d/.test(pw)) pool += 10;
  if (/[^\w\s]/.test(pw)) pool += 33;
  if (/\s/.test(pw)) pool += 1;
  if (/[^\x00-\x7f]/.test(pw)) pool += 60;
  let bits = [...pw].length * Math.log2(Math.max(pool, 2));
  if (/(.)\1{2,}/.test(pw)) bits -= 12;
  if (/(0123|1234|2345|3456|4567|5678|6789|abcd|bcde|qwer|asdf|zxcv)/i.test(pw)) bits -= 14;
  const lower = pw.toLowerCase();
  if (COMMON.some((c) => lower.includes(c))) bits = Math.min(bits, 30);
  if ([...pw].length < 8) return { score: 1, label: t('prompt.strength.tooShort'), hint: t('prompt.strength.tooShortHint') };
  if (bits < 40) return { score: 1, label: t('prompt.strength.weak'), hint: t('prompt.strength.weakHint') };
  if (bits < 60) return { score: 2, label: t('prompt.strength.fair'), hint: t('prompt.strength.fairHint') };
  if (bits < 80) return { score: 3, label: t('prompt.strength.good'), hint: '' };
  return { score: 4, label: t('prompt.strength.strong'), hint: '' };
}
