import DOMPurify from 'dompurify';

const SAFE_DATA_IMAGE_RE = /^data:image\/(?:png|jpe?g|gif|webp|avif|bmp|x-icon);base64,[a-z0-9+/=]+$/i;
const CSS_IMPORT_RE = /@import\b[^;]*(?:;|$)/gi;
const CSS_IMAGE_SET_RE = /(?:-webkit-)?image-set\s*\([^)]*\)/gi;
const CSS_URL_RE = /url\(\s*(?:"([^"]*)"|'([^']*)'|([^)"'\s]+))\s*\)/gi;
const QUOTED_STR_RE = /"([^"]*)"|'([^']*)'/g;

const FORBID_TAGS = [
  'link',
  'meta',
  'base',
  'iframe',
  'frame',
  'frameset',
  'object',
  'embed',
  'applet',
  'audio',
  'video',
  'source',
  'track',
  'form',
  'input',
  'button',
  'svg',
  'math',
];

const FORBID_ATTR = ['ping', 'dynsrc', 'lowsrc'];
const ADD_ATTR = ['target', 'rel', 'referrerpolicy', 'loading', 'hidden'];

export function isSafeInlineImageUrl(rawUrl) {
  if (typeof rawUrl !== 'string') {
    return false;
  }
  const normalized = rawUrl.replace(/[\u0000-\u0020]+/g, '');
  if (!normalized) {
    return false;
  }
  if (normalized.startsWith('#')) {
    return true;
  }
  return SAFE_DATA_IMAGE_RE.test(normalized);
}

export function stripRemoteCssUrls(cssText) {
  if (typeof cssText !== 'string' || !cssText) {
    return { css: '', blockedCount: 0 };
  }
  let blockedCount = 0;

  let css = cssText.replace(CSS_IMPORT_RE, () => {
    blockedCount += 1;
    return '';
  });

  css = css.replace(CSS_IMAGE_SET_RE, (match) => {
    let hasRemote = false;
    match.replace(CSS_URL_RE, (_m, d1, d2, d3) => {
      const url = d1 ?? d2 ?? d3 ?? '';
      if (!isSafeInlineImageUrl(url)) {
        hasRemote = true;
      }
      return '';
    });
    match.replace(QUOTED_STR_RE, (_m, d1, d2) => {
      const url = d1 ?? d2 ?? '';
      if (url && !isSafeInlineImageUrl(url)) {
        hasRemote = true;
      }
      return '';
    });
    if (hasRemote) {
      blockedCount += 1;
      return 'none';
    }
    return match;
  });

  css = css.replace(CSS_URL_RE, (match, d1, d2, d3) => {
    const url = d1 ?? d2 ?? d3 ?? '';
    if (!isSafeInlineImageUrl(url)) {
      blockedCount += 1;
      return 'none';
    }
    return match;
  });

  return { css, blockedCount };
}

export function sanitizeEmailHtml(html, { allowRemoteContent = false } = {}) {
  if (typeof html !== 'string' || !html) {
    return { html: '', blockedCount: 0 };
  }

  let blockedCount = 0;

  try {
    DOMPurify.addHook('uponSanitizeElement', (node) => {
      if (node?.tagName === 'STYLE') {
        const text = node.textContent || '';
        if (!allowRemoteContent) {
          const result = stripRemoteCssUrls(text);
          blockedCount += result.blockedCount;
          node.textContent = result.css;
        } else {
          node.textContent = text.replace(CSS_IMPORT_RE, '');
        }
      }
    });

    DOMPurify.addHook('uponSanitizeAttribute', (node, data) => {
      const attrName = (data.attrName || '').toLowerCase();
      if (allowRemoteContent || !data.attrValue) {
        return;
      }

      if (attrName === 'style') {
        const result = stripRemoteCssUrls(data.attrValue);
        if (result.blockedCount > 0) {
          blockedCount += result.blockedCount;
          data.attrValue = result.css;
        }
        return;
      }

      if (attrName === 'srcset') {
        const urls = data.attrValue
          .split(',')
          .map((entry) => entry.trim().split(/\s+/)[0])
          .filter(Boolean);
        if (urls.some((url) => !isSafeInlineImageUrl(url))) {
          data.keepAttr = false;
          blockedCount += 1;
        }
        return;
      }

      if (attrName === 'src' || attrName === 'poster' || attrName === 'background') {
        if (!isSafeInlineImageUrl(data.attrValue)) {
          data.keepAttr = false;
          blockedCount += 1;
          if (node?.tagName === 'IMG') {
            node.setAttribute('data-remote-blocked', '1');
          }
        }
      }
    });

    DOMPurify.addHook('afterSanitizeAttributes', (node) => {
      if (node?.tagName === 'A' || node?.tagName === 'AREA') {
        node.removeAttribute('ping');
        if (node.hasAttribute('href')) {
          node.setAttribute('target', '_blank');
          node.setAttribute('rel', 'noopener noreferrer');
          node.setAttribute('referrerpolicy', 'no-referrer');
        }
      }

      if (node?.tagName === 'IMG') {
        node.setAttribute('referrerpolicy', 'no-referrer');
        node.setAttribute('loading', 'lazy');
        if (!allowRemoteContent && node.getAttribute('data-remote-blocked') === '1') {
          node.setAttribute('hidden', '');
          const existingStyle = node.getAttribute('style') || '';
          node.setAttribute('style', `${existingStyle}${existingStyle && !existingStyle.trim().endsWith(';') ? ';' : ''}display:none;`);
          node.removeAttribute('data-remote-blocked');
        }
      }
    });

    const sanitized = DOMPurify.sanitize(html, {
      USE_PROFILES: { html: true },
      FORBID_TAGS,
      FORBID_ATTR,
      ADD_ATTR,
    });

    return { html: sanitized, blockedCount };
  } finally {
    DOMPurify.removeAllHooks();
  }
}
