#!/usr/bin/env node
// Post-deploy smoke test for the published monitor / join / companion site.
//
//   node smoke-site.mjs https://you.github.io/DARM-ANMN-LLM
//   node smoke-site.mjs http://127.0.0.1:8000 --no-404-check   (a local server)
//
// It fetches the live site the way a visitor's browser would and checks that
// what was deployed is complete and wired together: every page answers, every
// script, stylesheet and manifest a page references answers, config.json is
// well formed, the join page sees the same config, an unknown path returns a
// 404 that routes to the join page, each listed archive allows this
// site's origin (CORS), and, when the site is the trust anchor of a private
// CA, the root certificate matches its pinned fingerprint, no key material is
// served and the revocation list is current. It cannot judge how a page looks or behaves in a real
// mobile browser; that is checked by hand.
//
// Pages can take a minute to start serving a new deployment, so a failing
// check is retried for a while before it counts as a failure.

import { X509Certificate } from 'node:crypto';
import { pathToFileURL } from 'node:url';

const ASSET = /(?:src|href)="([^"#?:]+\.(?:js|css|webmanifest|png|svg|json))"/g;

function assets(html) {
  return [...html.matchAll(ASSET)].map((m) => m[1]).filter((p) => !p.startsWith('/') && !p.startsWith('//'));
}

