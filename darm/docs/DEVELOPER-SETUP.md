# DARM-ANN-LLM developer setup

Everything a developer needs to build the system, run a small network on one
machine, publish the monitor and join site, join devices, and run every test
suite. Commands marked **verified** were run against the real binaries while
this guide was written; the few things that could not be run in that
environment are listed under [What is verified, and what is not](#what-is-verified-and-what-is-not).

- [1. The pieces](#1-the-pieces)
- [2. The archive URL, explained](#2-the-archive-url-explained)
- [3. How a node gets added to the network](#3-how-a-node-gets-added-to-the-network)
- [4. Build](#4-build)
- [5. Run a network on one machine](#5-run-a-network-on-one-machine)
- [6. Publish the monitor and join site](#6-publish-the-monitor-and-join-site)
- [7. Join a device](#7-join-a-device)
- [8. Confirm it works](#8-confirm-it-works)
- [9. Run the tests](#9-run-the-tests)
- [10. Deploy for real](#10-deploy-for-real)
- [11. Tokens and secrets](#11-tokens-and-secrets)
- [12. Troubleshooting](#12-troubleshooting)
- [What is verified, and what is not](#what-is-verified-and-what-is-not)
- [Visitor presence](#visitor-presence-optional-off-by-default)

## 1. The pieces

```text
   phone / laptop / server                          you (the operator)
 ┌─────────────────────────┐   mesh join token    ┌─────────────────────────┐
 │ mesh-llm + DARM plugin  │◄────────────────────►│ mesh-llm + DARM plugin  │ (validators)
 │  - OpenAI API  :9337    │  encrypted p2p (QUIC) │  - signs blocks, votes  │
 │  - console/API :3131    │  gossip of signed     │  - mirrors finalized    │
 │  - signed memory/ledger │  entries and adverts  │    blocks to the archive│
 └─────────────────────────┘                       └───────────┬─────────────┘
                                                      write token│(operator only)
        ┌──────────────────────┐   reads /v1/info,        ┌─────▼──────────────┐
        │ static website       │   blocks, proofs         │ archive: darm-node │  :8088
        │ (GitHub Pages)       │─────────────────────────►│ verifying replica  │
        │  /         monitor   │   needs CORS for its     │ of ONE chain       │
        │  /join/    join page │   origin                 └────────────────────┘
        │  /companion/ phone   │   config.json lists the archive URL(s)
        └──────────────────────┘
```

| Piece | What it is | Where |
|---|---|---|
| **Node** | `mesh-llm` with the DARM plugin built in. Serves the OpenAI API (`:9337`), the console and plugin API (`:3131`), keeps signed memory and a ledger replica, advertises its CPU/GPU to the compute pool. | `mesh/`, `darm/crates/` |
| **Validator** | A node whose id is in the chain's validator list. It proposes and votes on blocks; a block is final once validators holding more than 2/3 of the weight attest. | same binary, configured |
| **Archive** | `darm-node`: a *non-voting*, verifying copy of one chain. Everything on this page about "the archive URL" is about this. | `darm/ann/server` |
| **Site** | Static pages, no backend: the node **monitor** (`/`), the **join page** (`/join/`) and the **phone app** (`/companion/`). Published to GitHub Pages. | `darm/ann/monitor`, `join`, `companion` |
| **Registry** (optional) | A contract that publishes a network's archive URLs on-chain, so a device can find them without trusting the website. | `darm/ann/contracts` |
| **Harness²** (optional) | Recursive agent harnessing built into the design. | `darm/harness`, `darm/harness2` |

Ports: `9337` OpenAI API, `3131` console and plugin API (`/api/plugins/darm/tools/<name>`),
`8088` archive (loopback by default).

## 2. The archive URL, explained

An **archive** is a `darm-node` process. It holds a verified copy of one chain's
finalized ledger and its shared memories, re-checking every signature, quorum and
state change itself. The **archive URL** is just its HTTPS address, for example
`https://archive.example.org`. It is used for four things:

1. **Telling a new device which network it is joining.** `GET /v1/info` returns the chain
   name, the genesis hash, the genesis validators, the feature activation heights and the
   current height. The join page and `kit-cli` turn that into `DARM_CHAIN_NAME`,
   `DARM_VALIDATORS` and `DARM_ACTIVATE` for the new node. Without an archive, those would
   be pasted by hand.
2. **Being the thing the monitor and phone app read.** The monitor draws the network from
   the archive's blocks. The phone app is a light client: it re-verifies the signatures and
   quorum itself, so it does not have to trust the archive.
3. **A durable copy.** The operator's *own* nodes push finalized blocks and shared
   memories to it (`DARM_ARCHIVE_URL` plus a write token). It also produces the
   checkpoints that get anchored on Ethereum.
4. **Enrolling phones.** A phone signs an enrollment with its own key and the archive
   records it (optionally gated by an enrollment token).

What it is **not**: it is not a login or registration server for nodes, and a node does not
need it to run. It cannot forge anything, because every record carries its own signature;
at worst it can withhold data. That is why the join page shows you the **genesis hash** to
compare with your operator's, and why a read token for your own archive is never sent to
any other archive.

### Where the archive URL comes from, automatically

The published site has a `config.json` at its root. The Pages workflow writes it from the
repository variable **`DARM_MONITOR_NODES`** (a comma-separated list of archive URLs).
The join page, the monitor and the phone app all read that file from their own origin, so a
visitor never types an archive URL:

```text
visitor opens  https://<you>.github.io/<repo>/join/
   page reads  /join/config.json        →  {"nodes": ["https://archive.example.org"]}
   page reads  https://archive.example.org/v1/info   →  chain, genesis, validators
   page builds the starter kit for that chain
```

This is **verified** end to end in a real browser against a local site and archive (see
[section 6](#6-publish-the-monitor-and-join-site)). Order of preference: an archive the user
typed in Settings, then the site's list, then archives found on-chain via the registry.

The same discovery works from a terminal, for developers and CI, with no browser:

```bash
node darm/ann/join/kit-cli.mjs --site https://<you>.github.io/<repo> --out ./kit
```

If a site publishes **no** archive (the variable is unset), the page asks for one in
Settings, and `kit-cli --site` stops with a message naming `DARM_MONITOR_NODES`.

## 3. How a node gets added to the network

There is no call to the monitor and no account. Four independent things happen:

1. **Identity (local).** The node makes an Ed25519 key (`identity.key`); the node id is its
   public key. `join.sh` and `darm-node keygen` do this. Back the key up: it is your identity
   and your credits.
2. **Mesh connection.** The node connects to other nodes with a **mesh join token**
   (`mesh-llm serve --join <token>`). That token is connectivity information, *not* an
   authorization credential (see `mesh/docs/MESHES.md`), and it is separate from the DARM
   chain.
3. **Ledger registration (automatic).** Once running, the node signs a `NodeRegistration`
   entry and gossips it. A validator includes it in a block; once the block is final the
   node is on the chain, and every archive that mirrors the chain, and so the monitor, can
   see it. This only travels when the chain has **more than one validator**, and DARM gossip
   is off on a public mesh unless `DARM_ALLOW_PUBLIC_GOSSIP=1`.
4. **Compute advert (automatic).** Every minute (slower on battery) the node gossips a
   signed advert of the CPU/GPU it offers, so jobs can be planned onto it.

Authentication is signatures, not a login. The only "register with a server" step is a
phone's enrollment with the archive.

## 4. Build

Prerequisites (this is what the build was verified with): Linux, Rust stable (edition
2024; tested with 1.97), `cmake` and a C/C++ compiler, `git`, `curl`. For the tests also
Node.js 22+ and Python 3.12. The repository's `.cargo/config.toml` asks for `sccache`;
without it, set `RUSTC_WRAPPER=` as below.

```bash
git clone https://github.com/bnreplah/DARM-ANMN-LLM && cd DARM-ANMN-LLM
export RUSTC_WRAPPER=                                    # skip sccache if you do not have it
cargo build --locked -p mesh-llm --no-default-features   # the node (headless, no web UI); ~10 min the first time
(cd darm/ann/server && cargo build --locked)             # the archive and key tool, darm-node
export PATH="$PWD/target/debug:$PWD/darm/ann/server/target/debug:$PATH"
```

`--no-default-features` skips the bundled web console so you do not need Node 24 to build;
use `just build` (see the root README) for the full product with GPU runtimes. For
developing and testing DARM, the headless build is enough: `mesh-llm serve` starts without
a model and the whole DARM plugin works.

## 5. Run a network on one machine

All values below are examples. Everything under `~/darm-lab` is local.

### 5.1 Create the validators' identities and define the chain

A chain is defined by its **name** and its **validator list**. Everyone (nodes, archive,
join kits) must use identical values.

```bash
mkdir -p ~/darm-lab/{v1,v2,v3,archive}
for n in v1 v2 v3; do darm-node keygen --out ~/darm-lab/$n/identity.key; done   # each prints a node id
```

Note the three ids (64 hex characters each) and join them with commas:

```bash
export DARM_CHAIN_NAME=lab
export DARM_VALIDATORS=<id-v1>,<id-v2>,<id-v3>
```

A single-validator chain works for trying the archive and the join page, but non-validator
nodes' registrations are only gossiped when there is more than one validator, so use three
for anything that exercises gossip.

### 5.2 Start the archive

```bash
darm/ann/scripts/gen-token.sh ~/darm-lab/archive/write.token        # a 256-bit write token, mode 0600
darm-node serve --chain-name "$DARM_CHAIN_NAME" --validators "$DARM_VALIDATORS" \
  --data-dir ~/darm-lab/archive/data --write-token-file ~/darm-lab/archive/write.token \
  --listen 127.0.0.1:8088 --cors-origins http://127.0.0.1:8000
curl -s http://127.0.0.1:8088/v1/info      # chain, genesis, validators, height 0, "writes_enabled": true
```

`--cors-origins` is the exact origin of the site that will read it (section 6), with no
wildcard and no path; it allows `GET` only. Without `--write-token-file` the archive is
read-only.

### 5.3 Start the validator nodes (the operator's own nodes)

One terminal per validator. These are *your* nodes, so they get the archive's write token and
mirror finalized blocks to the archive. Give each its own data directory, ports and, if they
share a machine, its own `HOME` (mesh-llm keeps its identity under `~/.mesh-llm`).

```bash
# validator 1 (use 2 and 3 for the others, with different ports)
export HOME=~/darm-lab/v1/home; mkdir -p "$HOME"
export DARM_DATA_DIR=~/darm-lab/v1                                  # holds identity.key from 5.1
export DARM_ARCHIVE_URL=http://127.0.0.1:8088
export DARM_ARCHIVE_TOKEN_FILE=~/darm-lab/archive/write.token       # BOTH are needed, or the plugin will not start
export DARM_SHARE=1                                                 # share memories over the ledger
mesh-llm serve --port 9337 --console 3131          # add --model <model> to serve an LLM
```

On startup the first node logs `Invite created for mesh <id>: <token>` (**verified**). The other
validators join it with `mesh-llm serve --join <token> --port 9338 --console 3132` (and so on); treat
the token as sensitive connection information. Read `mesh/docs/MESHES.md` for tokens, publishing and admission policy.
Confirm a node's DARM plugin is up and see its id:

```bash
curl -s -X POST http://127.0.0.1:3131/api/plugins/darm/tools/darm_status \
  -H 'Content-Type: application/json' -d '{}' | jq '{node_id, role, ledger: .ledger.height}'
```

The DARM plugin API is on the console port (**3131**); the OpenAI port (9337) answers `503`
for `/api/plugins`.

Consensus mode (`DARM_CONSENSUS`, default `one-vote`; `locking` is the lock-based BFT mode
that survives an equivocating proposer) must be identical on every validator; see "Consensus" in
`darm/README.md`.

### 5.4 What a *joining* node needs (and does not)

A device joining someone else's network needs the chain name, the validator ids, the
genesis hash to check, and a mesh join token. It does **not** need the archive URL at run
time, and it must **not** be given the archive's write token. The starter kit therefore
contains no archive setting and no secret.

## 6. Publish the monitor and join site

### Locally, to see it now

```bash
DARM_MONITOR_NODES=http://127.0.0.1:8088 darm/ann/scripts/serve-site.sh 8000
# monitor: http://127.0.0.1:8000/     join: http://127.0.0.1:8000/join/     phone app: /companion/
```

This assembles exactly the files the Pages workflow publishes. **Verified:** the join page
opens, reads `config.json`, reaches the archive with nothing typed in, shows the chain name,
genesis hash and validators, and logs no console errors. The archive must list this origin
in `--cors-origins` (5.2).

### On GitHub Pages

1. **Settings, Pages, Build and deployment, Source: GitHub Actions.** (A private repository
   needs a paid plan for Pages; otherwise make it public.)
2. **Settings, Secrets and variables, Actions, Variables:** add `DARM_MONITOR_NODES` with
   your public HTTPS archive URL(s), comma-separated. Optionally `DARM_ONCHAIN_REGISTRIES`
   (a JSON array; see `darm/ann/contracts/README.md`).
3. Push to `main` (or run the *DARM-ANN node monitor and companion (GitHub Pages)* workflow).
   It tests, assembles and deploys the site and a `404.html` that routes visitors to `/join/`.
4. Check `https://<you>.github.io/<repo>/config.json` lists your archive, then open `/join/`.
5. The archive must allow the site's origin: `--cors-origins https://<you>.github.io`. The
   archive must be reachable over **HTTPS** from visitors' browsers (section 10).
6. Optional: set the repository's *Website* field (About, gear icon) to the join page URL.

## 7. Join a device

From a browser: open `/join/`, pick how much to share (Light, Balanced, Full) and the
device type, download `darm-join.env` and `join.sh`, then:

```bash
bash join.sh      # makes identity.key (once), prints the node id, asks for the mesh join token
```

From a terminal or CI, with no browser:

```bash
node darm/ann/join/kit-cli.mjs --site https://<you>.github.io/<repo> --out ./kit --profile balanced
# or name the archive directly:
node darm/ann/join/kit-cli.mjs --archive https://archive.example.org --out ./kit
# private archive: put its read token in a 0600 file; it is sent only to --archive
node darm/ann/join/kit-cli.mjs --archive https://archive.example.org --read-token-file ./read.token --out ./kit
```

`join.sh` needs `mesh-llm` and `darm-node` on the `PATH` (section 4). It never uses
`--auto`, which in mesh-llm means "join the best *public* mesh". It runs `mesh-llm serve
--join "$TOKEN"` with the token you paste, or a private `mesh-llm serve` if you leave it empty.

Phones: open `/companion/` (it can be installed as an app); it pairs with the archive,
verifies the ledger itself and logs verification work.

## 8. Confirm it works

```bash
# the node and its plugin
curl -s -X POST localhost:3131/api/plugins/darm/tools/darm_status -H 'Content-Type: application/json' -d '{}' | jq .node_id
curl -s -X POST localhost:3131/api/plugins/darm/tools/darm_resources -H 'Content-Type: application/json' -d '{}' | jq .available
curl -s localhost:9337/v1/models | jq '.data[].id'      # includes "darm" once a model is served
# the archive (height rises as validators finalize blocks)
curl -s localhost:8088/v1/info | jq '{chain, height, validators: (.validators|length)}'
# the compute pool and harness
node darm/ann/join/kit-cli.mjs --archive http://127.0.0.1:8088 --out /tmp/kit && cat /tmp/kit/darm-join.env
darm-harness demo --depth 3 --output /tmp/h3        # see darm/harness/README.md
```

Open the monitor: validators and any node that has authored something in recent blocks
appear as a live graph. Nodes that only gossip are not visible to an archive, so they are
not drawn.

## 9. Run the tests

| Suite | Command | What it covers |
|---|---|---|
| DARM crates | `cargo test --locked -p darm-core -p darm-memory -p darm-swarm -p darm-compute -p darm-protocol -p darm-fabric -p darm-mesh-plugin` | ledger and quorum, memory, swarm, compute pool, sessions, multi-node gossip and finality (in-process nodes) |
| Lint and format | `cargo fmt --check <same -p flags>` and `cargo clippy --locked <same> --all-targets -- -D warnings` | CI requires both |
| Wire compatibility | `cargo test --locked --manifest-path darm/compat-tests/Cargo.toml` | the new binary still talks to the pre-hybrid release |
| Archive | `cd darm/ann/server && cargo test --locked && cargo run --locked -q -- vectors \| diff - ../spec/test-vectors.json` | verification rules, device enrollment, canonical test vectors |
| Contracts | `cd darm/ann/contracts && npm ci --ignore-scripts && npm test` | anchor and registry contracts on an in-process EVM, no network |
| Join, monitor, site | `node --test darm/ann/join/kit.test.js darm/ann/join/kit-cli.test.js darm/ann/monitor/model.test.js darm/ann/monitor/site.test.js` | starter kit, headless CLI, join link clickability, publish completeness |
| Phone app | `cd darm/ann/companion && node --test test/*.test.js` | light-client verification, enrollment |
| Shell | `bash -n darm/ann/scripts/*.sh && shellcheck darm/ann/scripts/*.sh` | scripts |
| Harness² | `python3.12 -m venv .venv && . .venv/bin/activate && pip install -e 'darm/harness2[render]' -e darm/harness pytest ruff` then `(cd darm/harness2 && python -m pytest -q)` and `(cd darm/harness && python -m pytest -q tests && ruff check .)` | vendored upstream suite and the integration (about 190 tests) |

The first Rust run compiles for several minutes; later runs are fast. CI runs all of
these (`.github/workflows/darm-ci.yml`, `darm-ann-ci.yml`, `darm-ann-pages.yml`).

## 10. Deploy for real

- **Archive.** Never expose the plain HTTP port. Terminate TLS in a reverse proxy and keep
  `darm-node` on loopback. Ready-made: `darm/ann/deploy/docker/docker-compose.yml`,
  `deploy/k8s/darm.yaml` (restricted pod security, default-deny network policy) and
  `deploy/systemd/darm-node.service` (sandboxed). Back up the data directory like a
  database; it holds verified logs, no secrets. Keep the write token file mode 0600.
- **Validators.** Run them on hosts you control, with `DARM_DATA_DIR` on a private disk and
  `identity.key` backed up offline. Diversity (different hosts, OS versions, models) lowers
  correlated failure, which matters more than node count (DARM-ANN Paper 2).
- **Chain parameters.** Pick the chain name and validator set once; they define the genesis
  hash. Feature activations (`DARM_ACTIVATE`) must be identical everywhere.
- **Public mesh.** Gossip is off unless `DARM_ALLOW_PUBLIC_GOSSIP=1`, and sessions are forced
  to `required`. Prefer a private mesh with a join token you control.
- **Discovery.** Set `DARM_MONITOR_NODES`; optionally deploy `DarmRegistry` to a testnet so
  devices can find your archives on-chain (and pin its admin address).

## 11. Tokens and secrets

| Secret | Who holds it | Used for | Never |
|---|---|---|---|
| Mesh join token | anyone you invite | connect to the mesh (connectivity, not authorization) | treat as access control |
| Archive **write** token | the operator's own nodes only | mirror blocks and memories to the archive | put in a kit, a website or git |
| Archive **read** token | users of a private archive | read a private archive | send to any other archive (the join page enforces this) |
| Device **enroll** token | optional, phones | enroll with the archive | embed in the site |
| `identity.key` | each node | signs everything the node does | share; it is your identity and credits |

Tokens are 256-bit, in files with mode 0600, and never in URLs or command lines.

## 12. Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `Plugin failed to load plugin=darm` and `darm_status` returns 404 | The plugin refused its configuration. The log line `DARM-ANN plugin could not start: ...` says why. Most common: `DARM_ARCHIVE_URL` set without `DARM_ARCHIVE_TOKEN_FILE` (set both, or unset the URL on a joining node). |
| `503` on `:9337/api/plugins/...` | Use the console port: `:3131/api/plugins/darm/tools/<name>`. |
| Join page says "No default network is configured" | The site's `config.json` has no archive. Set the `DARM_MONITOR_NODES` repository variable and re-run the Pages workflow, or enter an archive in Settings. |
| Join page or monitor cannot reach the archive | Archive must be HTTPS (http only for localhost) and list the site origin in `--cors-origins` (exact origin, no path). A private archive needs a read token (Settings). |
| `kit-cli: that site lists no archive` | Same cause: `DARM_MONITOR_NODES` is unset. Use `--archive`. |
| `cargo` fails on `sccache` | `export RUSTC_WRAPPER=` |
| Height stays 0 on a 3-validator chain | Validators must reach each other through the mesh and all three must run the same `DARM_CHAIN_NAME` and `DARM_VALIDATORS`. Check `darm_status` on each. Before the quorum-wait fix, a staggered start stalled (see *Staggered multi-validator start*); with it, `one-vote` converges within about a minute and `locking` within a few. |
| Phone or node is "not contributing" | Owner policy: phones contribute only while charging, unmetered and cool. See `darm_compute_status`. |
| `darm-harness` cannot connect | Its default is the console port `127.0.0.1:3131`; set `DARM_MESH_URL` otherwise. |

## What is verified, and what is not

### Verified on real transport (Docker lab, four containers on a bridge network)

Four containers, each its own peer with its own identity, ran the real `mesh-llm` and
`darm-node` binaries. Peers connected over **direct QUIC paths (1-8 ms RTT; no relay)** using
the invite token, and each one's DARM node id matched its key file.

| Check | Result |
|---|---|
| Joining a mesh with an invite token | Verified: `joined mesh`, 3 direct peers, DARM sessions established (handshake, sealed gossip) |
| Starter kit (`kit-cli.mjs`) on a fresh device | Verified: genesis matched, no archive URL and no secret in `darm-join.env`, `join.sh` started `mesh-llm`, device came up as role `worker`. The generator refuses plain `http` to a non-localhost archive, as designed |
| Compute adverts across peers | Verified: each node advertised its CPU and the pool counted the other peers |
| 3 validators finalizing blocks and a shared memory (`darm_memory_store` with `"share": true`) | Verified (together and, after the fix, staggered starts): height rose on all three, the memory was `finalized` and searchable on a different validator, and the archive mirrored the same head (height 4, 1 committed memory) |
| 1 validator plus joining workers | Verified: the validator finalized a shared memory and the archive mirrored it; workers joined as `worker`. Ledger gossip is off with a single validator, so workers do not receive the ledger |
| Opt-in visitor presence on the monitor (two browser sessions) | Verified: off by default; one visitor's opt-in appears for the other; counts follow toggles; no console errors |
| Post-deploy smoke test of the Pages site | Verified on the first real deploy: the `smoke` job passed 6 of 6 checks against the live site from GitHub's runner (pages and assets, config, join config, 404 routing). The archive CORS check only runs once `DARM_MONITOR_NODES` lists an archive; the live config listed none |
| A real LLM through a DARM node | Verified in CI (`darm-ann-model-e2e.yml`, weekly and on demand): Qwen2.5-0.5B-Instruct on a runtime built from the checkout answered; the `darm` virtual model answered, remembered the exchange, the memory was searchable, and a related request recalled it. Finalization is reported, not asserted (the passing run showed it not yet finalized) |

### Staggered multi-validator start (found by this testing, then fixed)

With **three validators**, finality was **not reliable** when they did not all start
together: about 1 cold start in 12 reached finality; the rest stalled at height 0 with entries
pending, under both `one-vote` and `locking` consensus. Cause: a vote is spent the moment it
is cast, and a validator that proposed or voted before it could reach a quorum spent its vote
on a block the others never saw. The others voted for a different block, and with three
validators (all three votes needed) the split could never recover. The in-process multi-node
tests missed it because their transport delivers every message and connects everyone first.

The fix: a validator now waits to propose, vote or count rounds until its established sessions
reach a quorum of validators (itself included); under `one-vote` a candidate that arrived
earlier is kept and voted on once a quorum is reachable; and while a height is stuck, pending
entries are offered again every few seconds. Two in-process regression tests reproduce the
split (a validator runs alone through every round, two others meet, it joins last) and fail
without the fix.

Re-measured in the lab (3 validators, direct QUIC, validator 1 up alone for 10 to 90 seconds,
then the others join): `one-vote` **7 of 7** runs reached finality within 90 seconds, and a
shared memory then finalized on all three and reached the archive. `locking` reached finality
in every run observed for four minutes, usually within 90 seconds, but can take longer
because its round timeouts grow. If height stays at 0 after a few minutes, check
`darm_status` on each validator and restart them together.

### Still not verified

- **A real mobile browser** and the installed phone app: open `/join/` and `/companion/` on a
  phone. The site is deployed; only the phone check is left.
- **Archive CORS on the live site.** Set the `DARM_MONITOR_NODES` repository variable to your
  public HTTPS archive URL, re-run the Pages workflow, and the `smoke` job will check that the
  archive allows the site's origin.
- **Finalization of a remembered exchange in the real-model test**, and `darm-harness tower`
  against a real benchmark.
- **Anything beyond one node with a real model:** the model test uses a single node. A real
  model served across several validators has not been exercised.

## Visitor presence (optional, off by default)

The monitor has a **Show me as a visitor** switch. It is off on every page load and nothing
is remembered. When on, the page sends an anonymous heartbeat (a random id for this tab,
every 20 seconds) to the archives it reads, so everyone viewing the monitor sees how many
visitors are online, how many networks and how many nodes are connected. Turning it off or
closing the page removes the visitor at once.

It is deliberately the weakest kind of presence: anonymous, held in memory for 60 seconds,
capped (5,000 visitors; 300 new per minute), and unverified. Anyone can post a heartbeat, so
the count is a convenience, not evidence, and visitors are not network nodes (those come from
the signed ledger). The operator turns it on per archive:

```bash
darm-node serve ... --presence        # or DARM_NODE_PRESENCE=1; without it the routes answer 404
```

`GET /v1/presence` returns only the count (`{"enabled":true,"visitors":3,"ttl_s":60,"verified":false}`);
`POST /v1/presence` takes `{"id":"<32 lowercase hex>","on":true|false}`. The `--cors-origins`
list already covers it (same origins as device companions).
