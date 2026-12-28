# Built and run by scripts/test.sh. Dependencies are fetched while the image
# builds so the checks themselves can run without a network.

# Real output from the tools Botmop recognizes. pnpm saves a patch with Git.
FROM node:22-slim AS real
RUN npm install --global --no-audit --no-fund pnpm@12.16.1 bun@1.5.0 \
 && npm install --prefix /opt/pnpm10 --no-audit --no-fund pnpm@10.30.0 \
 && ln -s /opt/pnpm10/node_modules/.bin/pnpm /usr/local/bin/pnpm10 \
 && npm install --prefix /opt/pnpm1028 --no-audit --no-fund pnpm@10.28.2 \
 && ln -s /opt/pnpm1028/node_modules/.bin/pnpm /usr/local/bin/pnpm1028 \
 && apt-get update \
 && apt-get install --yes --no-install-recommends git \
 && rm -rf /var/lib/apt/lists/*
COPY tests/real /real
RUN sh /real/build.sh

# SwiftPM writes the folder it fetched a dependency into inside that
# dependency's checkout, so the package is built where the tests look for it.
FROM swift:6.4-noble AS swift
COPY tests/real/swift /real/swift
COPY tests/real/swift.sh /real/swift.sh
RUN sh /real/swift.sh

# Git is the only program Botmop needs on Linux.
FROM rust:1-slim-trixie
RUN apt-get update \
 && apt-get install --yes --no-install-recommends git \
 && rm -rf /var/lib/apt/lists/* \
 && rustup component add rustfmt clippy \
 && useradd --create-home dev \
 && install --directory --owner=dev /work

USER dev
WORKDIR /work
COPY --from=real --chown=dev /real /real
COPY --from=real --chown=dev /root/.bun/install/cache /home/dev/.bun/install/cache
COPY --from=real --chown=dev /root/.cache/electron /home/dev/.cache/electron
COPY --from=swift --chown=dev /real/swift /real/swift
COPY --from=swift --chown=dev /real/swift-native /real/swift-native
COPY --from=swift --chown=dev /real/swift-caches /real/swift-caches
COPY --chown=dev . .
RUN cargo fetch --locked

ENV BOTMOP_REAL_OUTPUT=/real
CMD ["sh", "-c", "cargo fmt --all -- --check && cargo clippy --locked --offline --all-targets -- -D warnings && cargo test --locked --offline"]
