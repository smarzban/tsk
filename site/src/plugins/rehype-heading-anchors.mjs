/**
 * Adds compact `#` anchor links beside h2..h6 headings (zero inline SVGs) and
 * leaves h1 untouched. Uses Starlight's `.sl-heading-wrapper` class so
 * StarlightTOC scrollspy and Astro's heading collector keep clean heading text.
 */

const HEADING_TAGS = new Set(['h2', 'h3', 'h4', 'h5', 'h6']);

function textOf(node) {
  if (node.type === 'text') return node.value;
  if (node.children) return node.children.map(textOf).join('');
  return '';
}

function hasClass(node, name) {
  const cls = node.properties?.className;
  if (Array.isArray(cls)) return cls.includes(name);
  if (typeof cls === 'string') return cls.split(/\s+/).includes(name);
  return false;
}

function walk(node) {
  if (!node.children) return;
  for (let i = 0; i < node.children.length; i++) {
    const child = node.children[i];
    if (child.type !== 'element') continue;
    if (HEADING_TAGS.has(child.tagName)) {
      const id = child.properties?.id;
      if (typeof id === 'string' && id && !(node.type === 'element' && hasClass(node, 'sl-heading-wrapper'))) {
        const title = textOf(child).trim();
        node.children[i] = {
          type: 'element',
          tagName: 'div',
          properties: { className: ['sl-heading-wrapper', `level-${child.tagName}`] },
          children: [
            child,
            {
              type: 'element',
              tagName: 'a',
              properties: {
                className: ['tsk-anchor'],
                href: `#${id}`,
                ariaLabel: `Section titled ${title}`,
                dataPagefindIgnore: '',
              },
              children: [{ type: 'text', value: '#' }],
            },
          ],
        };
      }
      continue;
    }
    walk(child);
  }
}

export function rehypeHeadingAnchors() {
  return (tree) => walk(tree);
}
