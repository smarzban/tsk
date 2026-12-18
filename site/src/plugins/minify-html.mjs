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
// and body-allowed <script>/<style> are intentionally excluded so spaces between inline
// content are never dropped.
const BLOCK_TAGS = new Set([
  'html', 'head', 'body', 'meta', 'link', 'title', 'base', 'noscript', 'template',
  'header', 'footer', 'main', 'section', 'nav', 'aside', 'article', 'address', 'hgroup', 'search',
  'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'p', 'div', 'blockquote', 'figure', 'figcaption', 'hr', 'br',
  'pre', 'form', 'fieldset', 'legend', 'details', 'summary', 'dialog',
  'ul', 'ol', 'li', 'dl', 'dt', 'dd', 'menu',
  'table', 'caption', 'colgroup', 'col', 'thead', 'tbody', 'tfoot', 'tr', 'th', 'td',
]);

const RAW_BLOCK_TAGS = new Set(['title']);
const HEAD_CHILD_TAGS = new Set([
  'base', 'basefont', 'bgsound', 'link', 'meta', 'title',
  'noscript', 'noframes', 'style', 'script', 'template', 'head',
]);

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

function isTagDelimiter(code) {
  return code === 62 || code === 47 || isAsciiWs(code);
}

function toAsciiLower(str) {
  return str.replace(/[A-Z]/g, (c) => String.fromCharCode(c.charCodeAt(0) + 32));
}

