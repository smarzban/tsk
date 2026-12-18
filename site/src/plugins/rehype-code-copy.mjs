/**
 * Wraps each rendered <pre> code block in a .tsk-code container with a
 * lightweight copy button that reads pre.textContent on click (no data-code
 * HTML duplication).
 */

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
    if (child.tagName === 'pre') {
      if (node.type === 'element' && hasClass(node, 'tsk-code')) continue;
      node.children[i] = {
        type: 'element',
        tagName: 'div',
        properties: { className: ['tsk-code'] },
        children: [
          child,
          {
            type: 'element',
            tagName: 'button',
            properties: {
              type: 'button',
              className: ['tsk-code-copy'],
              ariaLabel: 'Copy code',
              dataPagefindIgnore: '',
            },
            children: [{ type: 'text', value: 'copy' }],
          },
        ],
      };
      continue;
    }
    walk(child);
  }
}

export function rehypeCodeCopy() {
  return (tree) => walk(tree);
}
