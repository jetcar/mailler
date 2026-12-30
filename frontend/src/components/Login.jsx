import React, { useState, useEffect } from 'react';
import { useNavigate } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { authAPI } from '../services/api';
import { buildAppPath } from '../config/appPaths';
import { logger } from '../utils/logger';

const SSO_TRIED_KEY = 'passi_mailer_sso_tried';

export default function Login() {
  const { t } = useTranslation();
  const [loading, setLoading] = useState(true);
  const [rememberFor30Days, setRememberFor30Days] = useState(true);
  const [ssoDenied, setSsoDenied] = useState(false);
  const navigate = useNavigate();

  useEffect(() => {
    checkAuth();
  }, []);

  const checkAuth = async () => {
    try {
      let authenticated = false;
      try {
        const response = await authAPI.getMe();
        authenticated = Boolean(response.data?.authenticated);
      } catch (err) {
        if (err?.response?.status !== 401) {
          throw err;
        }
      }
      if (authenticated) {
        try {
          sessionStorage.removeItem(SSO_TRIED_KEY);
        } catch {
          // ignore storage errors
        }
        logger.info('Authenticated user returned to login page; redirecting to inbox');
        navigate('/inbox', { replace: true });
        return;
      }
      const params = new URLSearchParams(window.location.search);
      const ssoParam = params.get('sso');
      if (ssoParam === 'denied') {
        setSsoDenied(true);
      } else if (ssoParam !== 'none') {
        let alreadyTried = false;
        try {
          alreadyTried = sessionStorage.getItem(SSO_TRIED_KEY) === '1';
        } catch {
          alreadyTried = false;
        }
        if (!alreadyTried) {
          const ssoRes = await fetch('/openidc/api/sso-status', {
            credentials: 'include',
            cache: 'no-store'
          }).catch(() => null);
          if (ssoRes && ssoRes.ok) {
            const sso = await ssoRes.json().catch(() => null);
            if (sso?.authenticated === true) {
              try {
                sessionStorage.setItem(SSO_TRIED_KEY, '1');
              } catch {
                // ignore storage errors
              }
              window.location.assign(buildAppPath('/auth/login?rememberFor30Days=true&prompt=none'));
              return;
            }
          }
        }
      }
    } catch (error) {
      logger.error('Auth check failed', { error });
    } finally {
      setLoading(false);
    }
  };

  const handleLogin = () => {
    try {
      sessionStorage.removeItem(SSO_TRIED_KEY);
    } catch {
      // ignore storage errors
    }
    authAPI.login(rememberFor30Days);
  };

  if (loading) {
    return (
      <div style={styles.container}>
        <div style={styles.card}>
          <p>{t('common.loading')}</p>
        </div>
      </div>
    );
  }

  return (
    <div style={styles.container}>
      <div style={styles.card}>
        <h1 style={styles.title}>📧 Mailler</h1>
        <p style={styles.subtitle}>{t('login.subtitle')}</p>
        {ssoDenied && (
          <p style={styles.denied} role="alert">
            Mail access is not enabled for this Passi account.
          </p>
        )}
        <label style={styles.remember}>
          <input type="checkbox" checked={rememberFor30Days} onChange={(event) => setRememberFor30Days(event.target.checked)} />
          Remember me for 30 days
        </label>
        <button style={styles.button} onClick={handleLogin}>
          {t('login.action')}
        </button>
      </div>
    </div>
  );
}

const styles = {
  container: {
    display: 'flex',
    justifyContent: 'center',
    alignItems: 'center',
    minHeight: 'calc(100vh - 48px)',
    background: 'radial-gradient(circle at top, var(--bg-accent-soft), var(--bg-app) 45%)'
  },
  card: {
    backgroundColor: 'var(--bg-surface)',
    padding: '3rem',
    borderRadius: '12px',
    boxShadow: 'var(--shadow-card)',
    textAlign: 'center',
    maxWidth: '400px',
    border: '1px solid var(--border-soft)'
  },
  title: {
    fontSize: '2.5rem',
    margin: '0 0 1rem 0',
    color: 'var(--text-strong)'
  },
  subtitle: {
    fontSize: '1.1rem',
    color: 'var(--text-muted)',
    marginBottom: '2rem'
  },
  button: {
    backgroundColor: 'var(--accent)',
    color: 'var(--text-on-accent)',
    border: '1px solid var(--accent)',
    padding: '0.75rem 2rem',
    fontSize: '1rem',
    borderRadius: '8px',
    cursor: 'pointer',
    transition: 'background-color 0.2s, border-color 0.2s'
  },
  remember: {
    display: 'flex',
    alignItems: 'center',
    justifyContent: 'center',
    gap: '0.5rem',
    marginBottom: '1rem',
    color: 'var(--text-muted)',
    fontSize: '0.95rem'
  },
  denied: {
    color: '#c92a2a',
    fontSize: '0.9rem',
    marginBottom: '1rem'
  }
};
