export const supportedLocales = ['en', 'et', 'ru', 'de', 'fr', 'es'];
export const fallbackLocale = 'en';
export const localeStorageKey = 'passi.locale';
export const localeCookieName = 'passi_locale';

export const localeOptions = [
  { code: 'en', label: 'English' },
  { code: 'et', label: 'Eesti' },
  { code: 'ru', label: 'Русский' },
  { code: 'de', label: 'Deutsch' },
  { code: 'fr', label: 'Français' },
  { code: 'es', label: 'Español' }
];

export function getSupportedLocale(value) {
  if (typeof value !== 'string') return null;

  const locale = value.trim().toLowerCase().split(/[-_]/)[0];
  return supportedLocales.includes(locale) ? locale : null;
}

function readLocaleCookie() {
  if (typeof document === 'undefined' || typeof document.cookie !== 'string') return null;
  for (const part of document.cookie.split(';')) {
    const idx = part.indexOf('=');
    if (idx <= 0) continue;
    if (part.slice(0, idx).trim() === localeCookieName) {
      return getSupportedLocale(decodeURIComponent(part.slice(idx + 1).trim()));
    }
  }
  return null;
}

function writeLocaleCookie(locale) {
  if (typeof document === 'undefined') return;
  try {
    const host = typeof location !== 'undefined' ? location.hostname.toLowerCase() : '';
    const isPassi = host === 'passi.cloud' || host.endsWith('.passi.cloud');
    const domain = isPassi ? '; Domain=.passi.cloud; Secure' : '';
    document.cookie = `${localeCookieName}=${encodeURIComponent(locale)}; Path=/; Max-Age=31536000; SameSite=Lax${domain}`;
  } catch {
    // Ignore cookie errors in restricted contexts.
  }
}

export function detectLocale({ storage = globalThis.localStorage, navigator = globalThis.navigator } = {}) {
  const fromCookie = readLocaleCookie();
  if (fromCookie) return fromCookie;

  try {
    const storedLocale = getSupportedLocale(storage?.getItem(localeStorageKey));
    if (storedLocale) return storedLocale;
  } catch {
    // Storage can be unavailable in private or restricted browser contexts.
  }

  const browserLocales = navigator?.languages?.length
    ? navigator.languages
    : [navigator?.language];

  for (const browserLocale of browserLocales) {
    const locale = getSupportedLocale(browserLocale);
    if (locale) return locale;
  }

  return fallbackLocale;
}

export function persistLocale(value, storage = globalThis.localStorage) {
  const locale = getSupportedLocale(value) || fallbackLocale;
  writeLocaleCookie(locale);

  try {
    storage?.setItem(localeStorageKey, locale);
  } catch {
    // Keep the selected language for this session even when storage is unavailable.
  }

  return locale;
}
