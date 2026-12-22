#!/usr/bin/env node
// Private CA for a DARM-ANN cluster on a network that cannot use public CAs
// (a LAN, a lab, an air-gapped site).
//
//   ca-cli.mjs init   --dir D --permit-ip 10.77.0.0/24 [--permit-dns .lan] [--name "DARM Root"] [--days 1095]
//   ca-cli.mjs issue  --dir D --out OUT (--ip 10.77.0.1,... | --dns host.lan,...) [--csr FILE] [--days 30]
//   ca-cli.mjs revoke --dir D --cert leaf.pem
//   ca-cli.mjs bundle --dir D --out PUBLIC_DIR
//   ca-cli.mjs verify --root root.pem --cert leaf.pem (--ip 10.77.0.1 | --dns host.lan) [--crl crl.pem]
//
// Where the pieces live, and why:
//   - The root PRIVATE KEY is created in --dir (mode 0600) and nowhere else. It
//     is refused inside a git checkout so it cannot be committed, and it is
//     never written by `bundle`. Signing is an offline, operator-side act.
//   - GitHub Pages only ever receives the `bundle` output: the root certificate,
//     its CRL and a small ca.json. Those are public data. Pages is the trust
//     anchor's distribution point, not a signer, because a static public site
//     can neither hold a key nor sign a request.
//   - The root carries X.509 name constraints, so even a stolen key can only
//     vouch for the addresses and names the operator permitted at `init`.
//   - Leaf certificates are short-lived (at most 90 days, 30 by default). Most
//     TLS clients do not fetch CRLs, so expiry is the dependable revocation.
//
// Uses the `openssl` command line tool; Node cannot sign certificates itself.

import { execFile } from 'node:child_process';
import { X509Certificate } from 'node:crypto';
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync, copyFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { promisify } from 'node:util';

