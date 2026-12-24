# Node bundle: one node's stacks plus node.sh/node.conf under /stacks (the
# same layout on every node: /home/dietpi/localstack/stacks), published by
# .github/workflows/node-bundles.yml and deployed by `home deploy`.
# Files only (FROM scratch, no RUN), so one build serves amd64 and arm64.
FROM scratch
ARG NODE
ARG REVISION
LABEL homelab.bundle=true \
      homelab.node=$NODE \
      org.opencontainers.image.revision=$REVISION \
      org.opencontainers.image.source=https://github.com/ashishbhatiya18/homelab
COPY nodes/$NODE/ /stacks/
COPY nodes/node.sh /stacks/node.sh
# Shared by every node: inside the localstack stack, so editing it redeploys
# that stack (see nodes/heartbeat.sh).
COPY nodes/heartbeat.sh /stacks/localstack/heartbeat.sh
# Traefik's CrowdSec bouncer plugin (maxlerebourg/crowdsec-bouncer-traefik-plugin,
# version in its version.go), vendored: a plugin Traefik downloads at start
# would 404 every router whenever its registry is unreachable. Inside the
# network stack, mounted by its traefik service. To upgrade, replace the
# directory with the new tag's .traefik.yml, go.mod, go.sum, *.go (no tests),
# *.html, pkg/, vendor/ and LICENSE.
COPY nodes/traefik-plugins/ /stacks/network/traefik-plugins/
