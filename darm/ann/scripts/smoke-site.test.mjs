import test from 'node:test';
import assert from 'node:assert/strict';
import { smoke } from './smoke-site.mjs';

const CSP = '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'">';
const SITE = 'https://u.github.io/repo/';

function site(overrides = {}) {
  const files = {
    [SITE]: `<html>${CSP}<title>DARM-ANN node monitor</title><link href="monitor.css" rel="stylesheet"><script src="model.js"></script></html>`,
    [SITE + 'monitor.css']: 'x', [SITE + 'model.js']: 'x',
    [SITE + 'join/']: `<html>${CSP}<h1>Join</h1><script src="join.js"></script></html>`,
    [SITE + 'join/join.js']: 'x',
    [SITE + 'companion/']: `<html>${CSP}<title>Companion</title><link rel="manifest" href="manifest.webmanifest"></html>`,
    [SITE + 'companion/manifest.webmanifest']: '{}',
    [SITE + 'config.json']: JSON.stringify({ nodes: ['https://a.example'], onchain: [] }),
    [SITE + 'join/config.json']: JSON.stringify({ nodes: ['https://a.example'], onchain: [] }),
    'https://a.example/v1/info': { body: JSON.stringify({ chain: 'c', genesis: 'g', height: 3 }), headers: { 'access-control-allow-origin': 'https://u.github.io' } },
    ...overrides,
  };
  return async (url, init = {}) => {
    const key = String(url);
    const hit = files[key];
    if (hit === undefined) {
      const notFound = key.startsWith(SITE + 'no-such-page');
      return new Response(notFound ? '<a href="/repo/join/">join</a>' : 'nope', { status: 404 });
    }
    if (hit === null) return new Response('gone', { status: 404 });
    const { body, headers } = typeof hit === 'string' ? { body: hit, headers: {} } : hit;
    return new Response(body, { status: 200, headers });
  };
}

const quick = { retries: 0, delayMs: 0 };

test('a complete site passes every check', async () => {
  const { ok, results } = await smoke(SITE, { fetchFn: site(), ...quick });
  assert.equal(ok, true, JSON.stringify(results.filter((r) => !r.ok)));
});

test('a missing asset is reported by name', async () => {
  const { ok, results } = await smoke(SITE, { fetchFn: site({ [SITE + 'join/join.js']: null }), ...quick });
  assert.equal(ok, false);
  assert.match(results.find((r) => !r.ok).detail, /join\.js/);
});

test('an archive that does not allow the site origin is called out with the fix', async () => {
  const bad = { body: JSON.stringify({ chain: 'c', genesis: 'g', height: 0 }), headers: {} };
  const { ok, results } = await smoke(SITE, { fetchFn: site({ 'https://a.example/v1/info': bad }), ...quick });
  assert.equal(ok, false);
  assert.match(results.find((r) => !r.ok).detail, /--cors-origins https:\/\/u\.github\.io/);
});

test('a join config that differs from the site config fails', async () => {
  const { ok } = await smoke(SITE, { fetchFn: site({ [SITE + 'join/config.json']: '{"nodes":[],"onchain":[]}' }), ...quick });
  assert.equal(ok, false);
});

test('a page without a CSP fails', async () => {
  const { ok } = await smoke(SITE, { fetchFn: site({ [SITE]: '<title>DARM-ANN node monitor</title>' }), ...quick });
  assert.equal(ok, false);
});
