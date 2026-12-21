/**
 * Pure helpers shared by DocsSearch.astro and unit tests.
 */

export function decodeEntities(str) {
  return str
    .replace(/&#x([0-9a-f]+);/gi, (_, h) => String.fromCodePoint(parseInt(h, 16)))
    .replace(/&#(\d+);/g, (_, d) => String.fromCodePoint(Number(d)))
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&quot;/g, '"')
    .replace(/&apos;/g, "'")
    .replace(/&amp;/g, '&');
}

export function safeUrl(url) {
  if (
    typeof url !== 'string' ||
    !url.startsWith('/') ||
    /^\/[\\/]/.test(url) ||
    /[\x00-\x1f\x7f]/.test(url)
  ) {
    return '/';
  }
  try {
    if (new URL(url, 'https://tsk.invalid').origin !== 'https://tsk.invalid') {
      return '/';
    }
  } catch {
    return '/';
  }
  return url.replace(/\/index\.html(#.*)?$/, '/$1');
}

export function parseExcerptTokens(html) {
  if (!html) return [];
  const tokens = [];
  const re = /<mark>([\s\S]*?)<\/mark>/g;
  let last = 0;
  let match;
  while ((match = re.exec(html))) {
    if (match.index > last) {
      tokens.push({ mark: false, text: decodeEntities(html.slice(last, match.index)) });
    }
    tokens.push({ mark: true, text: decodeEntities(match[1]) });
    last = re.lastIndex;
  }
  if (last < html.length) {
    tokens.push({ mark: false, text: decodeEntities(html.slice(last)) });
  }
  return tokens;
}

export function filterSubResults(subResults, pageUrl, limit = 3) {
  const safePageUrl = safeUrl(pageUrl);
  const out = [];
  for (const sub of subResults || []) {
    const url = safeUrl(sub?.url);
    if (url === safePageUrl || url === `${safePageUrl}#_top`) continue;
    out.push({ ...sub, url });
    if (out.length >= limit) break;
  }
  return out;
}
