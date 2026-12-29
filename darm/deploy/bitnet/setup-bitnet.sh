#!/usr/bin/env bash
# Build Microsoft's bitnet.cpp and serve a 1-bit model to this node on
# loopback, as the council's "reflex" tier.
#
# Everything fetched is pinned: the bitnet.cpp commit (which pins its
# llama.cpp submodule), the model repository revision, and the model file's
# SHA-256. A mismatch stops the script.
#
# Usage:  setup-bitnet.sh build            # fetch, verify, compile
#         setup-bitnet.sh serve            # run llama-server on 127.0.0.1
#
# To run it as a child model next to others, use darm-child instead of `serve`.
set -euo pipefail

BITNET_REPO=${BITNET_REPO:-https://github.com/microsoft/BitNet.git}
BITNET_COMMIT=${BITNET_COMMIT:-0b341e582afbf9e1011f24744b554c96a3477eb5}
MODEL_REPO=microsoft/bitnet-b1.58-2B-4T-gguf
MODEL_REVISION=a1f2f1c765812aa8af3f6eda4a313707064bba15
MODEL_FILE=ggml-model-i2_s.gguf
MODEL_SHA256=4221b252fdd5fd25e15847adfeb5ee88886506ba50b8a34548374492884c2162
MODEL_ALIAS=bitnet-b1.58-2b

HOME_DIR=${DARM_BITNET_HOME:-$HOME/.mesh-llm/bitnet}
SRC=$HOME_DIR/src
MODEL=$HOME_DIR/models/$MODEL_FILE
PORT=${DARM_BITNET_PORT:-8791}
THREADS=${DARM_BITNET_THREADS:-4}
CTX=${DARM_BITNET_CTX:-4096}
REPEAT_PENALTY=${DARM_BITNET_REPEAT_PENALTY:-1.15}
# The template published with the model (microsoft/bitnet-b1.58-2B-4T,
# tokenizer_config.json). The one embedded in the GGUF puts an end-of-text
# token after "Assistant:", and answers loop.
TEMPLATE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/chat-template.jinja

die() { echo "setup-bitnet: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "$1 is required"; }

fetch_source() {
    if [ ! -d "$SRC/.git" ]; then
        git clone --no-checkout "$BITNET_REPO" "$SRC"
    fi
    git -C "$SRC" checkout --quiet --detach "$BITNET_COMMIT"
    git -C "$SRC" submodule update --init --recursive --depth 1
    [ "$(git -C "$SRC" rev-parse HEAD)" = "$BITNET_COMMIT" ] || die "bitnet.cpp is not at $BITNET_COMMIT"
}

verify_model() {
    echo "$MODEL_SHA256  $1" | sha256sum --check --status
}

fetch_model() {
    mkdir -p "$(dirname "$MODEL")"
    if [ -f "$MODEL" ] && verify_model "$MODEL"; then
        return
    fi
    curl --fail --location --proto '=https' --tlsv1.2 --retry 4 \
        -o "$MODEL.part" \
        "https://huggingface.co/$MODEL_REPO/resolve/$MODEL_REVISION/$MODEL_FILE"
    verify_model "$MODEL.part" || { rm -f "$MODEL.part"; die "model checksum mismatch"; }
    mv "$MODEL.part" "$MODEL"
}

# The kernel headers bitnet.cpp generates before compiling; the parameters are
# the ones its own setup_env.py uses for BitNet-b1.58-2B-4T.
generate_kernels() {
    case "$(uname -m)" in
        x86_64 | amd64)
            (cd "$SRC" && python3 utils/codegen_tl2.py --model bitnet_b1_58-3B \
                --BM 160,320,320 --BK 96,96,96 --bm 32,32,32)
            ARCH_FLAG=-DBITNET_X86_TL2=OFF
            ;;
        aarch64 | arm64)
            (cd "$SRC" && python3 utils/codegen_tl1.py --model bitnet_b1_58-3B \
                --BM 160,320,320 --BK 64,128,64 --bm 32,64,32)
            ARCH_FLAG=-DBITNET_ARM_TL1=OFF
            ;;
        *) die "unsupported CPU $(uname -m)" ;;
    esac
}

build() {
    for tool in git curl python3 cmake clang clang++ sha256sum; do need "$tool"; done
    umask 077
    mkdir -p "$HOME_DIR"
    fetch_source
    generate_kernels
    cmake -S "$SRC" -B "$SRC/build" "$ARCH_FLAG" \
        -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ \
        -DLLAMA_BUILD_COMMON=ON -DLLAMA_BUILD_TOOLS=ON -DLLAMA_BUILD_SERVER=ON
    cmake --build "$SRC/build" --config Release --target llama-server -j "$(nproc)"
    fetch_model
    echo "built $SRC/build/bin/llama-server; model verified at $MODEL"
}

serve() {
    [ -x "$SRC/build/bin/llama-server" ] || die "run '$0 build' first"
    verify_model "$MODEL" || die "model checksum mismatch: run '$0 build' again"
    # Loopback only: llama-server has no authentication of its own. Other
    # devices reach this model through the mesh, over its encrypted transport.
    exec "$SRC/build/bin/llama-server" -m "$MODEL" --alias "$MODEL_ALIAS" \
        --jinja --chat-template-file "$TEMPLATE" --repeat-penalty "$REPEAT_PENALTY" \
        -c "$CTX" -t "$THREADS" -ngl 0 -cb --host 127.0.0.1 --port "$PORT"
}

case "${1:-}" in
    build) build ;;
    serve) serve ;;
    *) die "usage: $0 build|serve" ;;
esac
