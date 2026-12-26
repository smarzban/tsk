// @ts-check
import { defineConfig } from 'astro/config';
import { rehypeHeadingIds, unified } from '@astrojs/markdown-remark';
import sitemap from '@astrojs/sitemap';
import starlight from '@astrojs/starlight';

import { optimizeDocs } from './src/integrations/optimize-docs.mjs';
import { minifyHtmlIntegration } from './src/plugins/minify-html.mjs';
import { rehypeCodeCopy } from './src/plugins/rehype-code-copy.mjs';
import { rehypeHeadingAnchors } from './src/plugins/rehype-heading-anchors.mjs';
import { rehypeKbd } from './src/plugins/rehype-kbd.mjs';
import { tskMonoTheme, tskMonoTransformer } from './src/plugins/shiki-mono.mjs';
import { THEME_INIT_SCRIPT } from './src/lib/theme-init.mjs';

const stripUnusedStarlightCss = {
  name: 'tsk-strip-unused-starlight-css',
  enforce: 'pre',
  load(id) {
    if (id === '\0vite/preload-helper.js') {
      return 'export const __vitePreload = (fn) => fn();';
    }
    if (id.split('?')[0].replaceAll('\\', '/').endsWith('@astrojs/starlight/style/asides.css')) {
      return '';
    }
    return null;
  },
};

export default defineConfig({
  site: 'https://www.gettsk.sh',
  // Keep inter-tag whitespace: the landing copy relies on spaces between text and inline tags.
  compressHTML: false,
  prefetch: false,
  vite: {
    plugins: [stripUnusedStarlightCss],
    build: {
      // Bundled scripts ship as files, never inline. Vercel's build bakes a per-project
      // analytics config into one, so an inline copy would not match the CSP hashes in
      // vercel.json, which cover only the fixed is:inline scripts.
      assetsInlineLimit: (filePath) => (filePath.endsWith('.js') ? false : undefined),
    },
  },
  markdown: {
    processor: unified({
      rehypePlugins: [rehypeKbd, rehypeCodeCopy, rehypeHeadingIds, rehypeHeadingAnchors],
    }),
    shikiConfig: {
      theme: tskMonoTheme,
      transformers: [tskMonoTransformer],
    },
  },
  integrations: [
    sitemap({
      filter: (page) => !page.endsWith('.md'),
      namespaces: { news: false, xhtml: false, image: false, video: false },
    }),
    starlight({
      title: 'tsk',
      description: 'A task board for you and your agents, in your terminal.',
      favicon: '/icon-dark.svg',
      social: [
        {
          icon: 'github',
          label: 'GitHub',
          href: 'https://github.com/smarzban/tsk',
        },
      ],
      editLink: {
        baseUrl: 'https://github.com/smarzban/tsk/edit/main/site/',
      },
      lastUpdated: true,
      customCss: ['./src/styles/starlight.css'],
      expressiveCode: false,
      markdown: {
        headingLinks: false,
      },
      components: {
        Banner: './src/components/Empty.astro',
        DraftContentNotice: './src/components/Empty.astro',
        FallbackContentNotice: './src/components/Empty.astro',
        Footer: './src/components/DocsFooter.astro',
        Head: './src/components/DocsHead.astro',
        Hero: './src/components/DocsHero.astro',
        LanguageSelect: './src/components/Empty.astro',
        PageTitle: './src/components/DocsPageTitle.astro',
        Search: './src/components/DocsSearch.astro',
        Sidebar: './src/components/DocsSidebar.astro',
        SiteTitle: './src/components/DocsTitle.astro',
        SocialIcons: './src/components/DocsLinks.astro',
        ThemeProvider: './src/components/Empty.astro',
        ThemeSelect: './src/components/ThemeSelect.astro',
      },
      sidebar: [
        {
          label: 'Start here',
          items: [
            { label: 'Overview', slug: 'docs' },
            { label: 'Install', slug: 'docs/install' },
          ],
        },
        {
          label: 'Use tsk',
          items: [
            { label: 'Board', slug: 'docs/board' },
            { label: 'Dispatch', slug: 'docs/dispatch' },
            { label: 'Keys', slug: 'docs/keys' },
            { label: 'Capture', slug: 'docs/capture' },
            { label: 'Task page', slug: 'docs/task-page' },
            { label: 'Steps', slug: 'docs/steps' },
            { label: 'Environments', slug: 'docs/environments' },
          ],
        },
        {
          label: 'Reference',
          items: [
            { label: 'tsk for agents', slug: 'docs/agents' },
            { label: 'Coordinator skill', slug: 'docs/coordinator' },
            { label: 'CLI', slug: 'docs/cli' },
            { label: 'Storage', slug: 'docs/storage' },
          ],
        },
      ],
      head: [
        {
          // Paint the saved theme before anything renders. Must run before theme.js,
          // whose fallback would otherwise overwrite the saved choice.
          tag: 'script',
          content: THEME_INIT_SCRIPT.includes("var k='tsk-theme'")
            ? THEME_INIT_SCRIPT
            : (() => {
                throw new Error("theme-init script must declare var k='tsk-theme'");
              })(),
        },
        {
          tag: 'link',
          attrs: { rel: 'apple-touch-icon', href: '/apple-touch-icon.png' },
        },
        {
          tag: 'link',
          attrs: {
            rel: 'apple-touch-icon',
            href: '/apple-touch-icon-dark.png',
            media: '(prefers-color-scheme: dark)',
          },
        },
        {
          tag: 'link',
          attrs: {
            rel: 'apple-touch-icon',
            href: '/apple-touch-icon-light.png',
            media: '(prefers-color-scheme: light)',
          },
        },
      ],
    }),
    optimizeDocs(),
    minifyHtmlIntegration(),
  ],
});
