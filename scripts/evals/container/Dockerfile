# syntax=docker/dockerfile:1.7
#
# The image a containerized `gents runtime server` runs in for `host_bash=on`
# evals: the Linux gents CLI built from the build context's commit with its
# core packs embedded, the core pack archives, and runtime tools (`javy`,
# `wasm-opt`). Zero suite fixtures and zero grader scripts live in this image;
# grading runs on the host over authenticated GraphQL.
# `scripts/evals/run-container.sh image` builds from `git archive <commit>`
# using the default `build` stage; the release container workflow passes
# `--build-arg GENTS_EVAL_ARTIFACTS=prebuilt` with the already-built Linux
# release binary and published core packs staged under `.prebuilt/`.

ARG GENTS_EVAL_ARTIFACTS=build

FROM ubuntu:24.04 AS toolchain

RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        binutils build-essential ca-certificates clang cmake curl git libclang-dev \
        libssl-dev pkg-config protobuf-compiler python3 \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --no-modify-path --profile minimal --default-toolchain none

WORKDIR /src
COPY rust-toolchain.toml /src/rust-toolchain.toml
# Install the workspace toolchain channel plus the WASI target for core-pack plugins.
RUN channel="$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)" \
    && test -n "$channel" \
    && rustup toolchain install "$channel" --profile minimal \
        --component rustfmt,clippy,rust-src,llvm-tools --target wasm32-wasip1

FROM toolchain AS build
COPY . /src
ARG GENTS_COMMIT
RUN test -n "$GENTS_COMMIT" || { echo "build with --build-arg GENTS_COMMIT=<sha>" >&2; exit 2; }
ENV GENTS_BUILD_GIT_SHA=$GENTS_COMMIT GENTS_BUILD_GIT_REF=$GENTS_COMMIT GENTS_BUILD_GIT_DIRTY=false \
    CARGO_PROFILE_RELEASE_LTO=off CARGO_INCREMENTAL=0
# The first build is only the tool `make core-packs` builds the packs with; the
# second embeds them and must find all of them. The target cache also keeps
# the checkouts of the starter bundle's git sources and their plugin builds
# (target/starter-bundle-sources).
RUN --mount=type=cache,id=gents-eval-cargo-registry,sharing=locked,target=/opt/cargo/registry \
    --mount=type=cache,id=gents-eval-cargo-git,sharing=locked,target=/opt/cargo/git \
    --mount=type=cache,id=gents-eval-target,sharing=locked,target=/src/target \
    set -eux; \
    rm -f target/release/gents; \
    cargo build -p gents-cli --release --locked; \
    rm -rf target/core-packs; \
    find target/starter-bundle-sources -name gents-build.stamp -delete 2>/dev/null || true; \
    make core-packs CORE_PACK_TOOL=/src/target/release/gents; \
    GENTS_REQUIRE_CORE_PACKS=1 cargo build -p gents-cli --release --locked; \
    mkdir -p /out/core-packs; \
    cp target/release/gents /out/gents; \
    cp target/core-packs/gents.*.pack target/core-packs/SHA256SUMS-core-packs.txt /out/core-packs/; \
    /out/gents runtime version | grep -F "$GENTS_COMMIT"

FROM scratch AS prebuilt
COPY .prebuilt/core-packs /out/core-packs
COPY --chmod=0755 .prebuilt/gents /out/gents

FROM ${GENTS_EVAL_ARTIFACTS} AS artifacts

FROM node:22-bookworm-slim@sha256:c88745c2d38bc82ba20d2bdfdb18423b1d2b8968dbcfc6dbae140044ed14b31e AS preview-build
WORKDIR /src
COPY package.json package-lock.json ./
COPY third_party/gents-design/ third_party/gents-design/
COPY packages/ packages/
COPY apps/gents-desktop/ apps/gents-desktop/
COPY apps/fixture-host/package.json apps/fixture-host/
COPY apps/review-demo/package.json apps/review-demo/
COPY scripts/clean-desktop-package-dist.mjs scripts/
RUN --mount=type=cache,target=/root/.npm \
    npm ci --no-audit --no-fund && npm run build:ux-preview -w apps/gents-desktop

