import React, { useMemo, useState, useEffect } from 'react';
import { useParams, useNavigate, useSearchParams, useOutletContext } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { messagesAPI } from '../services/api';
import { logger } from '../utils/logger';
import { sanitizeEmailHtml } from '../utils/sanitizeEmailHtml';

export default function MessageDetail() {
    const { i18n, t } = useTranslation();
    const { messageId } = useParams();
    const navigate = useNavigate();
    const [searchParams] = useSearchParams();
    const { messages, onDeleteMessage, onMarkRead } = useOutletContext();
    const numericMessageId = Number.parseInt(messageId, 10);
    const [message, setMessage] = useState(() => messages.find(m => m.id === numericMessageId) || null);
    const [allowRemoteContent, setAllowRemoteContent] = useState(false);

    useEffect(() => {
        setAllowRemoteContent(false);
    }, [numericMessageId]);

    useEffect(() => {
        // Show cached message immediately, then fetch full body
        const cached = messages.find(m => m.id === numericMessageId);
        if (cached) setMessage(cached);

        messagesAPI.get(numericMessageId).then(res => {
            const nextMessage = res.data.message;
            const shouldMarkRead = Boolean(cached && !cached.is_read) || !nextMessage.is_read;

            setMessage(nextMessage);

            if (shouldMarkRead) {
                onMarkRead(numericMessageId);
            }
        }).catch(err => logger.error('Failed to load message', { error: err }));
    }, [messageId, messages, numericMessageId, onMarkRead]);

    const { html: sanitizedBodyHtml, blockedCount } = useMemo(() => {
        if (!message?.body_html) {
            return { html: '', blockedCount: 0 };
        }

        return sanitizeEmailHtml(message.body_html, { allowRemoteContent });
    }, [message?.body_html, allowRemoteContent]);

    const handleBack = () => {
        const folder = searchParams.get('folder');
        const page = searchParams.get('page');
        const params = new URLSearchParams();
        if (folder) params.set('folder', folder);
        if (page) params.set('page', page);
        navigate(`/inbox${params.toString() ? '?' + params.toString() : ''}`);
    };

    const handleDelete = async () => {
        if (!confirm(t('messages.deleteConfirm'))) return;
        await onDeleteMessage(numericMessageId);
        handleBack();
    };

    if (!message) {
        return <div style={styles.placeholder}>{t('messages.loading')}</div>;
    }

    return (
        <div style={styles.container}>
            <div style={styles.toolbar}>
                <button style={styles.backBtn} onClick={handleBack}>← {t('messages.backToList')}</button>
                <button style={styles.deleteBtn} onClick={handleDelete}>🗑️ {t('messages.delete')}</button>
            </div>
            <h2 style={styles.subject}>{message.subject}</h2>
            <div style={styles.meta}>
                <div><strong>{t('messages.from')}</strong> {message.from_address}</div>
                <div><strong>{t('messages.to')}</strong> {message.to_addresses}</div>
                {message.cc_addresses && <div><strong>{t('messages.cc')}</strong> {message.cc_addresses}</div>}
                <div><strong>{t('messages.date')}</strong> {new Date(message.received_date).toLocaleString(i18n.resolvedLanguage)}</div>
            </div>
            {blockedCount > 0 && !allowRemoteContent && (
                <div style={styles.remoteBanner} role="status">
                    <span>🛡️ {t('messages.remoteContentBlocked', { count: blockedCount })}</span>
                    <button
                        type="button"
                        style={styles.remoteBannerBtn}
                        onClick={() => setAllowRemoteContent(true)}
                    >
                        {t('messages.showRemoteContent')}
                    </button>
                </div>
            )}
            <hr />
            <div style={styles.body}>
                {sanitizedBodyHtml
                    ? <div dangerouslySetInnerHTML={{ __html: sanitizedBodyHtml }} />
                    : <pre style={styles.bodyText}>{message.body_text}</pre>
                }
            </div>
        </div>
    );
}

const styles = {
    container: { padding: '2rem', overflowY: 'auto', height: '100%', boxSizing: 'border-box', backgroundColor: 'var(--bg-app)' },
    toolbar: { display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: '1rem', paddingBottom: '1rem', borderBottom: '1px solid var(--border-soft)' },
    backBtn: { backgroundColor: 'var(--bg-surface)', color: 'var(--accent)', border: '1px solid var(--border-soft)', padding: '0.5rem 1rem', borderRadius: '8px', cursor: 'pointer' },
    deleteBtn: { backgroundColor: 'var(--danger)', color: 'var(--text-on-accent)', border: '1px solid var(--danger)', padding: '0.5rem 1rem', borderRadius: '8px', cursor: 'pointer' },
    subject: { margin: '0 0 1rem 0', fontSize: '1.4rem', color: 'var(--text-strong)' },
    meta: { backgroundColor: 'var(--bg-surface-soft)', padding: '1rem', borderRadius: '12px', marginBottom: '1rem', fontSize: '0.9rem', lineHeight: '1.8', border: '1px solid var(--border-soft)', color: 'var(--text-body)' },
    remoteBanner: { display: 'flex', flexWrap: 'wrap', justifyContent: 'space-between', alignItems: 'center', gap: '0.75rem', backgroundColor: 'var(--bg-surface-soft)', border: '1px solid var(--border-soft)', borderRadius: '10px', padding: '0.65rem 1rem', marginBottom: '1rem', fontSize: '0.9rem', color: 'var(--text-body)' },
    remoteBannerBtn: { backgroundColor: 'var(--bg-surface)', color: 'var(--accent)', border: '1px solid var(--accent)', padding: '0.35rem 0.85rem', borderRadius: '8px', cursor: 'pointer', fontSize: '0.85rem', fontWeight: '500' },
    body: { lineHeight: '1.6', color: 'var(--text-body)' },
    bodyText: { whiteSpace: 'pre-wrap', fontFamily: 'inherit', color: 'var(--text-body)' },
    placeholder: { display: 'flex', alignItems: 'center', justifyContent: 'center', height: '100%', color: 'var(--text-muted)', fontSize: '1.1rem' }
};
