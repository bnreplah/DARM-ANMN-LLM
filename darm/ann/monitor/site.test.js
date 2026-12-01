// Static checks on the published site: the "join the network" entry points
// must exist and be clickable. Run: node --test darm/ann/monitor/site.test.js
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';

const here = new URL('.', import.meta.url);
const read = (rel) => readFileSync(new URL(rel, here), 'utf8');

test('monitor links to the join page from the header and the empty state', () => {
  const html = read('index.html');
  const links = [...html.matchAll(/<a\b[^>]*href="join\/"[^>]*>/g)];
  assert.ok(links.length >= 2, 'header call-to-action and empty-state link');
  assert.match(html, /<header>[\s\S]*class="cta" href="join\/"[\s\S]*<\/header>/);
});

test('links inside the click-through header stay clickable', () => {
  const css = read('monitor.css');
  assert.match(css, /header\s*\{[^}]*pointer-events:\s*none/, 'header passes clicks to the graph');
  assert.match(css, /header a[^{]*\{[^}]*pointer-events:\s*auto/, 'but its links opt back in');
});

test('the 404 page routes visitors to the join page', () => {
  const html = read('../site/404.html');
  assert.match(html, /href="__BASE__join\/"/);
  assert.doesNotMatch(html, /<script/i, 'static page, no scripts');
});

test('the join page itself exists and keeps a way back', () => {
  const html = read('../join/index.html');
  assert.match(html, /<script type="module" src="join.js"><\/script>/);
  assert.match(html, /href="\.\.\/"/);
});

// A file a page imports but the Pages workflow does not copy is a 404 on the live site, which
// no unit test notices. This reads the workflow and the pages' own import lines.
function importsOf(dir, entry, seen = new Set()) {
  if (seen.has(entry)) return seen;
  seen.add(entry);
  const source = read(`../${dir}/${entry}`);
  for (const m of source.matchAll(/(?:from|import)\s+['"]\.\/([\w.-]+\.js)['"]/g)) importsOf(dir, m[1], seen);
  return seen;
}

test('the Pages workflow publishes every module the join page and monitor import', () => {
  const workflow = readFileSync(new URL('../../../.github/workflows/darm-ann-pages.yml', here), 'utf8');
  const localSite = read('../scripts/serve-site.sh');
  for (const [dir, entry] of [['join', 'join.js'], ['monitor', 'monitor.js']]) {
    for (const file of importsOf(dir, entry)) {
      assert.ok(workflow.includes(`${dir}/${file}`), `${dir}/${file} is imported but not copied to the site`);
      assert.ok(localSite.includes(`${dir}/${file}`), `${dir}/${file} is missing from scripts/serve-site.sh`);
    }
  }
});

test('the join page setup guide shows only commands that the developer guide also contains', () => {
  const page = read('../join/index.html');
  const setup = page.slice(page.indexOf('<section id="setup"'), page.indexOf('</section>', page.indexOf('<section id="setup"')));
  assert.ok(setup.length > 1000, 'the setup section exists');
  const unescape = (t) => t.replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&amp;/g, '&');
  const commands = [...setup.matchAll(/<pre><code>([\s\S]*?)<\/code><\/pre>/g)]
    .flatMap((m) => unescape(m[1]).split('\n'))
    .map((l) => l.trim().replace(/^\((.*)\)$/, '$1'))
    .filter(Boolean);
  assert.ok(commands.length >= 20, `found ${commands.length} command lines`);
  const guide = readFileSync(new URL('../../docs/DEVELOPER-SETUP.md', here), 'utf8')
    .split('\n').map((l) => l.replace(/\s+#\s.*$/, '').trim()).join('\n');
  for (const line of commands) assert.ok(guide.includes(line), `not in darm/docs/DEVELOPER-SETUP.md: ${line}`);
  // Every section of the page the guide promises exists, and the archive is explained where people meet it.
  assert.match(page, /id="archive-url"/);
  assert.match(page, /href="#archive-url"/, 'Settings links to the archive explanation');
});

test('every relative link in the three pages resolves in the published layout, fragments included', () => {
  const pages = { '/': 'monitor/index.html', '/join/': 'join/index.html', '/companion/': 'companion/index.html' };
  const fileFor = (pathname) => {
    if (pages[pathname]) return pages[pathname];
    const parts = pathname.split('/').filter(Boolean);
    // The site root is the monitor's directory; /join/ and /companion/ are their own.
    const rel = parts[0] === 'join' || parts[0] === 'companion' ? parts.join('/') : `monitor/${parts.join('/')}`;
    return existsSync(new URL(`../${rel}`, here)) ? rel : null;
  };
  let checked = 0;
  for (const [pagePath, file] of Object.entries(pages)) {
    const html = read(`../${file}`);
    for (const m of html.matchAll(/\b(?:href|src)="([^"]+)"/g)) {
      const ref = m[1];
      if (/^(https?:|mailto:|data:)/.test(ref)) continue;
      const url = new URL(ref, `http://site${pagePath}`);
      const target = fileFor(url.pathname);
      assert.ok(target, `${file}: ${ref} -> ${url.pathname} is not part of the published site`);
      if (url.hash.length > 1 && target.endsWith('.html')) {
        assert.ok(read(`../${target}`).includes(`id="${url.hash.slice(1)}"`), `${file}: ${ref} points at a missing anchor`);
      }
      checked += 1;
    }
  }
  assert.ok(checked > 15, `checked ${checked} links`);
});
