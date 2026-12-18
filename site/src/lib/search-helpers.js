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
