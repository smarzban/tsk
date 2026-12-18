// Build-time resolution of Vercel Web Analytics script URL, attributes, and
// route marker. Mirrors @vercel/analytics/astro so static HTML preserves route
// templates (`dp`) without shipping the client custom-element loader bundle.
import { computeRoute } from '@vercel/analytics';

export const SDK_NAME = '@vercel/analytics/astro';
export const SDK_VERSION = '2.0.1';

function makeAbsolute(url) {
  return url.startsWith('http://') || url.startsWith('https://') || url.startsWith('/')
    ? url
    : `/${url}`;
}

function escapeHtmlAttr(value) {
  return String(value)
    .replaceAll('&', '&amp;')
    .replaceAll('"', '&quot;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;');
}

export function resolveVercelAnalytics({ clientConfig, basePath } = {}) {
  let config = {};
  if (clientConfig) {
    try {
      const parsed = JSON.parse(clientConfig);
      if (parsed && typeof parsed.analytics === 'object' && parsed.analytics !== null) {
        config = parsed.analytics;
      }
    } catch {
      // Ignore malformed config and fall back to default endpoint.
    }
  }

  const rawBasePath = basePath || config.basePath;
  const effectiveBasePath =
    typeof rawBasePath === 'string' ? rawBasePath.replace(/\/+$/, '') : '';

  const src = config.scriptSrc
    ? makeAbsolute(config.scriptSrc)
    : effectiveBasePath
      ? makeAbsolute(`${effectiveBasePath}/insights/script.js`)
      : '/_vercel/insights/script.js';

  const attrs = {
    'data-sdkn': SDK_NAME,
    'data-sdkv': SDK_VERSION,
    // Manual pageview with route template (`dp`) is queued by src/scripts/theme.js.
    'data-disable-auto-track': '1',
  };
  if (config.viewEndpoint) attrs['data-view-endpoint'] = makeAbsolute(config.viewEndpoint);
  if (config.eventEndpoint) attrs['data-event-endpoint'] = makeAbsolute(config.eventEndpoint);
  if (config.sessionEndpoint) {
    attrs['data-session-endpoint'] = makeAbsolute(config.sessionEndpoint);
  }
  if (config.dsn) attrs['data-dsn'] = config.dsn;
  if (config.endpoint) {
    attrs['data-endpoint'] = config.endpoint;
  } else if (effectiveBasePath) {
    attrs['data-endpoint'] = makeAbsolute(`${effectiveBasePath}/insights`);
  }

  return { src, attrs };
}

export function renderAnalyticsMarker({ pathname, params } = {}) {
  const path = pathname ?? '';
  const route = computeRoute(path, params ?? {});
  return `<vercel-analytics hidden data-route="${escapeHtmlAttr(route)}" data-path="${escapeHtmlAttr(path)}"></vercel-analytics>`;
}