function matchesAsciiCaseInsensitive(html, pos, lowerNeedle) {
  const n = lowerNeedle.length;
  if (pos + n > html.length) return false;
  for (let k = 0; k < n; k++) {
    let c = html.charCodeAt(pos + k);
    if (c >= 65 && c <= 90) c += 32;
    if (c !== lowerNeedle.charCodeAt(k)) return false;
  }
  return true;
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
    const attrName = toAsciiLower(html.slice(attrStart, j));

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

// HTML5 script data / escaped / double-escaped state machine (WHATWG §13.2.5.4–31).
// Uses direct ASCII matching on `html` so UTF-16 indices never drift on Unicode
// characters like İ whose locale/Unicode lowercasing expands to two code units.
function findScriptCloseEnd(html, from) {
  const len = html.length;
  let state = 0; // 0 = normal, 1 = escaped, 2 = double-escaped
  let dashes = 0;
  let j = from;

  while (j < len) {
    const ch = html.charCodeAt(j);

    if (state === 0) {
      if (ch === 60) { // <
        if (html.startsWith('<!--', j)) {
          state = 1;
          dashes = 2;
          j += 4;
          continue;
        }
        if (matchesAsciiCaseInsensitive(html, j, '</script')) {
          const after = j + 8;
          if (after >= len) return len;
          if (isTagDelimiter(html.charCodeAt(after))) {
            const gt = html.indexOf('>', after);
            return gt === -1 ? len : gt + 1;
          }
        }
      }
      j++;
      continue;
    }

    if (ch === 45) { // -
      if (dashes < 2) dashes++;
      j++;
      continue;
    }

    if (ch === 62 && dashes === 2) { // --> (or <!--> / <!--->)
      state = 0;
      dashes = 0;
      j++;
      continue;
    }

    dashes = 0;

    if (ch === 60) { // <
      if (state === 1) {
        if (matchesAsciiCaseInsensitive(html, j, '</script')) {
          const after = j + 8;
          if (after >= len) return len;
          if (isTagDelimiter(html.charCodeAt(after))) {
            const gt = html.indexOf('>', after);
            return gt === -1 ? len : gt + 1;
          }
        } else if (matchesAsciiCaseInsensitive(html, j, '<script')) {
          const after = j + 7;
          if (after < len && isTagDelimiter(html.charCodeAt(after))) {
            state = 2;
            j = after + 1;
            continue;
          }
        }
      } else if (matchesAsciiCaseInsensitive(html, j, '</script')) {
        const after = j + 8;
        if (after < len && isTagDelimiter(html.charCodeAt(after))) {
          state = 1;
          j = after + 1;
          continue;
        }
      }
    }

    j++;
  }

  return len;
}

function findRawCloseEnd(html, from, tag) {
  if (tag === 'script') return findScriptCloseEnd(html, from);
  const needle = `</${tag}`;
  const len = html.length;
  let pos = html.indexOf('<', from);
  while (pos !== -1) {
    if (matchesAsciiCaseInsensitive(html, pos, needle)) {
      const after = pos + needle.length;
      if (after >= len) return len;
      if (isTagDelimiter(html.charCodeAt(after))) {
        const gt = html.indexOf('>', after);
        return gt === -1 ? len : gt + 1;
      }
    }
    pos = html.indexOf('<', pos + 1);
  }
  return len;
}

function findCommentEnd(html, i) {
  const len = html.length;
  if (html.startsWith('<!-->', i)) return i + 5;
  if (html.startsWith('<!--->', i)) return i + 6;
  const start = i + 4;
  const endStd = html.indexOf('-->', start);
  const endBang = html.indexOf('--!>', start);
  if (endStd === -1 && endBang === -1) return len;
  if (endStd === -1) return endBang + 4;
  if (endBang === -1) return endStd + 3;
  return endStd < endBang ? endStd + 3 : endBang + 4;
}

function tokenize(html) {
  const tokens = [];
  const len = html.length;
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

    // Comment: <!-- ... --> or <!-- ... --!> (plus abrupt <!--> / <!--->)
    if (html.startsWith('<!--', i)) {
      const end = findCommentEnd(html, i);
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
      const tag = toAsciiLower(html.slice(i + 2, j));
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
      const tag = toAsciiLower(html.slice(i + 1, j));
      const { end: openEnd, selfClosing, hasScreenClass } = scanOpenTag(html, i, j);

      if (RAW_TAGS.has(tag)) {
        const closeEnd = findRawCloseEnd(html, openEnd, tag);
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

function wouldFuseText(before, after) {
  if (!before || !after) return false;
  // Prevent fusing an unfinished character reference across a stripped comment
  // (e.g. `&<!-- x -->amp;` -> `&amp;` or `&#<!-- x -->65;` -> `&#65;`).
  if (/&(?:#[xX]?[0-9a-fA-F]*|[a-zA-Z0-9]*)$/.test(before) && /^[#;a-zA-Z0-9]/.test(after)) {
    return true;
  }
  // Prevent fusing a bare `<`, `<!`, or `</` with following text into markup.
  if (/<[!/]?$/.test(before)) {
    return true;
  }
  return false;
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
 * - all spaces separating text from inline elements, <script>/<style> in flow, or <foreignObject> HTML
 * - all attribute quoting verbatim
 */
export function minifyHtml(html) {
  if (typeof html !== 'string' || html.length === 0) return html;

  const rawTokens = tokenize(html);
  const filtered = [];
  const stack = [];
  let preserveDepth = 0;
  let headDepth = 0;
  let svgTextDepth = 0;

  const popHead = () => {
    for (let s = stack.length - 1; s >= 0; s--) {
      if (stack[s].isHead) {
        while (stack.length > s) {
          const popped = stack.pop();
          if (popped.isPreserve) preserveDepth--;
          if (popped.isHead) headDepth--;
          if (popped.isSvgText) svgTextDepth--;
        }
        break;
      }
    }
  };

  for (let idx = 0; idx < rawTokens.length; idx++) {
    const tok = rawTokens[idx];

    if (tok.type === 'comment') {
      if (preserveDepth > 0) {
        filtered.push(tok);
        continue;
      }
      const prev = filtered[filtered.length - 1];
      if (prev && prev.type === 'text') {
        let nextIdx = idx + 1;
        while (nextIdx < rawTokens.length && rawTokens[nextIdx].type === 'comment') nextIdx++;
        const next = nextIdx < rawTokens.length ? rawTokens[nextIdx] : null;
        if (next && next.type === 'text' && wouldFuseText(prev.raw, next.raw)) {
          filtered.push(tok);
          continue;
        }
      }
      continue;
    }

    if (tok.type === 'open') {
      if (
        preserveDepth === 0 &&
        headDepth > 0 &&
        (stack.length === 0 || stack[stack.length - 1].ns === 'html') &&
        !HEAD_CHILD_TAGS.has(tok.tag)
      ) {
        popHead();
      }
      filtered.push(tok);
      const currentNs = stack.length > 0 ? stack[stack.length - 1].ns : 'html';
      const entersSvg = tok.tag === 'svg';
      const inSvgSyntax = currentNs === 'svg' || entersSvg;
      const isSelfClosed = VOID_TAGS.has(tok.tag) || (inSvgSyntax && tok.selfClosing);
      if (!isSelfClosed) {
        const ns = entersSvg
          ? 'svg'
          : currentNs === 'svg' && tok.tag === 'foreignobject'
            ? 'html'
            : currentNs;
        const isPreserve = PRESERVE_TAGS.has(tok.tag) || tok.hasScreenClass;
        const isHead = ns === 'html' && tok.tag === 'head';
        const isSvgText = ns === 'svg' && SVG_TEXT_TAGS.has(tok.tag);
        stack.push({ tag: tok.tag, ns, isPreserve, isHead, isSvgText });
        if (isPreserve) preserveDepth++;
        if (isHead) headDepth++;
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
            if (popped.isHead) headDepth--;
            if (popped.isSvgText) svgTextDepth--;
          }
          break;
        }
      }
      filtered.push(tok);
      continue;
    }

    if (tok.type === 'text') {
      if (
        preserveDepth === 0 &&
        headDepth > 0 &&
        stack.length > 0 &&
        stack[stack.length - 1].isHead &&
        !/^[ \t\r\n\f]+$/.test(tok.raw)
      ) {
        popHead();
      }
      const currentNs = stack.length > 0 ? stack[stack.length - 1].ns : 'html';
      const preserve = preserveDepth > 0;
      const inHead = headDepth > 0;
      const inSvg = currentNs === 'svg' && svgTextDepth === 0;
      const prev = filtered[filtered.length - 1];
      if (
        prev &&
        prev.type === 'text' &&
        prev.preserve === preserve &&
        prev.inHead === inHead &&
        prev.inSvg === inSvg
      ) {
        prev.raw += tok.raw;
      } else {
        filtered.push({ type: 'text', raw: tok.raw, preserve, inHead, inSvg });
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

    if (tok.inHead && /^[ \t\r\n\f]+$/.test(tok.raw)) {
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
