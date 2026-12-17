# syntax=docker/dockerfile:1

# Both images of a bot host, from one build of it: `host`, and `sandbox`, which a wake runs in.
# bots/compose.yaml builds and starts them.

FROM rust:1.100-bookworm AS build
WORKDIR /src
COPY Cargo.lock ./
COPY bots/image/workspace.toml Cargo.toml
COPY bots-proto bots-proto
COPY bots bots
RUN cargo build --release -p codescope-bots

FROM debian:bookworm-slim AS host
# More of Debian's packages on the host, such as ansible-core for `ansible` actions.
ARG EXTRA_PACKAGES=""
RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        ca-certificates curl git openssh-client openssl $EXTRA_PACKAGES \
    && rm -rf /var/lib/apt/lists/*
COPY bots/image/host_ssh_config /etc/ssh/ssh_config.d/codescope-bots.conf
COPY --from=build /src/target/release/codescope-bots /usr/local/bin/codescope-bots
RUN chmod 0644 /etc/ssh/ssh_config.d/codescope-bots.conf
ENV CODESCOPE_BOTS_LISTEN=0.0.0.0 HOME=/tmp
CMD ["codescope-bots", "serve"]

FROM node:22-bookworm-slim AS sandbox
# poppler-utils: Claude Code shows the pages of a PDF of more than ten with it.
RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        ca-certificates curl openssh-client openssl poppler-utils ripgrep \
    && rm -rf /var/lib/apt/lists/*
RUN npm install --global @anthropic-ai/claude-code@2.1.341 \
    && npm cache clean --force
RUN useradd --uid 10001 --user-group --home-dir /tmp --no-create-home --shell /bin/bash bot
COPY --from=build /src/target/release/codescope-bots /usr/local/bin/codescope-bots
COPY bots/image/managed-settings.json /etc/claude-code/managed-settings.json
COPY bots/image/ssh_config /etc/ssh/ssh_config.d/codescope-bots.conf
# The agent reads them, whatever the modes of the checkout they came from.
RUN chmod 0755 /etc/claude-code \
    && chmod 0644 /etc/claude-code/managed-settings.json /etc/ssh/ssh_config.d/codescope-bots.conf
ENV HOME=/tmp
WORKDIR /work
CMD ["codescope-bots", "sandboxed"]
