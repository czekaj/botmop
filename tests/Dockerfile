# Built and run by scripts/test.sh. Dependencies are fetched while the image
# builds so the checks themselves can run without a network.

# Real output from the tools Botmop recognizes.
FROM node:22-slim AS real
COPY tests/real /real
RUN sh /real/build.sh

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
COPY --chown=dev . .
RUN cargo fetch --locked

ENV BOTMOP_REAL_OUTPUT=/real
CMD ["sh", "-c", "cargo fmt --all -- --check && cargo clippy --locked --offline --all-targets -- -D warnings && cargo test --locked --offline"]
