# syntax=docker/dockerfile:1

# Both images of a bot host, from one build of it: `host`, and `sandbox`, which a wake runs in.
# bots/compose.yaml builds and starts them.
#
# `release` is the part that is published. bots/package.sh makes the Dockerfile of a release
# from this one: it puts the published image in place of `release` and leaves out all above it, so
# nothing from there on may copy from the checkout.

FROM rust:1.100-bookworm AS build
WORKDIR /src
COPY Cargo.lock ./
COPY bots/image/workspace.toml Cargo.toml
COPY bots-proto bots-proto
COPY bots bots
RUN cargo build --release -p codescope-bots

FROM debian:bookworm-slim AS release
RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        ca-certificates curl git openssh-client openssl \
    && rm -rf /var/lib/apt/lists/*
# Read by the agent and by ssh, whatever the modes of the checkout they came from.
COPY --chmod=0644 LICENSE /usr/share/doc/codescope-bots/LICENSE
COPY --chmod=0644 bots/image/host_ssh_config /etc/ssh/ssh_config.d/codescope-bots.conf
COPY --chmod=0644 bots/image/managed-settings.json bots/image/ssh_config /usr/share/codescope-bots/sandbox/
COPY --from=build /src/target/release/codescope-bots /usr/local/bin/codescope-bots
ENV CODESCOPE_BOTS_LISTEN=0.0.0.0 HOME=/tmp
CMD ["codescope-bots", "serve"]

FROM release AS host
# More of Debian's packages on the host, such as ansible-core for `ansible` actions.
ARG EXTRA_PACKAGES=""
RUN if [ -n "$EXTRA_PACKAGES" ]; then \
        apt-get update \
        && apt-get install --yes --no-install-recommends $EXTRA_PACKAGES \
        && rm -rf /var/lib/apt/lists/*; \
    fi

FROM node:22-bookworm-slim AS sandbox
# poppler-utils: Claude Code shows the pages of a PDF of more than ten with it.
RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        ca-certificates curl openssh-client openssl poppler-utils ripgrep \
    && rm -rf /var/lib/apt/lists/*
RUN npm install --global @anthropic-ai/claude-code@2.1.341 \
    && npm cache clean --force
RUN useradd --uid 10001 --user-group --home-dir /tmp --no-create-home --shell /bin/bash bot
# The same program as the host's: the host gives a sandbox of another build no work.
COPY --from=release /usr/local/bin/codescope-bots /usr/local/bin/codescope-bots
COPY --from=release /usr/share/codescope-bots/sandbox/managed-settings.json /etc/claude-code/
COPY --from=release /usr/share/codescope-bots/sandbox/ssh_config /etc/ssh/ssh_config.d/codescope-bots.conf
ENV HOME=/tmp
WORKDIR /work
CMD ["codescope-bots", "sandboxed"]
