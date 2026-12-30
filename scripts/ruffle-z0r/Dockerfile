# syntax=docker/dockerfile:1

# Builds the web player of einsz/ruffle (branch z0r: Ruffle with fixes that aren't upstream yet).
# The fork publishes no builds, so we do, as a release of this repository; scripts/vendor.mjs fetches
# that release (scripts/ruffle-z0r/build.json). A new version: scripts/ruffle-z0r/README.md.
#
#   docker build --build-arg COMMIT=<sha> --output <dir> scripts/ruffle-z0r

FROM node:24-bookworm-slim AS node

FROM rust:1.100-bookworm AS build
# java: Ruffle compiles its ActionScript classes; clang: the C code of the jpegxr feature
RUN apt-get update && apt-get install -y --no-install-recommends default-jre-headless clang \
    && rm -rf /var/lib/apt/lists/*
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx
RUN curl -fsSL https://github.com/WebAssembly/binaryen/releases/download/version_129/binaryen-version_129-x86_64-linux.tar.gz \
    | tar xz -C /usr/local --strip-components=1 --wildcards '*/bin/wasm-opt' '*/lib/*'
RUN rustup target add wasm32-unknown-unknown && rustup component add rust-src

ARG COMMIT
WORKDIR /ruffle
RUN git init -q . && git fetch -q --depth 1 https://github.com/einsz/ruffle.git "$COMMIT" && git checkout -q FETCH_HEAD
# wasm-bindgen's version has to be exactly the one Ruffle uses
RUN cargo install --locked wasm-bindgen-cli --version "$(sed -n 's/^wasm-bindgen = "=\(.*\)"/\1/p' Cargo.toml)"
WORKDIR /ruffle/web
RUN CHROMEDRIVER_SKIP_DOWNLOAD=true npm ci --no-audit --no-fund
RUN BUILD_WASM_MVP=true CARGO_FEATURES=jpegxr npm run build --workspace=ruffle-core \
    && BUILD_WASM_MVP=true npm run build --workspace=ruffle-selfhosted
RUN mkdir /out && cd packages/selfhosted/dist \
    && cp *.js *.wasm /out/ && cp /ruffle/LICENSE.md /out/LICENSE.md && printf '%s\n' "$COMMIT" > /out/COMMIT

FROM scratch
COPY --from=build /out/ /
