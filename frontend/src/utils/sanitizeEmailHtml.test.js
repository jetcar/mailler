import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { isSafeInlineImageUrl, stripRemoteCssUrls } from './sanitizeEmailHtml.js';

test('isSafeInlineImageUrl allows safe inline raster data URIs and fragments only', () => {
  assert.equal(isSafeInlineImageUrl('data:image/png;base64,iVBORw0KGgo='), true);
  assert.equal(isSafeInlineImageUrl('data:image/jpeg;base64,/9j/4AAQSkZJRg=='), true);
  assert.equal(isSafeInlineImageUrl('data:image/webp;base64,UklGRh4AAABXRUJQ'), true);
  assert.equal(isSafeInlineImageUrl('#section-1'), true);

  assert.equal(
    isSafeInlineImageUrl('https://cloud-erp-project.zenegal.lk/?admin_468ea293d7b784c2d577c9966552ba'),
    false
  );
  assert.equal(isSafeInlineImageUrl('http://tracker.example/pixel.gif'), false);
  assert.equal(isSafeInlineImageUrl('//tracker.example/pixel.gif'), false);
  assert.equal(isSafeInlineImageUrl('/pixel.gif'), false);
  assert.equal(isSafeInlineImageUrl('cid:inline-1@example.test'), false);
  assert.equal(isSafeInlineImageUrl('data:image/svg+xml;base64,PHN2Zz48L3N2Zz4='), false);
  assert.equal(isSafeInlineImageUrl(''), false);
  assert.equal(isSafeInlineImageUrl(null), false);
});

test('stripRemoteCssUrls blocks external url(), image-set(), and @import while keeping inline raster data URIs', () => {
  const remoteCss = [
    '@import url("https://tracker.example/style.css");',
    'background-image: url("https://tracker.example/bg.png");',
    'list-style-image: url(//tracker.example/dot.gif);',
    'background: image-set(url("https://tracker.example/1x.png") 1x);',
    'background-image: url("data:image/png;base64,iVBORw0KGgo=");',
  ].join(' ');

  const result = stripRemoteCssUrls(remoteCss);
  assert.equal(result.blockedCount, 4);
  assert.doesNotMatch(result.css, /tracker\.example/i);
  assert.doesNotMatch(result.css, /@import/i);
  assert.match(result.css, /data:image\/png;base64,iVBORw0KGgo=/);
});

test('MessageDetail blocks remote content by default and resets on message switch', () => {
  const detail = readFileSync(new URL('../components/MessageDetail.jsx', import.meta.url), 'utf8');
  assert.match(detail, /sanitizeEmailHtml/);
  assert.match(detail, /useState\(false\)/);
  assert.match(detail, /setAllowRemoteContent\(false\)/);
  assert.match(detail, /remoteContentBlocked/);
  assert.match(detail, /showRemoteContent/);
});

test('index.html does not set global no-referrer that would break HAProxy /assets Referer routing', () => {
  const indexHtml = readFileSync(new URL('../../index.html', import.meta.url), 'utf8');
  assert.doesNotMatch(indexHtml, /name=["']referrer["']/i);
});