FROM mcr.microsoft.com/playwright:v1.61.1-noble@sha256:5b8f294aff9041b7191c34a4bab3ac270157a28774d4b0660e9743297b697e48 AS browsers
FROM ubuntu:24.04 AS preview
RUN --mount=type=bind,from=browsers,source=/ms-playwright,target=/browsers \
    --mount=type=bind,from=preview-build,source=/src/node_modules,target=/build/node_modules \
    --mount=type=bind,from=preview-build,source=/usr/local/bin/node,target=/build/node \
    cd /build \
    && ./node node_modules/playwright/cli.js install-deps chromium \
    && revision="$(./node -p 'require("./node_modules/playwright-core/browsers.json").browsers.find(b => b.name === "chromium").revision')" \
    && mkdir -p /opt/browsers && cp -a "/browsers/chromium-$revision" /opt/browsers/ \
    && ln -s "$(PLAYWRIGHT_BROWSERS_PATH=/opt/browsers ./node -p 'require("playwright").chromium.executablePath()')" /usr/local/bin/chromium \
    && chromium --version \
    && rm -rf /var/lib/apt/lists/*
# Keep assets outside automatic discovery. Only hosts supporting sandboxed
# Chromium can opt in with --ux-preview-assets /opt/gents/ux-preview.
COPY --from=preview-build /src/apps/gents-desktop/dist-ux-preview /opt/gents/ux-preview

FROM preview

RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        bash ca-certificates coreutils curl findutils git grep gzip iproute2 jq less \
        libgcc-s1 liblzma5 libssl3t64 libstdc++6 procps python3 sed tar \
    && rm -rf /var/lib/apt/lists/* \
    && curl --fail --location --retry 3 --retry-all-errors -o /tmp/javy.gz \
        "https://github.com/bytecodealliance/javy/releases/download/v8.1.1/javy-x86_64-linux-v8.1.1.gz" \
    && echo "4bec224e1d51827808fd063541a2b4d94cf474744636b692be63e7a29bec83a6  /tmp/javy.gz" | sha256sum -c - \
    && gzip -dc /tmp/javy.gz > /usr/local/bin/javy \
    && chmod 0755 /usr/local/bin/javy \
    && rm -f /tmp/javy.gz \
    && curl --fail --location --retry 3 --retry-all-errors -o /tmp/binaryen.tar.gz \
        "https://github.com/WebAssembly/binaryen/releases/download/version_131/binaryen-version_131-x86_64-linux.tar.gz" \
    && echo "b5bf1f0eaf17c63ee588ff7a5954dc8f6ce2c26989051c66f24dfe9ece3e46db  /tmp/binaryen.tar.gz" | sha256sum -c - \
    && tar -xzf /tmp/binaryen.tar.gz -C /opt \
    && ln -sf /opt/binaryen-version_131/bin/wasm-opt /usr/local/bin/wasm-opt \
    && rm -f /tmp/binaryen.tar.gz \
    && javy --version \
    && wasm-opt --version

COPY LICENSE /opt/gents/src/LICENSE
COPY --from=artifacts /out/core-packs /opt/gents/src/target/core-packs
COPY --from=artifacts --chmod=0755 /out/gents /opt/gents/bin/gents

ARG GENTS_COMMIT
LABEL org.opencontainers.image.revision=$GENTS_COMMIT \
      org.opencontainers.image.title="gents native eval"
ENV GENTS_IMAGE_COMMIT=$GENTS_COMMIT \
    PATH=/opt/gents/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
# `--allow-host-bash` without `--container-spec` is refused anywhere this marker
# is missing or writable; the host orchestrator runs this image read-only for
# `gents runtime server` only.
RUN test -n "$GENTS_COMMIT" \
    && cd /opt/gents/src/target/core-packs && sha256sum -c SHA256SUMS-core-packs.txt \
    && version_output="$(gents runtime version)" \
    && printf '%s\n' "$version_output" \
    && printf '%s\n' "$version_output" | grep -F "$GENTS_COMMIT" >/dev/null \
    && mkdir -p /workspace /home/user /eval/home /etc/gents \
    && printf '%s\n' "$GENTS_COMMIT" > /etc/gents/eval-container
WORKDIR /eval
