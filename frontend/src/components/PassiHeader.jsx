import React, { useEffect, useState } from 'react';
import { useLocation } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { authAPI } from '../services/api';
import { changeLocale } from '../i18n/index.js';
import { fallbackLocale, getSupportedLocale, localeOptions } from '../i18n/locale.js';

const HEADER_AUTH_LABELS = {
  en: { login: 'Sign in', logout: 'Sign out' },
  et: { login: 'Logi sisse', logout: 'Logi välja' },
  ru: { login: 'Войти', logout: 'Выйти' },
  de: { login: 'Anmelden', logout: 'Abmelden' },
  fr: { login: 'Connexion', logout: 'Déconnexion' },
  es: { login: 'Iniciar sesión', logout: 'Cerrar sesión' }
};

function submitGlobalLogout(returnUrl) {
  try {
    sessionStorage.removeItem('passi_mailer_sso_tried');
    sessionStorage.removeItem('passi_web_sso_tried');
  } catch {
    // ignore storage errors
  }
  const form = document.createElement('form');
  form.method = 'POST';
  form.action = '/openidc/slo';
  const input = document.createElement('input');
  input.type = 'hidden';
  input.name = 'return_url';
  input.value = returnUrl;
  form.appendChild(input);
  document.body.appendChild(form);
  form.submit();
}

export default function PassiHeader() {
  const { i18n, t } = useTranslation();
  const location = useLocation();
  const [authState, setAuthState] = useState({ checked: false, authenticated: false, email: null });
  const [isAdmin, setIsAdmin] = useState(false);
  const [mobileOpen, setMobileOpen] = useState(false);

  const locale = getSupportedLocale(i18n.resolvedLanguage || i18n.language) || fallbackLocale;

  useEffect(() => {
    fetch('/api/analytics/session', { cache: 'no-store', credentials: 'same-origin' })
      .then((r) => (r.ok ? r.json() : null))
      .then((d) => setIsAdmin(Boolean(d?.isAdmin)))
      .catch(() => {});
  }, []);

  useEffect(() => {
    try {
      if (typeof navigator !== 'undefined' && navigator.sendBeacon) {
        const body = JSON.stringify({
          app: 'mail',
          path: window.location.pathname || '/mailler',
          referrer: document.referrer || null,
        });
        navigator.sendBeacon('/api/analytics/collect', new Blob([body], { type: 'application/json' }));
      }
    } catch {
      // ignore beacon errors
    }
  }, [location.pathname]);

  useEffect(() => {
    let cancelled = false;
    authAPI
      .getMe()
      .then((res) => {
        if (!cancelled) {
          setAuthState({
            checked: true,
            authenticated: Boolean(res.data?.authenticated),
            email: res.data?.user?.email || null
          });
        }
      })
      .catch(() => {
        if (!cancelled) {
          setAuthState({ checked: true, authenticated: false, email: null });
        }
      });
    return () => {
      cancelled = true;
    };
  }, [location.pathname]);

  const handleLogout = () => {
    submitGlobalLogout('/mailler/');
  };

  return (
    <header className="passi-eco-bar" aria-label="Passi Ecosystem">
      <div className="passi-eco-inner">
        <div className="passi-eco-left">
          <a href="/" className="passi-eco-brand">
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <path d="M12 10a2 2 0 0 0-2 2c0 1.02-.1 2.51-.26 4" />
              <path d="M14 13.12c0 2.38 0 6.38-1 8.88" />
              <path d="M17.29 21.02c.12-.6.43-2.3.5-3.02" />
              <path d="M2 12a10 10 0 0 1 18-6" />
              <path d="M2 16h.01" />
              <path d="M21.8 16c.2-2 .131-5.354 0-6" />
              <path d="M5 19.5C5.5 18 6 15 6 12a6 6 0 0 1 .34-2" />
              <path d="M8.65 22c.21-.66.45-1.32.57-2" />
              <path d="M9 6.8a6 6 0 0 1 9 5.2v2" />
            </svg>
            <span>Passi</span>
          </a>
          <nav className={`passi-eco-nav${mobileOpen ? ' open' : ''}`} aria-label="Passi Services">
            <a href="/" className="passi-eco-link">
              <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" /><path d="m9 12 2 2 4-4" /></svg>
              <span>Passi</span>
            </a>
            <a href="/smart-home" className="passi-eco-link">
              <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="m3 9 9-7 9 7v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" /><polyline points="9 22 9 12 15 12 15 22" /></svg>
              <span>SmartHome</span>
            </a>
            <a href="https://finance.passi.cloud/" className="passi-eco-link">
              <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M19 7V4a1 1 0 0 0-1-1H5a2 2 0 0 0 0 4h15a1 1 0 0 1 1 1v4h-3a2 2 0 0 0 0 4h3a1 1 0 0 0 1-1v-2a1 1 0 0 0-1-1" /><path d="M3 5v14a2 2 0 0 0 2 2h15a1 1 0 0 0 1-1v-4" /></svg>
              <span>Finance</span>
            </a>
            <a href="/webmail" className="passi-eco-link active" aria-current="page">
              <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><rect width="20" height="16" x="2" y="4" rx="2" /><path d="m22 7-8.97 5.7a1.94 1.94 0 0 1-2.06 0L2 7" /></svg>
              <span>Mail</span>
            </a>
            {isAdmin && (
              <a href="/analytics" className="passi-eco-link">
                <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><line x1="18" y1="20" x2="18" y2="10" /><line x1="12" y1="20" x2="12" y2="4" /><line x1="6" y1="20" x2="6" y2="14" /></svg>
                <span>Analytics</span>
              </a>
            )}
          </nav>
        </div>

        <div className="passi-eco-right">
          {authState.email && <span className="passi-eco-user">{authState.email}</span>}
          <select
            className="passi-eco-select"
            aria-label={t('language.label')}
            value={locale}
            onChange={(event) => void changeLocale(event.target.value)}
          >
            {localeOptions.map((option) => (
              <option key={option.code} value={option.code}>
                {option.label}
              </option>
            ))}
          </select>
          {authState.checked && (
            authState.authenticated ? (
              <button type="button" className="passi-eco-auth" onClick={handleLogout}>
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4" /><polyline points="16 17 21 12 16 7" /><line x1="21" y1="12" x2="9" y2="12" /></svg>
                <span>{(HEADER_AUTH_LABELS[locale] || HEADER_AUTH_LABELS.en).logout}</span>
              </button>
            ) : (
              <button type="button" className="passi-eco-auth" onClick={() => authAPI.login(true)}>
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M15 3h4a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-4" /><polyline points="10 17 15 12 10 7" /><line x1="15" y1="12" x2="3" y2="12" /></svg>
                <span>{(HEADER_AUTH_LABELS[locale] || HEADER_AUTH_LABELS.en).login}</span>
              </button>
            )
          )}
          <button
            type="button"
            className="passi-eco-toggle"
            aria-expanded={mobileOpen}
            aria-label="Toggle navigation"
            onClick={() => setMobileOpen((prev) => !prev)}
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              {mobileOpen ? (
                <>
                  <line x1="18" y1="6" x2="6" y2="18" />
                  <line x1="6" y1="6" x2="18" y2="18" />
                </>
              ) : (
                <>
                  <line x1="3" y1="6" x2="21" y2="6" />
                  <line x1="3" y1="12" x2="21" y2="12" />
                  <line x1="3" y1="18" x2="21" y2="18" />
                </>
              )}
            </svg>
          </button>
        </div>
      </div>
    </header>
  );
}
