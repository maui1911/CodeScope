# syntax=docker/dockerfile:1
FROM rust:1.95-bookworm AS build
WORKDIR /src
COPY Cargo.lock ./
COPY bots/image/workspace.toml Cargo.toml
COPY bots-proto bots-proto
COPY bots bots
RUN cargo build --release -p codescope-bots

FROM node:22-bookworm-slim
RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        ca-certificates curl openssh-client openssl ripgrep \
    && rm -rf /var/lib/apt/lists/*
RUN npm install --global @anthropic-ai/claude-code@2.1.341 \
    && npm cache clean --force
RUN useradd --uid 10001 --user-group --home-dir /tmp --no-create-home --shell /bin/bash bot
COPY --from=build /src/target/release/codescope-bots /usr/local/bin/codescope-bots
COPY bots/image/managed-settings.json /etc/claude-code/managed-settings.json
COPY bots/image/ssh_config /etc/ssh/ssh_config.d/codescope-bots.conf
ENV HOME=/tmp
USER 10001:10001
WORKDIR /work
