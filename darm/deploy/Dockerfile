# Runtime image for compose.yml: wraps a mesh-llm binary you already built.
#
#   (from the repository root)
#   cargo build --release --locked -p mesh-llm --no-default-features
#   mkdir -p darm/deploy/build && cp target/release/mesh-llm darm/deploy/build/
#   docker build -t darm-node:local darm/deploy
#
# `--no-default-features` links the CPU runtime into the binary. A build with default
# features downloads a native runtime at first start and does not start when no published
# runtime matches this checkout. The base must not have an older glibc than the system the
# binary was built on: this one suits builds made on Ubuntu 24.04 or older.
# curl is there for smoke.sh, which runs inside the container (see compose.yml).
FROM ubuntu:24.04
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl libgomp1 libstdc++6 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --user-group --home-dir /var/lib/darm --shell /usr/sbin/nologin darm \
    && install -d -o darm -g darm -m 0700 /var/lib/darm
COPY --chmod=0755 build/mesh-llm /usr/local/bin/mesh-llm
USER 10001:10001
ENV HOME=/var/lib/darm
VOLUME ["/var/lib/darm"]
EXPOSE 9337 3131
CMD ["mesh-llm", "serve", "--port", "9337", "--console", "3131", "--listen-all"]
