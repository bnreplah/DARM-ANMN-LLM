# DARM-ANN-LLM on Kubernetes, k3s, Compose and Podman

Every container is its own **signed identity** and a node of one private mesh. A node's
id is the public half of an Ed25519 key kept on its volume; the blocks, votes and
capability adverts it produces are signed with it. Adding capacity is adding
containers.

| Layer | Kind | Identity | Scale |
|---|---|---|---|
| `darm-validator` | StatefulSet, 4 or more | a key you generated offline, registered in the chain's validator list before the pod ever starts | fixed (4 tolerates 1 fault) |
| `darm-worker` | Deployment | **made by the container itself** on first start; a replaced pod is a new node | `kubectl scale`, or the HPA (2 to 20 on CPU) |
| `darm-archive` (optional) | StatefulSet, `archive.yaml` | none (non-voting replica) | 1 |

Workers join as non-validators, advertise their CPU/GPU to the compute pool, and
serve the OpenAI API (`:9337`) to pods labelled `darm.io/client=true`. For a further
agentic layer, copy the worker Deployment under another name and `darm.io/layer` label.

## Kubernetes / k3s

Needs: `kubectl` (k3s: `export KUBECTL="k3s kubectl"`), `darm-node` on PATH for the
one-off key generation, and an image (below). NetworkPolicy must be enforced by your
CNI (k3s's default is; plain flannel elsewhere is not).

```bash
docker build -f darm/deploy/container/Dockerfile.node -t registry.example/darm-ann-llm:0.1 . && docker push ...
bash darm/deploy/k8s/farm.sh init  --dir ~/darm-farm-keys --nodes 4 --chain home-lab   # PRIVATE keys: keep off git
bash darm/deploy/k8s/farm.sh apply --dir ~/darm-farm-keys --image registry.example/darm-ann-llm:0.1
bash darm/deploy/k8s/farm.sh invite        # once darm-validator-0 is Ready; workers wait for it
bash darm/deploy/k8s/farm.sh status
kubectl -n darm scale deployment/darm-worker --replicas=6      # quick expansion
```

On k3s without a registry: `docker save` the image and `k3s ctr images import -`.

How it holds together: `init` makes the validators' keys and the chain definition on your
machine. `apply` stores the keys in one Secret, writes the chain name and validator list
into a ConfigMap, and applies `farm.yaml`. Each validator's entrypoint installs the key
for its own ordinal and refuses to start if the volume already holds a different one.
The seed (`darm-validator-0`) creates the private mesh; `invite` copies its invite into
a Secret that every other pod reads as a file (re-read on rejoin). Nothing joins the
public mesh.

## Docker Compose / Podman

(`../compose.yml` is the single-node kit that wraps a prebuilt binary; this farm uses its own
image, `container/Dockerfile.node`, because it adds the identity entrypoint and builds from source.)

`darm/deploy/container/compose.farm.yml` is the same farm on one host; the commands are in
its header (`podman compose` works with the same file). Workers: `up -d --scale worker=N`.

## What was and was not verified

Verified with the real `mesh-llm` and `darm-node` binaries (`container/tests/entrypoint_test.sh --full`,
17 checks): the entrypoint brought up 4 validators and 2 workers as separate processes;
each validator's node id was exactly its supplied key; each worker created a distinct
non-validator identity (0600); the pool saw all 6; a shared memory finalized; a restarted
worker on the same volume kept its identity; a validator without a key, a changed key, a
node without an invite, and a bad role were all refused. `k8s/tests/farm_test.sh` (21
checks) runs `farm.sh` against a recording stub: it checks what would be applied
(substitution, restricted pod security, no `--auto`, default-deny) and that no key,
token or invite is ever a command-line argument.

**Not verified:** a real cluster (no `kubectl`, k3s or container engine was available), the
image build, GPU nodes, a real model, NetworkPolicy enforcement, the HPA. Treat the first
`apply` as a test and read `kubectl -n darm describe pod` if something does not start.

## Limits to know

- **The invite carries the seed's pod IP.** If `darm-validator-0` is rescheduled, run
  `farm.sh invite` again. (If your cluster can reach the public relays you can allow that
  egress in the `darm-mesh` NetworkPolicy and the endpoint id alone is enough.)
- **The console (`:3131`) reveals the mesh invite** to anything that can reach it. It is not
  exposed: validators bind loopback, workers expose only `:9337` through the policy.
  Do not put the console behind an Ingress.
- **The archive needs HTTPS.** The plugin only sends its write token to `https://` (this is
  deliberate). Front `archive.yaml` with TLS, then `farm.sh archive https://... --ca-file root.pem`
  (private CA: `../../ann/ca/README.md`; `../compose.tls.yml` and `../nginx-archive.conf` show the nginx TLS front used for the Compose kit). Validators restart together when it is attached.
- **Keys live in a Secret.** Anyone who can read Secrets in `darm` can read the validators'
  private keys. Enable encryption at rest and restrict RBAC; for stronger isolation use an
  external secrets manager that renders the same `identity-<n>` files.
- **A returning validator catches up slowly** (one block per new block); see QUICKSTART, home farm.
