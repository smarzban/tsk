// Build-time resolution of Vercel Web Analytics script URL and data attributes.
// Mirrors @vercel/analytics loadProps() so the static HTML loads the insights
// script directly without shipping the client custom-element loader bundle.
export const SDK_NAME = '@vercel/analytics/astro';
export const SDK_VERSION = '2.0.1';

function makeAbsolute(url) {
  return url.startsWith('http://') || url.startsWith('https://') || url.startsWith('/')
    ? url
    : `/${url}`;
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
  };
  if (config.disableAutoTrack) attrs['data-disable-auto-track'] = '1';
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
