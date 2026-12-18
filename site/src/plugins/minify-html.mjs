import { readdir, readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const RAW_TAGS = new Set(['script', 'style', 'textarea', 'title']);
const PRESERVE_TAGS = new Set(['pre', 'code', 'textarea', 'template']);
const SVG_TEXT_TAGS = new Set(['text', 'tspan', 'textpath']);
const VOID_TAGS = new Set([
  'area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input',
  'link', 'meta', 'param', 'source', 'track', 'wbr',
]);

// Structural/block tags whose adjacent inter-tag whitespace is collapsed by HTML/CSS.
// Inline elements (a, span, b, strong, em, code, kbd, button, svg, input, textarea, etc.)
// are intentionally excluded so spaces between inline elements or text are never dropped.
const BLOCK_TAGS = new Set([
  'html', 'head', 'body', 'meta', 'link', 'title', 'base', 'style', 'script', 'noscript', 'template',
  'header', 'footer', 'main', 'section', 'nav', 'aside', 'article', 'address', 'hgroup', 'search',
  'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'p', 'div', 'blockquote', 'figure', 'figcaption', 'hr', 'br',
  'pre', 'form', 'fieldset', 'legend', 'details', 'summary', 'dialog',
  'ul', 'ol', 'li', 'dl', 'dt', 'dd', 'menu',
  'table', 'caption', 'colgroup', 'col', 'thead', 'tbody', 'tfoot', 'tr', 'th', 'td',
]);

const RAW_BLOCK_TAGS = new Set(['script', 'style', 'title']);

function isAsciiWs(code) {
  return code === 32 || code === 9 || code === 10 || code === 13 || code === 12;
}

function isAsciiLetter(code) {
  return (code >= 65 && code <= 90) || (code >= 97 && code <= 122);
}

function isTagNameChar(code) {
  return (
    isAsciiLetter(code) ||
    (code >= 48 && code <= 57) ||
    code === 45 || // -
    code === 58    // :
  );
}

function scanOpenTag(html, start, nameEnd) {
  const len = html.length;
  let j = nameEnd;
  let selfClosing = false;
  let hasScreenClass = false;

  while (j < len) {
    while (j < len && isAsciiWs(html.charCodeAt(j))) j++;
    if (j >= len) break;

    const ch = html.charCodeAt(j);
    if (ch === 62) { // >
      j++;
      break;
    }
    if (ch === 47 && html.charCodeAt(j + 1) === 62) { // />
      selfClosing = true;
      j += 2;
      break;
    }

    const attrStart = j;
    while (j < len) {
      const c = html.charCodeAt(j);
      if (isAsciiWs(c) || c === 61 || c === 62 || c === 47) break;
      j++;
    }
    if (j === attrStart) {
      j++;
      continue;
    }
    const attrName = html.slice(attrStart, j).toLowerCase();

    while (j < len && isAsciiWs(html.charCodeAt(j))) j++;
    let attrVal = '';
    if (j < len && html.charCodeAt(j) === 61) { // =
      j++;
      while (j < len && isAsciiWs(html.charCodeAt(j))) j++;
      if (j < len) {
        const q = html.charCodeAt(j);
        if (q === 34 || q === 39) { // " or '
          j++;
          const valStart = j;
          while (j < len && html.charCodeAt(j) !== q) j++;
          attrVal = html.slice(valStart, j);
          if (j < len) j++;
        } else {
          const valStart = j;
          while (j < len && !isAsciiWs(html.charCodeAt(j)) && html.charCodeAt(j) !== 62) j++;
          attrVal = html.slice(valStart, j);
        }
      }
    }

    if (attrName === 'class' && attrVal) {
      const classes = attrVal.split(/[ \t\r\n\f]+/);
      if (classes.includes('screen')) hasScreenClass = true;
    }
  }

  return { end: j, selfClosing, hasScreenClass };
}

function findRawCloseEnd(html, lower, from, tag) {
  const needle = `</${tag}`;
  let idx = lower.indexOf(needle, from);
  while (idx !== -1) {
    const after = idx + needle.length;
    if (after >= html.length) return html.length;
    const c = html.charCodeAt(after);
    if (c === 62 || c === 47 || isAsciiWs(c)) {
      const gt = html.indexOf('>', after);
      return gt === -1 ? html.length : gt + 1;
    }
    idx = lower.indexOf(needle, after);
  }
  return html.length;
}

function tokenize(html) {
  const tokens = [];
  const len = html.length;
  let lower = null;
  let i = 0;

  while (i < len) {
    const lt = html.indexOf('<', i);
    if (lt === -1) {
      tokens.push({ type: 'text', raw: html.slice(i) });
      break;
    }
    if (lt > i) {
      tokens.push({ type: 'text', raw: html.slice(i, lt) });
      i = lt;
    }

    // Comment: <!-- ... -->
    if (html.startsWith('<!--', i)) {
      let end;
      if (html.startsWith('<!-->', i)) {
        end = i + 5;
      } else if (html.startsWith('<!--->', i)) {
        end = i + 6;
      } else {
        const close = html.indexOf('-->', i + 4);
        end = close === -1 ? len : close + 3;
      }
      tokens.push({ type: 'comment', raw: html.slice(i, end) });
      i = end;
      continue;
    }

    // CDATA section
    if (html.startsWith('<![CDATA[', i)) {
      const close = html.indexOf(']]>', i + 9);
      const end = close === -1 ? len : close + 3;
      tokens.push({ type: 'raw', tag: '#cdata', raw: html.slice(i, end) });
      i = end;
      continue;
    }

    // DOCTYPE or processing instruction
    const nextCode = html.charCodeAt(i + 1);
    if (nextCode === 33 || nextCode === 63) { // ! or ?
      const gt = html.indexOf('>', i + 2);
      const end = gt === -1 ? len : gt + 1;
      tokens.push({ type: 'doctype', raw: html.slice(i, end) });
      i = end;
      continue;
    }

    // Close tag: </tag>
    if (nextCode === 47 && isAsciiLetter(html.charCodeAt(i + 2))) {
      let j = i + 3;
      while (j < len && isTagNameChar(html.charCodeAt(j))) j++;
      const tag = html.slice(i + 2, j).toLowerCase();
      const gt = html.indexOf('>', j);
      const end = gt === -1 ? len : gt + 1;
      tokens.push({ type: 'close', tag, raw: html.slice(i, end) });
      i = end;
      continue;
    }

    // Open tag: <tag ...>
    if (isAsciiLetter(nextCode)) {
      let j = i + 2;
      while (j < len && isTagNameChar(html.charCodeAt(j))) j++;
      const tag = html.slice(i + 1, j).toLowerCase();
      const { end: openEnd, selfClosing, hasScreenClass } = scanOpenTag(html, i, j);

      if (RAW_TAGS.has(tag)) {
        if (lower === null) lower = html.toLowerCase();
        const closeEnd = findRawCloseEnd(html, lower, openEnd, tag);
        tokens.push({ type: 'raw', tag, raw: html.slice(i, closeEnd) });
        i = closeEnd;
        continue;
      }

      tokens.push({
        type: 'open',
        tag,
        raw: html.slice(i, openEnd),
        selfClosing,
        hasScreenClass,
      });
      i = openEnd;
      continue;
    }

    // Literal '<' in text
    const nextLt = html.indexOf('<', i + 1);
    const end = nextLt === -1 ? len : nextLt;
    tokens.push({ type: 'text', raw: html.slice(i, end) });
    i = end;
  }

  return tokens;
}

function isBlockBoundary(tok) {
  if (!tok) return true;
  if (tok.type === 'doctype') return true;
  if (tok.type === 'raw') return RAW_BLOCK_TAGS.has(tok.tag);
  if (tok.type === 'open' || tok.type === 'close') return BLOCK_TAGS.has(tok.tag);
  return false;
}

/**
 * Safely minifies HTML while preserving:
 * - all inline <script>, <style>, <textarea>, and <title> contents verbatim (CSP hashes intact)
 * - all whitespace inside <pre>, <code>, <textarea>, <template>, and `.screen` elements
 * - all spaces separating text from inline elements or separating adjacent inline elements
 * - all attribute quoting verbatim
 */
export function minifyHtml(html) {
  if (typeof html !== 'string' || html.length === 0) return html;

  const rawTokens = tokenize(html);
  const filtered = [];
  const stack = [];
  let preserveDepth = 0;
  let svgDepth = 0;
  let svgTextDepth = 0;

  for (const tok of rawTokens) {
    if (tok.type === 'comment') {
      if (preserveDepth > 0) filtered.push(tok);
      continue;
    }

    if (tok.type === 'open') {
      filtered.push(tok);
      const entersSvg = tok.tag === 'svg';
      const inSvgNow = svgDepth > 0 || entersSvg;
      const isSelfClosed = VOID_TAGS.has(tok.tag) || (inSvgNow && tok.selfClosing);
      if (!isSelfClosed) {
        const isPreserve = PRESERVE_TAGS.has(tok.tag) || tok.hasScreenClass;
        const isSvgText = inSvgNow && SVG_TEXT_TAGS.has(tok.tag);
        stack.push({ tag: tok.tag, isPreserve, isSvg: entersSvg, isSvgText });
        if (isPreserve) preserveDepth++;
        if (entersSvg) svgDepth++;
        if (isSvgText) svgTextDepth++;
      }
      continue;
    }

    if (tok.type === 'close') {
      for (let s = stack.length - 1; s >= 0; s--) {
        if (stack[s].tag === tok.tag) {
          while (stack.length > s) {
            const popped = stack.pop();
            if (popped.isPreserve) preserveDepth--;
            if (popped.isSvg) svgDepth--;
            if (popped.isSvgText) svgTextDepth--;
          }
          break;
        }
      }
      filtered.push(tok);
      continue;
    }

    if (tok.type === 'text') {
      const preserve = preserveDepth > 0;
      const inSvg = svgDepth > 0 && svgTextDepth === 0;
      const prev = filtered[filtered.length - 1];
      if (prev && prev.type === 'text' && prev.preserve === preserve && prev.inSvg === inSvg) {
        prev.raw += tok.raw;
      } else {
        filtered.push({ type: 'text', raw: tok.raw, preserve, inSvg });
      }
      continue;
    }

    filtered.push(tok);
  }

  const out = [];
  for (let i = 0; i < filtered.length; i++) {
    const tok = filtered[i];
    if (tok.type !== 'text') {
      out.push(tok.raw);
      continue;
    }

    if (tok.preserve) {
      out.push(tok.raw);
      continue;
    }

    if (tok.inSvg) {
      if (!/^[ \t\r\n\f]+$/.test(tok.raw)) {
        out.push(tok.raw.replace(/[ \t\r\n\f]+/g, ' '));
      }
      continue;
    }

    const prevBlock = isBlockBoundary(i > 0 ? filtered[i - 1] : null);
    const nextBlock = isBlockBoundary(i + 1 < filtered.length ? filtered[i + 1] : null);

    if (/^[ \t\r\n\f]+$/.test(tok.raw)) {
      if (!prevBlock && !nextBlock) out.push(' ');
      continue;
    }

    let text = tok.raw.replace(/[ \t\r\n\f]+/g, ' ');
    if (prevBlock && text.startsWith(' ')) text = text.slice(1);
    if (nextBlock && text.endsWith(' ')) text = text.slice(0, -1);
    out.push(text);
  }

  return out.join('');
}

async function collectHtmlFiles(dir) {
  const files = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...(await collectHtmlFiles(full)));
    } else if (entry.name.endsWith('.html')) {
      files.push(full);
    }
  }
  return files;
}

export function minifyHtmlIntegration() {
  return {
    name: 'tsk-minify-html',
    hooks: {
      'astro:build:done': async ({ dir }) => {
        const distDir = fileURLToPath(dir);
        const files = await collectHtmlFiles(distDir);
        await Promise.all(
          files.map(async (filePath) => {
            const raw = await readFile(filePath, 'utf8');
            const minified = minifyHtml(raw);
            if (minified !== raw) {
              await writeFile(filePath, minified, 'utf8');
            }
          }),
        );
      },
    },
  };
}
