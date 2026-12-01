// Static checks on the published site: the "join the network" entry points
// must exist and be clickable. Run: node --test darm/ann/monitor/site.test.js
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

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