const run = promisify(execFile);
const MAX_LEAF_DAYS = 90;
const DEFAULT_LEAF_DAYS = 30;
const MAX_ROOT_DAYS = 3650;
const IPV4 = /^(?:\d{1,3}\.){3}\d{1,3}$/;
const HOST = /^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?(\.[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?)*$/;

const openssl = async (args, opts = {}) => {
  try {
    return (await run('openssl', args, { timeout: 30_000, ...opts })).stdout;
  } catch (error) {
    throw new Error(`openssl ${args[0]} failed: ${(error.stderr || error.message).trim().split('\n').slice(-2).join(' ')}`);
  }
};

function octets(ip) {
  const parts = ip.split('.').map(Number);
  if (!IPV4.test(ip) || parts.some((p) => p > 255)) throw new Error(`not an IPv4 address: ${ip}`);
  return parts;
}

/** "10.77.0.0/24" -> [address, dotted netmask] for an openssl nameConstraints entry. */
export function cidrToConstraint(cidr) {
  const [addr, bits = '32'] = String(cidr).split('/');
  const n = Number(bits);
  if (!Number.isInteger(n) || n < 8 || n > 32) throw new Error(`prefix length must be 8 to 32: ${cidr}`);
  const a = octets(addr);
  const mask = [0, 0, 0, 0].map((_, i) => Math.max(0, Math.min(8, n - i * 8))).map((b) => (0xff << (8 - b)) & 0xff);
  const net = a.map((v, i) => v & mask[i]);
  return `${net.join('.')}/${mask.join('.')}`;
}

function parseArgs(argv, valueFlags) {
  const out = {};
  for (let i = 0; i < argv.length; i += 2) {
    const name = argv[i]?.replace(/^--/, '');
    if (!argv[i]?.startsWith('--') || !valueFlags.includes(name)) throw new Error(`unknown option ${argv[i]}`);
    if (argv[i + 1] === undefined || argv[i + 1].startsWith('--')) throw new Error(`--${name} needs a value`);
    out[name] = argv[i + 1];
  }
  return out;
}

const need = (args, ...names) => {
  for (const n of names) if (!args[n]) throw new Error(`--${n} is required`);
};

function insideGitCheckout(path) {
  for (let dir = resolve(path); ; dir = dirname(dir)) {
    if (existsSync(join(dir, '.git'))) return true;
    if (dirname(dir) === dir) return false;
  }
}

const sha256 = (pem) => new X509Certificate(pem).fingerprint256.replace(/:/g, '').toLowerCase();

function caConfig(dir) {
  return `[ ca ]
default_ca = CA_default
[ CA_default ]
dir = ${dir}
database = $dir/index.txt
new_certs_dir = $dir/newcerts
serial = $dir/serial
crlnumber = $dir/crlnumber
certificate = $dir/root.pem
private_key = $dir/root.key
default_md = sha256
default_crl_days = 14
unique_subject = no
copy_extensions = none
policy = policy_any
[ policy_any ]
commonName = supplied
`;
}

export async function init({ dir, 'permit-ip': permitIp, 'permit-dns': permitDns, name = 'DARM-ANN Root CA', days = '1095' }) {
  need({ dir, 'permit-ip': permitIp }, 'dir', 'permit-ip');
  const d = resolve(dir);
  if (insideGitCheckout(d)) throw new Error(`${d} is inside a git checkout; the CA key must live outside any repository`);
  if (existsSync(join(d, 'root.key'))) throw new Error(`${d} already holds a CA; refusing to overwrite it`);
  const life = Number(days);
  if (!Number.isInteger(life) || life < 30 || life > MAX_ROOT_DAYS) throw new Error(`--days must be 30 to ${MAX_ROOT_DAYS}`);
  if (!/^[\w .-]{1,64}$/.test(name)) throw new Error('--name must be 1 to 64 plain characters');

  const constraints = [];
  for (const cidr of permitIp.split(',')) constraints.push(`permitted;IP:${cidrToConstraint(cidr.trim())}`);
  for (const dns of (permitDns ?? '').split(',').filter(Boolean)) {
    if (!HOST.test(dns.replace(/^\./, ''))) throw new Error(`bad DNS constraint: ${dns}`);
    constraints.push(`permitted;DNS:${dns}`);
  }
  mkdirSync(d, { recursive: true, mode: 0o700 });
  mkdirSync(join(d, 'newcerts'), { mode: 0o700 });
  writeFileSync(join(d, 'index.txt'), '');
  writeFileSync(join(d, 'serial'), '1000\n');
  writeFileSync(join(d, 'crlnumber'), '1000\n');
  writeFileSync(join(d, 'openssl.cnf'), caConfig(d));
  const key = join(d, 'root.key');
  await openssl(['genpkey', '-algorithm', 'EC', '-pkeyopt', 'ec_paramgen_curve:P-256', '-out', key]);
  chmodSync(key, 0o600);
  const ext = join(d, 'root.ext');
  writeFileSync(ext, `basicConstraints = critical,CA:TRUE,pathlen:0\nkeyUsage = critical,keyCertSign,cRLSign\nsubjectKeyIdentifier = hash\nnameConstraints = critical,${constraints.join(',')}\n`);
  // Self-sign from a CSR so the name constraints in root.ext are applied on every OpenSSL build.
  const csr = join(d, 'root.csr');
  await openssl(['req', '-new', '-key', key, '-subj', `/CN=${name}`, '-out', csr]);
  await openssl(['x509', '-req', '-in', csr, '-signkey', key, '-sha256', '-days', String(life), '-extfile', ext, '-out', join(d, 'root.pem')]);
  await regenerateCrl(d);
  return { dir: d, sha256: sha256(readFileSync(join(d, 'root.pem'))), constraints };
}

async function regenerateCrl(d) {
  await openssl(['ca', '-config', join(d, 'openssl.cnf'), '-gencrl', '-out', join(d, 'crl.pem')]);
}

function sans({ ip, dns }) {
  const list = [];
  for (const v of (ip ?? '').split(',').filter(Boolean)) list.push(`IP:${octets(v.trim()).join('.')}`);
  for (const v of (dns ?? '').split(',').filter(Boolean)) {
    if (!HOST.test(v.trim())) throw new Error(`bad DNS name: ${v}`);
    list.push(`DNS:${v.trim()}`);
  }
  if (!list.length) throw new Error('give at least one --ip or --dns');
  if (list.length > 8) throw new Error('at most 8 names per certificate');
  return list;
}

export async function issue({ dir, out, ip, dns, csr, days = String(DEFAULT_LEAF_DAYS) }) {
  need({ dir, out }, 'dir', 'out');
  const d = resolve(dir);
  if (!existsSync(join(d, 'root.key'))) throw new Error(`${d} holds no CA; run init first`);
  const life = Number(days);
  if (!Number.isInteger(life) || life < 1 || life > MAX_LEAF_DAYS) throw new Error(`--days must be 1 to ${MAX_LEAF_DAYS}: short-lived certificates are the revocation story`);
  const names = sans({ ip, dns });
  const o = resolve(out);
  mkdirSync(o, { recursive: true, mode: 0o700 });
  let request = csr ? resolve(csr) : null;
  if (!request) {
    // The leaf key is generated here only for convenience; pass --csr to keep it on the node.
    await openssl(['genpkey', '-algorithm', 'EC', '-pkeyopt', 'ec_paramgen_curve:P-256', '-out', join(o, 'server.key')]);
    chmodSync(join(o, 'server.key'), 0o600);
    request = join(o, 'server.csr');
    await openssl(['req', '-new', '-key', join(o, 'server.key'), '-subj', '/CN=DARM-ANN server', '-out', request]);
  }
  // Names come from the command line, never from the request, so a CSR cannot ask for more.
  // The CN is deliberately not a hostname: OpenSSL applies DNS name constraints to a hostname-like CN.
  const ext = join(o, 'server.ext');
  writeFileSync(ext, `basicConstraints = critical,CA:FALSE\nkeyUsage = critical,digitalSignature\nextendedKeyUsage = serverAuth\nsubjectAltName = ${names.join(',')}\n`);
  const cert = join(o, 'server.pem');
  await openssl(['ca', '-batch', '-notext', '-config', join(d, 'openssl.cnf'), '-days', String(life), '-extfile', ext, '-in', request, '-out', cert]);
  copyFileSync(join(d, 'root.pem'), join(o, 'root.pem'));
  const x = new X509Certificate(readFileSync(cert));
  return { cert, key: csr ? null : join(o, 'server.key'), serial: x.serialNumber, notAfter: x.validTo, names };
}

export async function revoke({ dir, cert }) {
  need({ dir, cert }, 'dir', 'cert');
  const d = resolve(dir);
  await openssl(['ca', '-config', join(d, 'openssl.cnf'), '-revoke', resolve(cert)]);
  await regenerateCrl(d);
  return { revoked: new X509Certificate(readFileSync(resolve(cert))).serialNumber };
}

/** Write the public files only. Refuses if anything it is about to publish holds key material. */
export async function bundle({ dir, out }) {
  need({ dir, out }, 'dir', 'out');
  const d = resolve(dir);
  await regenerateCrl(d);
  const rootPem = readFileSync(join(d, 'root.pem'), 'utf8');
  const crlPem = readFileSync(join(d, 'crl.pem'), 'utf8');
  for (const text of [rootPem, crlPem]) if (/PRIVATE KEY/.test(text)) throw new Error('refusing to publish: private key material found');
  const root = new X509Certificate(rootPem);
  const crlText = await openssl(['crl', '-in', join(d, 'crl.pem'), '-noout', '-lastupdate', '-nextupdate']);
  const meta = {
    name: root.subject.replace(/^CN=/, ''),
    sha256: sha256(rootPem),
    notBefore: new Date(root.validFrom).toISOString(),
    notAfter: new Date(root.validTo).toISOString(),
    crl: Object.fromEntries(crlText.trim().split('\n').map((l) => l.split('=').map((s) => s.trim())).map(([k, v]) => [k === 'lastUpdate' ? 'thisUpdate' : k, new Date(v).toISOString()])),
    note: 'Public trust anchor only. The signing key is held offline by the operator.',
  };
  const o = resolve(out);
  mkdirSync(o, { recursive: true });
  writeFileSync(join(o, 'root.pem'), rootPem);
  writeFileSync(join(o, 'crl.pem'), crlPem);
  writeFileSync(join(o, 'ca.json'), `${JSON.stringify(meta, null, 2)}\n`);
  return { out: o, ...meta };
}

export async function verify({ root, cert, ip, dns, crl }) {
  need({ root, cert }, 'root', 'cert');
  if (!ip === !dns) throw new Error('give exactly one of --ip or --dns');
  const args = ['verify', '-CAfile', resolve(root), '-purpose', 'sslserver', ip ? '-verify_ip' : '-verify_hostname', ip ?? dns];
  if (crl) {
    // -CRLfile alone is ignored unless checking is on.
    args.push('-crl_check', '-CRLfile', resolve(crl));
  }
  args.push(resolve(cert));
  const out = await openssl(args).catch((e) => { throw new Error(`not valid: ${e.message}`); });
  return { ok: /: OK/.test(out) };
}

const COMMANDS = {
  init: [init, ['dir', 'permit-ip', 'permit-dns', 'name', 'days']],
  issue: [issue, ['dir', 'out', 'ip', 'dns', 'csr', 'days']],
  revoke: [revoke, ['dir', 'cert']],
  bundle: [bundle, ['dir', 'out']],
  verify: [verify, ['root', 'cert', 'ip', 'dns', 'crl']],
};

export async function main(argv, log = console.log) {
  const entry = COMMANDS[argv[0]];
  if (!entry) throw new Error(`usage: ca-cli.mjs <${Object.keys(COMMANDS).join('|')}> [options]; see the header of this file`);
  const [fn, flags] = entry;
  const result = await fn(parseArgs(argv.slice(1), flags));
  log(JSON.stringify(result, null, 2));
  return result;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(`ca-cli: ${error.message}`);
    process.exit(1);
  });
}
