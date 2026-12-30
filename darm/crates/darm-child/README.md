# darm-child

Nests other models inside `darm` as council children, and gives the whole
fabric one interface.

It owns the child directory (`children.json`, model files, the server
preset), the conversion hand-off, and the studio. It does not own the council
([`darm-council`](../darm-council/README.md)) or the node: the `darm` plugin
reads `children.json` when it starts. See
[the council guide](../../docs/FABRIC-COUNCIL.md) for the whole picture.

## Studio

```bash
darm-child studio --llama-server PATH [--converter PATH --python PATH]
```

Opens on `127.0.0.1:8792` and prints a link with a one-time key. In it you can

- place every model, child or already on the mesh, in a tier and a group;
- add a GGUF file or a safetensors folder from the `imports` directory;
- set how the council starts, and start or stop the child models;
- train the council on questions with known answers.

A saved fabric takes effect when the node restarts; the studio says when that
is needed.

## Command line

```bash
darm-child add NAME --gguf FILE [--sha256 HEX] [--group code/rust] [--rank reflex]
darm-child add NAME --safetensors DIR --converter llama.cpp/convert_hf_to_gguf.py --python VENV/bin/python
darm-child list | verify | remove NAME
darm-child serve --llama-server PATH     # all children on 127.0.0.1:8791
```

Any llama-server with router mode works; `darm/deploy/bitnet/setup-bitnet.sh
build` makes one that also runs BitNet. The converter needs its own Python
environment (`requirements/requirements-convert_hf_to_gguf.txt` in llama.cpp).
Use upstream llama.cpp at the commit in `skippy/llama_cpp/upstream.txt`: the
converter in BitNet's llama.cpp fork fails at the pinned commit.

Conversion does not make a model 1-bit. Rounding an ordinary model's weights
to {-1, 0, 1} destroys it; 1-bit models are trained that way and are added as
ready-made GGUF files.

## Security

- llama.cpp's converter loads tokenizers with `trust_remote_code=True`. It is
  therefore given a copy holding only known data files; a model that refers to
  custom code (`auto_map`), uses pickle weights, or contains links is refused.
- The converter runs without your environment variables and is told to stay
  offline. It is not sandboxed: it is a program you chose.
- Every file is hashed when added and again before it is served. Giving
  `--sha256` ties it to a published checksum.
- GGUF files are parsed by llama.cpp, which is C++. Add models from sources you
  trust.
- The studio and the child models listen on loopback only. The studio's API
  needs the key from the link and refuses other host names; the browser can
  pick models from the imports directory but cannot name programs or paths.
