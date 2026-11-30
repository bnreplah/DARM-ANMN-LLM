import { normalizeArchive, validateInfo } from './kit.js';

/**
 * Try each candidate archive in order and return the first that answers with
 * a well-formed /v1/info. A user-chosen archive that fails is reported, not
 * silently replaced, because pointing at a different cluster than the one the
 * user typed would be surprising.
 */
export async function connect(candidates, { readToken = '', tokenFor = null, fetchFn = fetch, timeoutMs = 8000 } = {}) {
  const failures = [];
  // A token the user entered for their own archive is a secret for that
  // archive only: never send it to the site's fallback or on-chain archives.
  let tokenArchive = null;
  if (tokenFor) {
    try {
      tokenArchive = normalizeArchive(tokenFor);
    } catch {
      tokenArchive = '\0'; // unusable archive: the token goes nowhere
    }
  }
  for (const [index, candidate] of candidates.entries()) {
    const raw = typeof candidate === 'string' ? candidate : candidate.url;
    let archive;
    try {
      archive = normalizeArchive(raw);
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), timeoutMs);
      const res = await fetchFn(`${archive}/v1/info`, {
        // Only to the archive the token was entered for; never by default.
        headers: readToken && tokenArchive && archive === tokenArchive ? { authorization: `Bearer ${readToken}` } : {},
        signal: controller.signal,
        credentials: 'omit',
      }).finally(() => clearTimeout(timer));
      if (res.status === 401 || res.status === 403) throw new Error('needs a read token');
      if (!res.ok) throw new Error(`answered ${res.status}`);
      const network = validateInfo(await res.json());
      if (candidate.genesis && network.genesis !== candidate.genesis) throw new Error('genesis does not match the registry');
      return { archive, network, tried: index + 1, failures, via: candidate.via ?? null };
    } catch (error) {
      failures.push({ archive: raw, reason: error.message });
    }
  }
  const err = new Error('no archive answered');
  err.failures = failures;
  throw err;
}
