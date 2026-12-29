import React, { useEffect, useState } from 'react';
import { useLocation, useNavigate } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { authAPI } from '../services/api';
import { changeLocale } from '../i18n/index.js';
import { fallbackLocale, getSupportedLocale, supportedLocales } from '../i18n/locale.js';

export default function PassiHeader() {
  const { i18n, t } = useTranslation();
  const location = useLocation();
  const navigate = useNavigate();
  const [authState, setAuthState] = useState({ checked: false, authenticated: false, email: null });
  const [isAdmin, setIsAdmin] = useState(false);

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

  const handleLogout = async () => {
    try {
      await authAPI.logout();
    } catch {
      // Ignore logout transport errors and return to login screen
    } finally {
      setAuthState({ checked: true, authenticated: false, email: null });
      navigate('/', { replace: true });
    }
  };

  return (
    <header className="passi-eco-bar" aria-label="Passi Ecosystem">
      <div className="passi-eco-left">
        <a href="https://passi.cloud/" className="passi-eco-brand">
          <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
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
        <nav className="passi-eco-nav" aria-label="Passi Services">
          <a href="https://passi.cloud/" className="passi-eco-link">Passi</a>
          <a href="https://passi.cloud/smart-home" className="passi-eco-link">SmartHome</a>
          <a href="https://finance.passi.cloud/" className="passi-eco-link">Finance</a>
          <a href="/webmail" className="passi-eco-link active" aria-current="page">Mail</a>
          {isAdmin && <a href="/analytics" className="passi-eco-link">Analytics</a>}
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
          {supportedLocales.map((option) => (
            <option key={option} value={option}>
              {t(`language.names.${option}`)}
            </option>
          ))}
        </select>
        {authState.checked && (
          authState.authenticated ? (
            <button type="button" className="passi-eco-auth" onClick={handleLogout}>
              {t('inbox.logout')}
            </button>
          ) : (
            <button type="button" className="passi-eco-auth" onClick={() => authAPI.login(true)}>
              Passi SSO
            </button>
          )
        )}
      </div>
    </header>
  );
}