/** Run every check; returns { ok, results: [{name, ok, detail}] }. */
export async function smoke(base, { fetchFn = fetch, retries = 12, delayMs = 10_000, log = () => {}, check404 = true } = {}) {
  const root = base.replace(/\/+$/, '') + '/';
  const origin = new URL(root).origin;
  const results = [];
  const get = async (path, init) => fetchFn(new URL(path, root), { redirect: 'manual', ...init });

  async function check(name, fn) {
    let last = '';
    for (let attempt = 0; attempt <= retries; attempt += 1) {
      try {
        const detail = await fn();
        results.push({ name, ok: true, detail: detail ?? '' });
        log(`ok    ${name}`);
        return;
      } catch (error) {
        last = error.message;
        if (attempt < retries) await new Promise((r) => setTimeout(r, delayMs));
      }
    }
    results.push({ name, ok: false, detail: last });
    log(`FAIL  ${name}: ${last}`);
  }

  async function page(path, mustContain) {
    const res = await get(path);
    if (res.status !== 200) throw new Error(`${path} answered ${res.status}`);
    const html = await res.text();
    if (!html.includes(mustContain)) throw new Error(`${path} does not look like the expected page (missing "${mustContain}")`);
    if (!/Content-Security-Policy/i.test(html)) throw new Error(`${path} has no Content-Security-Policy`);
    for (const asset of assets(html)) {
      const dir = new URL(path, root);
      const r = await fetchFn(new URL(asset, dir), { redirect: 'manual' });
      if (r.status !== 200) throw new Error(`${path} references ${asset}, which answered ${r.status}`);
    }
    return `${assets(html).length} assets`;
  }

  await check('monitor page and its assets', () => page('', 'node monitor'));
  await check('join page and its assets', () => page('join/', 'Join'));
  await check('companion page and its assets', () => page('companion/', '<title>'));

  let config = null;
  await check('config.json is well formed', async () => {
    const res = await get('config.json');
    if (res.status !== 200) throw new Error(`config.json answered ${res.status}`);
    config = await res.json();
    if (!config || !Array.isArray(config.nodes) || !Array.isArray(config.onchain)) throw new Error('config.json needs "nodes" and "onchain" arrays');
    for (const node of config.nodes) if (!/^https?:\/\//.test(node)) throw new Error(`config node ${node} is not a URL`);
    return `${config.nodes.length} archive(s)`;
  });
  await check('join page reads the same config', async () => {
    const res = await get('join/config.json');
    if (res.status !== 200) throw new Error(`join/config.json answered ${res.status}`);
    const joinConfig = await res.json();
    if (JSON.stringify(joinConfig) !== JSON.stringify(config)) throw new Error('join/config.json differs from config.json');
  });
  if (config?.ca) {
    await check('trust anchor matches its pinned fingerprint and serves no key material', async () => {
      const ca = config.ca;
      if (typeof ca.root !== 'string' || !/^[0-9a-f]{64}$/.test(ca.sha256 ?? '')) throw new Error('config.json "ca" needs a root path and a sha256');
      const res = await get(ca.root);
      if (res.status !== 200) throw new Error(`${ca.root} answered ${res.status}`);
      const pem = await res.text();
      if (/PRIVATE KEY/.test(pem)) throw new Error(`${ca.root} contains private key material`);
      const root = new X509Certificate(pem);
      if (!root.ca) throw new Error(`${ca.root} is not a CA certificate`);
      const fingerprint = root.fingerprint256.replace(/:/g, '').toLowerCase();
      if (fingerprint !== ca.sha256) throw new Error(`root fingerprint ${fingerprint} does not match the pinned ${ca.sha256}`);
      if (new Date(root.validTo).getTime() <= Date.now()) throw new Error('the root certificate has expired');
      return `root ${fingerprint.slice(0, 16)}…`;
    });
    if (config.ca.crl) {
      await check('revocation list is served and current', async () => {
        const res = await get(config.ca.crl);
        if (res.status !== 200) throw new Error(`${config.ca.crl} answered ${res.status}`);
        const text = await res.text();
        if (!/-----BEGIN X509 CRL-----/.test(text) || /PRIVATE KEY/.test(text)) throw new Error(`${config.ca.crl} is not a plain PEM CRL`);
        const metaRes = await get('ca/ca.json');
        const next = metaRes.status === 200 ? new Date((await metaRes.json()).crl?.nextUpdate ?? NaN) : null;
        if (next && !Number.isNaN(next.getTime()) && next.getTime() < Date.now()) throw new Error(`the CRL expired ${next.toISOString()}: run ca-cli bundle and update DARM_CA_CRL_PEM`);
        return next ? `valid until ${next.toISOString().slice(0, 10)}` : '';
      });
    }
  }
  if (check404) await check('unknown paths return a 404 that routes to the join page', async () => {
    const res = await get('no-such-page-' + Date.now());
    if (res.status !== 404) throw new Error(`expected 404, got ${res.status}`);
    if (!(await res.text()).includes('join')) throw new Error('the 404 page does not link to the join page');
  });
  for (const archive of config?.nodes ?? []) {
    await check(`archive ${archive} answers and allows this site's origin`, async () => {
      const res = await fetchFn(`${archive.replace(/\/+$/, '')}/v1/info`, { headers: { Origin: origin }, redirect: 'manual' });
      if (res.status !== 200) throw new Error(`/v1/info answered ${res.status}`);
      const allowed = res.headers.get('access-control-allow-origin');
      if (allowed !== origin) throw new Error(`CORS: allow-origin is ${allowed ?? 'missing'}, expected ${origin}; start the archive with --cors-origins ${origin}`);
      const info = await res.json();
      if (typeof info.chain !== 'string' || typeof info.genesis !== 'string') throw new Error('/v1/info is not a DARM-ANN archive response');
      return `chain ${info.chain}, height ${info.height}`;
    });
  }
  return { ok: results.every((r) => r.ok), results };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const args = process.argv.slice(2);
  // Local static servers do not serve 404.html the way Pages does.
  const check404 = !args.includes('--no-404-check');
  const base = args.find((a) => !a.startsWith('--'));
  if (!base || !/^https?:\/\//.test(base)) {
    console.error('usage: smoke-site.mjs <site base url> [--no-404-check]');
    process.exit(2);
  }
  smoke(base, { log: console.log, check404, ...(check404 ? {} : { retries: 0 }) }).then(({ ok, results }) => {
    console.log(`\n${results.filter((r) => r.ok).length}/${results.length} checks passed`);
    process.exit(ok ? 0 : 1);
  });
}
