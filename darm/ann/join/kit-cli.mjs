#!/usr/bin/env node
// Headless version of the join page: build a starter kit from a terminal or CI.
//
//   node kit-cli.mjs --site https://you.github.io/DARM-ANMN-LLM --out ./kit
//   node kit-cli.mjs --archive https://archive.example.org --out ./kit
//   node kit-cli.mjs --site https://you.github.io/DARM-ANMN-LLM --ca-sha256 <hex> --out ./kit
//   node kit-cli.mjs --archive https://10.77.0.1:8443 --ca-file ./root.pem --ca-sha256 <hex> --out ./kit
//
// `--site` is the address of a published node monitor / join site. The site's
// own config.json lists the archive URLs (the DARM_MONITOR_NODES repository
// variable) and any on-chain registries, so the archive is found for you, the
// same way the join page finds it. `--archive` skips that and names one.
//
// Private CA: when the site is the cluster's trust anchor (its config.json has
// a "ca" entry) the node fetches the root certificate from the site, checks it
// against the pinned SHA-256 and uses it to verify a private-network archive.
// Pass --ca-sha256, the fingerprint your operator gave you out of band, so a
// tampered site cannot substitute its own root. On a machine with no route to
// the site, carry root.pem over and pass --ca-file. The root is written to the
// kit as darm-ca.pem; it is only ever used to verify the archive.
//
// It reuses the join page's code: the archive's /v1/info is validated before
// anything is written, and nothing secret ever goes into the files. A read
// token (only needed for private archives) is read from a file, never from
// argv, and is only ever sent to the archive named with --archive.

import { chmodSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { onChainArchives } from './chain.js';
import { DEFAULT_WORKLOADS, FORM_FACTORS, PROFILES, WORKLOADS, envFile, joinScript, normalizeArchive, validateChoices } from './kit.js';
import { connect } from './net.js';
import { candidateArchives } from './settings.js';
import { acceptRoot, sitePath, trustedFetch } from './trust.js';

const MAX_CONFIG_BYTES = 64 * 1024;

const USAGE = `usage: kit-cli.mjs (--site URL | --archive URL) --out DIR [options]
  --site URL           published monitor/join site; its config.json supplies the archive(s)
  --archive URL        use this archive directly (https; http only for localhost)
  --out DIR            where to write darm-join.env and join.sh
  --profile NAME       light | balanced | full (default balanced)
  --form-factor TYPE   ${FORM_FACTORS.join(' | ')} (default server)
  --workloads LIST     comma-separated from: ${WORKLOADS.join(', ')} (default ${DEFAULT_WORKLOADS.join(',')})
  --read-token-file F  file holding a read token, for a private archive (sent only to --archive)
  --ca-file F          root certificate (PEM) to trust for the archive's TLS, for a machine with no route to the site
  --ca-sha256 HEX      the root's SHA-256 fingerprint as your operator gave it to you (overrides what the site says)
`;

function parseArgs(argv) {
  const out = {};
  const flags = ['site', 'archive', 'out', 'profile', 'form-factor', 'workloads', 'read-token-file', 'ca-file', 'ca-sha256'];
  for (let i = 0; i < argv.length; i += 2) {
    const name = argv[i]?.replace(/^--/, '');
    if (!argv[i]?.startsWith('--') || !flags.includes(name)) throw new Error(`unknown option ${argv[i]}\n${USAGE}`);
    if (argv[i + 1] === undefined || argv[i + 1].startsWith('--')) throw new Error(`--${name} needs a value`);
    out[name] = argv[i + 1];
  }
  if (!out.out) throw new Error(`--out is required\n${USAGE}`);
  if (!out.site === !out.archive) throw new Error(`give exactly one of --site or --archive\n${USAGE}`);
  return out;
}

async function siteConfig(site, fetchFn) {
  const base = normalizeArchive(site);
  const res = await fetchFn(`${base}/config.json`, { credentials: 'omit', signal: AbortSignal.timeout(8000) });
  if (!res.ok) throw new Error(`${base}/config.json answered ${res.status}: is that a published DARM-ANN site?`);
  const text = await res.text();
  if (text.length > MAX_CONFIG_BYTES) throw new Error('the site config is unreasonably large');
  const config = JSON.parse(text);
  if (!config || typeof config !== 'object') throw new Error('the site config is not an object');
  return config;
}

function readTokenFile(path) {
  if (process.platform !== 'win32' && statSync(path).mode & 0o077) throw new Error(`${path} is readable by other users; run: chmod 600 ${path}`);
  const token = readFileSync(path, 'utf8').trim();
  if (!token || /\s/.test(token)) throw new Error(`${path} must hold a single token`);
  return token;
}

async function loadRoot(args, config, base, fetchFn) {
  if (args['ca-file']) {
    return acceptRoot(readFileSync(args['ca-file'], 'utf8'), { pin: args['ca-sha256'], siteSha256: config?.ca?.sha256 });
  }
  if (!config?.ca) {
    if (args['ca-sha256']) throw new Error('--ca-sha256 was given but the site publishes no CA; pass --ca-file to supply the root');
    return null;
  }
  const res = await fetchFn(`${base}/${sitePath(config.ca.root)}`, { credentials: 'omit', signal: AbortSignal.timeout(8000) });
  if (!res.ok) throw new Error(`the site's CA root answered ${res.status}`);
  const text = await res.text();
  if (text.length > MAX_CONFIG_BYTES) throw new Error('the site CA file is unreasonably large');
  return acceptRoot(text, { pin: args['ca-sha256'], siteSha256: config.ca.sha256 });
}

/** Everything the CLI does, with its effects injected so tests need no network or disk. */
export async function main(argv, { fetchFn = fetch, log = console.log } = {}) {
  const args = parseArgs(argv);
  const profile = PROFILES[args.profile ?? 'balanced'];
  if (!profile) throw new Error(`--profile must be one of ${Object.keys(PROFILES).join(', ')}`);
  const workloads = args.workloads ? args.workloads.split(',').map((w) => w.trim()).filter(Boolean) : DEFAULT_WORKLOADS;
  // Check the options before touching the network.
  const choices = validateChoices({ formFactor: args['form-factor'] ?? 'server', workloads, sharePct: profile.sharePct, requireCharging: profile.requireCharging });

  let candidates;
  let tokenFor = null;
  let root = null;
  let archiveFetch = fetchFn;
  if (args.archive) {
    candidates = [args.archive];
    tokenFor = args.archive;
    root = await loadRoot(args, null, null, fetchFn);
    if (root) archiveFetch = trustedFetch(root.pem);
  } else {
    const config = await siteConfig(args.site, fetchFn);
    root = await loadRoot(args, config, normalizeArchive(args.site), fetchFn);
    if (root) archiveFetch = trustedFetch(root.pem);
    const onChain = await onChainArchives(config.onchain ?? [], { fetchFn });
    candidates = candidateArchives({ archive: '' }, config, onChain);
    if (!candidates.length) {
      throw new Error('that site lists no archive. Its operator has not set DARM_MONITOR_NODES; pass --archive instead.');
    }
  }
  const readToken = args['read-token-file'] ? readTokenFile(args['read-token-file']) : '';
  const result = await connect(candidates, { readToken, tokenFor, fetchFn: archiveFetch });

  mkdirSync(args.out, { recursive: true, mode: 0o700 });
  writeFileSync(join(args.out, 'darm-join.env'), envFile(result.network, choices, result.archive, { ca: Boolean(root) }), { mode: 0o600 });
  writeFileSync(join(args.out, 'join.sh'), joinScript(result.network, { ca: Boolean(root) }), { mode: 0o755 });
  if (root) writeFileSync(join(args.out, 'darm-ca.pem'), root.pem, { mode: 0o644 }); // public certificate
  chmodSync(join(args.out, 'join.sh'), 0o755);
  log(`chain:    ${result.network.chain}`);
  log(`genesis:  ${result.network.genesis}   (compare with your operator's value before joining)`);
  log(`archive:  ${result.archive}${result.tried > 1 ? ' (a fallback)' : ''}${result.via ? ` (found on-chain via ${result.via})` : ''}`);
  if (root) {
    log(`ca:       ${root.sha256}${root.pinned ? '   (matches the fingerprint you pinned)' : '   (NOT pinned: compare with your operator\'s value, or pass --ca-sha256)'}`);
  }
  log(`wrote:    ${join(args.out, 'darm-join.env')}, ${join(args.out, 'join.sh')}${root ? `, ${join(args.out, 'darm-ca.pem')}` : ''}`);
  log('next:     bash join.sh   (needs mesh-llm and darm-node on PATH; see darm/docs/DEVELOPER-SETUP.md)');
  return result;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).catch((error) => {
    const detail = error.failures?.map((f) => `  ${f.archive}: ${f.reason}`).join('\n');
    console.error(`kit-cli: ${error.message}${detail ? `\n${detail}` : ''}`);
    process.exit(1);
  });
}
