/**
 * Monochrome Shiki theme and compact HAST transformer.
 *
 * Maps the 4 monochrome token roles to 2-char CSS classes (sc, ss, sk) that reuse
 * Starlight's dark/light CSS variables (--sl-color-white, --sl-color-gray-2,
 * --sl-color-gray-3). Unwraps default-styled tokens and <span class="line">
 * wrappers so plain blocks ship zero spans and highlighted blocks ship zero
 * inline style attributes.
 */

export const tskMonoTheme = {
  name: 'tsk-mono',
  type: 'dark',
  colors: {
    'editor.background': 'transparent',
    'editor.foreground': 'var(--tsk-fg)',
  },
  tokenColors: [
    {
      scope: ['comment', 'punctuation.definition.comment'],
      settings: { foreground: 'var(--tsk-c)' },
    },
    {
      scope: [
        'string',
        'string.quoted',
        'punctuation.definition.string',
        'constant.other.option',
        'variable.parameter',
      ],
      settings: { foreground: 'var(--tsk-s)' },
    },
    {
      scope: ['keyword', 'support.function', 'entity.name.function', 'support.type.property-name'],
      settings: { foreground: 'var(--tsk-k)', fontStyle: 'bold' },
    },
  ],
};

function tokenClass(style) {
  if (typeof style !== 'string') return null;
  if (style.includes('--tsk-c')) return 'sc';
  if (style.includes('--tsk-s')) return 'ss';
  if (style.includes('--tsk-k') || style.includes('font-weight:bold')) return 'sk';
  return null;
}

function textOf(node) {
  if (node.type === 'text') return node.value;
  if (node.children) return node.children.map(textOf).join('');
  return '';
}

export const tskMonoTransformer = {
  name: 'tsk-mono-compact',
  pre(node) {
    node.properties = { className: ['tsk-pre'] };
  },
  code(node) {
    const segments = [];
    const push = (cls, text) => {
      if (!text) return;
      const prev = segments[segments.length - 1];
      if (prev && prev.cls === cls) {
        prev.text += text;
      } else {
        segments.push({ cls, text });
      }
    };

    for (const child of node.children || []) {
      if (child.type === 'text') {
        push(null, child.value);
      } else if (child.type === 'element') {
        for (const tok of child.children || []) {
          if (tok.type === 'text') {
            push(null, tok.value);
          } else if (tok.type === 'element') {
            const cls = tokenClass(tok.properties?.style);
            push(cls, textOf(tok));
          }
        }
      }
    }

    node.children = segments.map(({ cls, text }) =>
      cls
        ? {
            type: 'element',
            tagName: 'span',
            properties: { className: [cls] },
            children: [{ type: 'text', value: text }],
          }
        : { type: 'text', value: text },
    );
  },
};
