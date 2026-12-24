# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this repo is

A GitOps homelab monorepo. Two physical nodes (`ab` at 10.10.10.11, `cd` at 10.10.10.12) each run a set of Docker Compose stacks. Nodes have **no git checkout and no agent**: CI publishes one bundle per node (`ghcr.io/ashishbhatiya18/node-<node>`), and the `home` CLI on the Mac deploys it over SSH — manually with `home deploy`, or automatically from its background job.

Directory layout:
- `nodes/<node>/<stack>/compose.yaml` — one stack per subdirectory, one file per stack
- `nodes/<node>/node.conf` — the node's start order (`ORDER=(…)`) and Docker networks (`network <name> <driver> [args…]`)
- `nodes/node.sh` — shared lifecycle script, shipped in every bundle next to the stacks: `start|stop|restart|recreate [stack…]`, `down <stack>`, `status`, `order`, `list`, `compose <stack> <args…>`. Every stack operation (by `home` or by hand) goes through it.
- `scripts/bundle.Dockerfile` — the node bundle (FROM scratch: `/stacks` = `nodes/<node>/` + `node.sh`)
- `cloud/` — Cloudflare tunnels, ingress routes and DNS, applied with `home cloud`

## CLIs (separate repo)

The `home` CLI (deploys, stack ops, node upgrades, backups, Authelia users and OIDC clients via `home auth`; its `home-videos` job re-encodes Immich's videos on the Mac while it charges) and the `down` downloader live in `ashishbhatiya18/cli` (`~/Projects/cli`), with otelgenie and webtty (the server behind term.ab18.in; this repo keeps only its stack and a Dockerfile that packages its release). Each ships as `<cli>-vX.Y.Z` GitHub releases (plain executables) and Homebrew formulas in `ashishbhatiya18/homebrew-tap`. `down` is installed natively on the nodes with `curl -fsSL https://raw.githubusercontent.com/ashishbhatiya18/cli/main/down/install.sh | sh`.

## Nodes and stacks

**Node ab** (amd64, primary): network (traefik + cloudflared + authelia + tailscale + crowdsec: attack detection from Traefik's, Authelia's and Vaultwarden's logs and cd's agent, 4h bans enforced by both nodes' Traefik through a vendored bouncer plugin (`nodes/traefik-plugins/`), alerts via ntfy; its API at crowdsec.ab18.in, LAN/Tailscale only), data (postgres + redis), immich, kopia, vaultwarden, media (jellyfin), syncthing, localstack (heartbeat), excalidraw (ExcaliDash at draw.ab18.in, SQLite in data/excalidash), rustpad, bentopdf, webtty (term.ab18.in: browser terminal with Claude, agy and shell tabs over SSH to a locked-down host user), treasuredash, ntfy (push notifications, public at ntfy.ab18.in with its own token auth). Outside the stacks, the `down` CLI is installed natively in `/usr/local/bin` (installed and upgraded by its `install.sh`, see "CLIs" above).

**Node cd** (ARM, Raspberry Pi 4): network (traefik + cloudflared: cd's only tunnel, every public hostname through Traefik + tailscale + dnsdist → blocky: DNS for the LAN and Tailscale at 10.10.10.12 + crowdsec agent reporting to ab's), localstack (heartbeat), monitor (gatus: health checks for both nodes, alerts via ntfy), citrusdental, nikview (api.nikview.com), smiledesign.

All secrets live outside the repo at `/home/dietpi/localstack/secrets/` on each node and are referenced via Docker `secrets:` or `env_file:` entries. Node state (TLS certs, Syncthing, databases…) lives in `/home/dietpi/localstack/data/`, never next to the compose files. Layout and rules for secret files (one secret file per value or document under `secrets/<stack>/`, env files `secrets/<stack>.env` only for apps that can't read files) and how stacks move to it with `home secret migrate` are in `docs/secrets.md`. Full per-node bootstrap procedures (registry access, secrets layout, first deploy, troubleshooting) are in `docs/deploy-ab.md` and `docs/deploy-cd.md`; CI workflows are described in `docs/github-actions.md`, Cloudflare under "Cloudflare" below.

## Networking

Networks used by stacks as `external`, declared in each `node.conf` and created by `node.sh start` before any stack starts:
- `internal_bridge` — used by the network/reverse-proxy stack and all app stacks that need Traefik routing
- `data-layer` (ab only) — isolated network for postgres/redis; only stacks that need DB access join it

## Traefik routing pattern

- All traffic arrives via Cloudflare tunnel (public) or Tailscale (internal-only services).
- Traefik terminates TLS and routes by `Host()` label.
- Authelia (`id.ab18.in`) sits in front of most services via the `auth` forward-auth middleware, defined by labels on its container in `nodes/ab/network/compose.yaml`; it is also the OIDC provider (Immich). Users and OIDC clients: `home auth`.
- Tunnel ingress rules (which subdomains are public) live in `cloud/tunnels/*.yaml` and are applied with `home cloud apply` (or `home route add|remove`).

## Deploying changes

Push to `main`. `.github/workflows/node-bundles.yml` validates **every** compose file of each changed node and publishes its bundle (`:latest` and `:<sha>`). Then, from the Mac:

```sh
home deploy [dietpi-l|dietpi|all] [--dry-run]   # sync changed files, start changed stacks in order,
                                                 # health check, auto-rollback on failure
home deploy <node> --rollback                    # previous release
home jobs                                        # the background deploy job does this every 15 min
```

(`home` names the nodes `dietpi-l` = ab and `dietpi` = cd.) Images are never built on a node: stacks use `image:` only; custom images (kopia, webtty) are built by their own workflows; webtty's wraps a release executable from the cli repo (bump `VERSION` in `nodes/ab/webtty/Dockerfile`). Third-party images are pinned `tag@sha256:…`; Dependabot (`.github/dependabot.yml`, daily) opens PRs to bump them and Gatus nags every 12h while any are open. Own `ghcr.io/ashishbhatiya18/*` images stay on tags and update with `home stack update`, except nikview: pinned, and re-pinned by its CI through `image-bump.yml` (a `repository_dispatch`), so a push to nikview's main is live on cd within minutes. Traefik reads Docker through `socket-proxy` (read-only API) in each network stack, never the socket.

On a node, by hand: `~/localstack/stacks/node.sh start|stop|restart|status [stack…]`. Each node's `/home/dietpi/localstack/` holds exactly: `stacks/` (deployed files, with `.release`), `releases/` (extracted bundles), `data/` (state) and `secrets/`.

## Cloudflare

Tunnels, their ingress routes and DNS for every zone are declared in `cloud/` (`tunnels/<name>.yaml`, `zones/<zone>.yaml`) and applied from the Mac with `home cloud` — not by CI:

```sh
home cloud plan            # what would change to make Cloudflare match cloud/
home cloud apply           # do it (snapshot first; `home cloud undo` reverts)
home route add|set|remove <host>   # edit the files and apply in one step
```

Cloudflare Pages projects, cache rules and Tailscale settings (split DNS, auth keys) are managed in their dashboards.

## Container hardening

Every service starts from this baseline, and `scripts/hardening-audit.py` (CI, every push) fails a stack that drops any of it:

```yaml
    user: "1000:1000"          # explicit, even when the image already runs non-root
    cap_drop: [ALL]            # cap_add only what the process needs
    security_opt: [no-new-privileges:true]
    read_only: true            # plus tmpfs for the paths it really writes (/tmp)
```

No `privileged`, host network, Docker socket or host `/` mount. An exception is a label on the service that says why: `hardening.root=<why>` (runs as root: Postgres, Redis, Kopia, dnsdist, socket-proxy, Tailscale, CrowdSec), `hardening.host-access=<why>` (dnsdist's and Tailscale's host network, socket-proxy's read-only socket), `hardening.caps=<why>` (Tailscale's NET_ADMIN, CrowdSec's SETUID/SETGID for its notification plugins) or `hardening.writable=<why>` (ExcaliDash's backend, whose entrypoint replaces part of /app at every start; every other service is read-only). Run it locally with `python3 scripts/hardening-audit.py nodes/*/*/compose.yaml`.

## CI checks

`.github/workflows/validate.yml` runs on every push/PR:
- **Compose validation**: runs `docker compose config --quiet` on any changed `compose.yaml`. Stub env files are generated automatically so missing secrets don't block validation.
- **Shell lint**: `shellcheck nodes/node.sh`
- **Hardening audit**: `scripts/hardening-audit.py` on every compose file (see "Container hardening")

`node-bundles.yml` validates all compose files of a node again before publishing its bundle, so an invalid stack never reaches a node.

Always ensure `docker compose -f nodes/<node>/<stack>/compose.yaml config` passes before pushing a compose change.

## Files intentionally not in git

Everything node-local is outside the deployed files, under `/home/dietpi/localstack/` on the node:
- `data/traefik/acme.json` — TLS certs (must be `chmod 600`), both nodes
- `data/syncthing/` (ab) — app state; the repo's `syncthing/config.xml.template` only seeds a new node
- `secrets/` — env files, Docker secrets, and `secrets/network/authelia/` (Authelia's secrets, `users.yml` and `clients.yml`, managed with `home auth`)
