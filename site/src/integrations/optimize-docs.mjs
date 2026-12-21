/**
 * Post-build Astro integration for docs pages:
 * 1. Coalesces Starlight's tiny per-component JS chunks (DocsSearch + code-copy,
 *    MobileMenuToggle, MobileTableOfContents, TableOfContents, starlight-toc)
 *    into a single content-hashed `/_astro/docs.<hash>.js` bundle, leaving
 *    landing and Vercel Analytics scripts untouched.
 * 2. Drops the unused SidebarPersistState (`Page.astro`) chunk when
 *    SidebarPersister is absent, and removes superseded tiny chunks from
 *    `dist/_astro/`.
 * 3. Strips `<link rel="stylesheet" href="/_astro/print.*.css" media="print">`
 *    from docs HTML (folded into `starlight.css`) and deletes `print.*.css`.
 */
import { createHash } from 'node:crypto';
import { readdir, readFile, unlink, writeFile } from 'node:fs/promises';
import { basename, dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { rolldown } from 'rolldown';

const DOCS_CHUNK_RE =
  /^(DocsHead|DocsSearch|MobileMenuToggle|MobileTableOfContents|TableOfContents|Page)\.astro_astro_type_script_index_\d+_lang\.[^.]+\.js$/;
const MODULE_SCRIPT_RE = /<script type="module" src="\/_astro\/([^"]+\.js)"><\/script>/g;
const PRINT_LINK_RE = /<link rel="stylesheet" href="\/_astro\/(print\.[^"]+\.css)" media="print"\s*\/?>/g;
const VIRTUAL_ENTRY = '\0tsk-docs-bundle';

async function walkFiles(dir) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...(await walkFiles(full)));
    else out.push(full);
  }
  return out;
}

function isDocsHtml(relPath) {
  const norm = relPath.replaceAll('\\', '/');
  return norm === '404.html' || norm.startsWith('docs/');
}

export function optimizeDocs() {
  return {
    name: 'tsk-optimize-docs',
    hooks: {
      'astro:build:done': async ({ dir, logger }) => {
        const distDir = fileURLToPath(dir);
        const astroDir = join(distDir, '_astro');
        const allFiles = await walkFiles(distDir);
        const htmlFiles = allFiles.filter((f) => f.endsWith('.html'));
        const docsHtml = htmlFiles.filter((f) => isDocsHtml(relative(distDir, f)));
        const otherHtml = htmlFiles.filter((f) => !isDocsHtml(relative(distDir, f)));

        // Never touch or delete any `/_astro/*` asset referenced outside docs (e.g. landing, analytics).
        const protectedAssets = new Set();
        for (const file of otherHtml) {
          const html = await readFile(file, 'utf8');
          for (const [, name] of html.matchAll(/\/_astro\/([^"'\s>]+)/g)) {
            protectedAssets.add(name);
          }
        }

        const entryChunks = new Set();
        const droppedChunks = new Set();
        const printCssFiles = new Set();
        const htmlCache = new Map();

        for (const file of docsHtml) {
          const html = await readFile(file, 'utf8');
          htmlCache.set(file, html);

          for (const [, cssName] of html.matchAll(PRINT_LINK_RE)) {
            if (!protectedAssets.has(cssName)) printCssFiles.add(cssName);
          }

          for (const [, jsName] of html.matchAll(MODULE_SCRIPT_RE)) {
            if (protectedAssets.has(jsName) || !DOCS_CHUNK_RE.test(jsName)) continue;
            if (jsName.startsWith('Page.astro_')) {
              const src = await readFile(join(astroDir, jsName), 'utf8').catch(() => '');
              if (src.includes('sl-sidebar-state-persist')) {
                droppedChunks.add(jsName);
                continue;
              }
            }
            entryChunks.add(jsName);
          }
        }

        let docsBundleName = null;
        const supersededFiles = new Set([...droppedChunks, ...printCssFiles]);

        if (entryChunks.size > 0) {
          const ordered = [...entryChunks].sort((a, b) => {
            const aHead = a.startsWith('DocsHead.') ? 0 : 1;
            const bHead = b.startsWith('DocsHead.') ? 0 : 1;
            return aHead - bHead || a.localeCompare(b);
          });
          const entrySource = ordered
            .map((name) => `import ${JSON.stringify(join(astroDir, name))};`)
            .join('\n');

          const bundle = await rolldown({
            input: VIRTUAL_ENTRY,
            plugins: [
              {
                name: 'tsk-docs-virtual-entry',
                resolveId(id) {
                  return id === VIRTUAL_ENTRY ? id : null;
                },
                load(id) {
                  return id === VIRTUAL_ENTRY ? entrySource : null;
                },
              },
            ],
          });

          try {
            const { output } = await bundle.generate({
              format: 'es',
              minify: true,
            });
            const chunks = output.filter((item) => item.type === 'chunk');
            if (chunks.length !== 1) {
              throw new Error(`Expected 1 coalesced docs bundle chunk, got ${chunks.length}`);
            }
            const [mainChunk] = chunks;
            const hash = createHash('sha256').update(mainChunk.code).digest('hex').slice(0, 8);
            docsBundleName = `docs.${hash}.js`;
            await writeFile(join(astroDir, docsBundleName), mainChunk.code, 'utf8');

            for (const name of ordered) supersededFiles.add(name);
            for (const modId of Object.keys(mainChunk.modules)) {
              if (dirname(modId) === astroDir) {
                const name = basename(modId);
                if (!protectedAssets.has(name) && name !== docsBundleName) {
                  supersededFiles.add(name);
                }
              }
            }
          } finally {
            await bundle.close();
          }
        }

        const removableScripts = new Set([...entryChunks, ...droppedChunks]);
        for (const [file, original] of htmlCache.entries()) {
          let hadDocsScript = false;
          let updated = original.replace(PRINT_LINK_RE, (full, cssName) =>
            printCssFiles.has(cssName) ? '' : full,
          );
          updated = updated.replace(MODULE_SCRIPT_RE, (full, jsName) => {
            if (!removableScripts.has(jsName)) return full;
            hadDocsScript = true;
            return '';
          });
          if (hadDocsScript && docsBundleName) {
            const tag = `<script type="module" src="/_astro/${docsBundleName}"></script>`;
            updated = updated.replace('</head>', `${tag}</head>`);
          }
          if (updated !== original) {
            await writeFile(file, updated, 'utf8');
          }
        }

        // Verify no remaining HTML or JS file in dist still references a superseded asset before deleting.
        const stillReferenced = new Set(protectedAssets);
        for (const file of allFiles) {
          if (!file.endsWith('.html') && !file.endsWith('.js')) continue;
          if (dirname(file) === astroDir && supersededFiles.has(basename(file))) continue;
          const content = await readFile(file, 'utf8').catch(() => '');
          for (const candidate of supersededFiles) {
            if (content.includes(candidate)) stillReferenced.add(candidate);
          }
        }

        let removedCount = 0;
        for (const name of supersededFiles) {
          if (stillReferenced.has(name)) continue;
          await unlink(join(astroDir, name)).catch(() => {});
          removedCount += 1;
        }

        logger.info(
          `Coalesced ${entryChunks.size} docs scripts into /_astro/${docsBundleName ?? 'none'}, removed ${removedCount} superseded assets`,
        );
      },
    },
  };
}
