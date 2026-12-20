# CD Node — Deployment Guide
**Node:** 10.10.10.12 · Raspberry Pi 4 (ARM) · user: dietpi

## Stacks
| Stack | Services |
|---|---|
| `network` | traefik, cloudflared (cd's only tunnel, cd-localstack: every public hostname → Traefik), crowdsec (agent: Traefik's log → ab's CrowdSec), socket-proxy, tailscale, dnsdist + blocky (DNS for the LAN and Tailscale at 10.10.10.12; the router hands it out) |
| `localstack` | heartbeat |
| `citrusdental` | api, peripheral |

---

## Phase 0 — Prerequisites

SSH into the node and verify everything is present.

```sh
ssh dietpi@10.10.10.12

docker version           # Docker Engine
docker compose version   # Compose plugin (not standalone)
rsync --version | head -1
ls /dev/net/tun          # required by Tailscale
```

Install Docker if missing:
```sh
curl -fsSL https://get.docker.com | sh
sudo usermod -aG docker dietpi
# log out and back in
```

---

### Host settings (Docker and time sync)

Set these before the first deploy; nothing in the bundle manages them. Node cd already runs mode 4;
its Docker still logs to journald (switch it the same way at a quiet moment).

`/etc/docker/daemon.json`:
```json
{
    "data-root": "/mnt/dietpi_userdata/docker-data",
    "log-driver": "local",
    "live-restore": true,
    "log-level": "warn",
    "debug": false,
    "metrics-addr": "0.0.0.0:9323"
}
```
```sh
sudo dockerd --validate --config-file /etc/docker/daemon.json && sudo systemctl restart docker
sudo /boot/dietpi/func/dietpi-set_software ntpd-mode 4   # continuous time sync (CONFIG_NTP_MODE=4)
```
Why (22 Nov 2026, node ab): with `CONFIG_NTP_MODE=3` DietPi restarted time sync hourly at :17, the clock
jumped back, journald rotated its files, and dockerd crashed with SIGBUS while reading container logs from
the journal (`log-driver: journald`); systemd restarted Docker and every container with it (postgres
included). Mode 4 stops the jumps, `local` logging takes the journal out of Docker's path, and
`live-restore` keeps containers running if dockerd restarts anyway. A changed log driver applies only to
recreated containers: `~/localstack/stacks/node.sh recreate`.

---

## Phase 1 — Registry access

Each node runs from its **bundle** (`ghcr.io/ashishbhatiya18/node-cd`), published by
`.github/workflows/node-bundles.yml` on every push to `main` that touches `nodes/`.
There is no git checkout and no agent on the node: `home` (on your Mac) deploys over
SSH. The node only needs a read-only GHCR login for private images:

```sh
docker login ghcr.io -u ashishbhatiya18   # token with read:packages
```

---

## Phase 2 — Add the node to `home` (on your Mac)

In `~/.config/home/config.yaml`:

```yaml
nodes:
  - name: dietpi
    ssh: dietpi@10.10.10.12
    stacks_dir: /home/dietpi/localstack/stacks
    bundle: ghcr.io/ashishbhatiya18/node-cd
```

---

## Phase 3 — Create secrets

All secrets live in `/home/dietpi/localstack/secrets/`. This directory is never committed to git.

```sh
mkdir -p /home/dietpi/localstack/secrets
chmod 700 /home/dietpi/localstack/secrets
```

### 3a — Network stack secrets

```sh
mkdir -p secrets/network && chmod 700 secrets/network

# Tailscale auth key — generate at https://login.tailscale.com/admin/settings/keys
echo "tskey-auth-XXXX" > secrets/network/ts_auth_key

# Cloudflare DNS API token — used by Traefik for ACME DNS-01 challenge
# Needs Zone:Read and DNS:Edit permissions
echo "your-cf-dns-api-token" > secrets/network/cf_dns_api_token
```

The tunnel token: from the Mac, `home tunnel token cd-localstack --install`
writes it to `network/cloudflared_tunnel_token`, owned by cloudflared's user
(`sudo chown 65532:65532 network/cloudflared_tunnel_token`).

CrowdSec's agent logs in to ab's CrowdSec as machine `cd`. Generate its
password here (root-owned: CrowdSec runs as root) and register it on ab,
without printing it:

```sh
sudo sh -c 'umask 077; head -c 32 /dev/urandom | base64 | tr -d "=+/\n" > secrets/network/crowdsec_agent_password'
sudo cat secrets/network/crowdsec_agent_password | ssh dietpi@10.10.10.11 \
  'docker exec -i crowdsec sh -c "cscli machines add cd --password \"\$(cat)\" -f /dev/null --force"'
```

### 3b — Citrusdental stack secrets

One secret file per value (`docs/secrets.md`); the api and peripheral read
each one through `X_FILE`. Their plain configuration is in the compose file.

```sh
mkdir -p secrets/citrusdental secrets/api secrets/peripheral/gauth
chmod 700 secrets/citrusdental secrets/api secrets/peripheral


# api: JWT signing key, Postgres URL, OpenAI key
openssl rand -base64 48 > secrets/api/secret_key
echo "postgresql://..." > secrets/api/database_url
echo "sk-..."           > secrets/api/openai_api_key

# peripheral: Google Places key, Slack bot token
echo "AIza..."  > secrets/peripheral/google_api_key
echo "xoxb-..." > secrets/peripheral/slack_access_token

# Google OAuth files (from Google Cloud Console); peripheral rewrites token.json
cp /path/to/credentials.json secrets/peripheral/gauth/credentials.json
cp /path/to/token.json       secrets/peripheral/gauth/token.json
```

### 3c — Localstack stack secrets

```sh
# Heartbeat: the Healthchecks.io ping URL (an env file; see nodes/cd/localstack)
printf "HC_PING_URL='%s'\n" "https://hc-ping.com/<uuid>" > secrets/localstack.env
```

### 3d — Set permissions

```sh
chmod 600 secrets/network/ts_auth_key \
          secrets/network/cf_dns_api_token \
          secrets/localstack.env \
          secrets/api/* \
          secrets/peripheral/google_api_key \
          secrets/peripheral/slack_access_token \
          secrets/peripheral/gauth/credentials.json \
          secrets/peripheral/gauth/token.json
```

The full secrets layout:
```
/home/dietpi/localstack/secrets/
  network/
    ts_auth_key
    cf_dns_api_token
    cloudflared_tunnel_token  (owned by 65532)
    crowdsec_agent_password   (owned by root)
  localstack.env
  localstack/
  monitor.env
  api/
    secret_key
    database_url
    openai_api_key
  peripheral/
    google_api_key
    slack_access_token
    gauth/
      credentials.json
      token.json
```

---

## Phase 4 — Networks

Networks are declared in `nodes/cd/node.conf` and created by `node.sh start` (and so by
`home deploy`) before any stack starts.

---

## Phase 5 — Create Traefik acme.json

Traefik requires this file to exist with strict permissions before it starts. It is node
state, so it lives in `data/`, outside the repo checkout.

```sh
mkdir -p /home/dietpi/localstack/data/traefik
touch /home/dietpi/localstack/data/traefik/acme.json
chmod 600 /home/dietpi/localstack/data/traefik/acme.json
```

---

## Phase 6 — First deploy (from your Mac)

```sh
home deploy dietpi --dry-run   # what will start, in node.conf order
home deploy dietpi
```

This creates the node's networks (from `nodes/cd/node.conf`), syncs the bundle into
`/home/dietpi/localstack/stacks/` and starts every stack in start order, waiting for
each to be healthy. After that, the `home` background job deploys new bundles by itself;
`home deploy dietpi --rollback` returns to the previous release.

On the node, `~/localstack/stacks/node.sh start|stop|restart|status [stack…]` runs the
same lifecycle by hand.

---

## Optional — the `down` CLI on the node

Not a stack: `down` (downloads, in [`ashishbhatiya18/cli`](https://github.com/ashishbhatiya18/cli/tree/main/down)) runs natively. Install or upgrade it, with aria2, ffmpeg, 7zip, yt-dlp and deno, in `/usr/local/bin`:

```sh
curl -fsSL https://raw.githubusercontent.com/ashishbhatiya18/cli/main/down/install.sh | sh
```

---

## Phase 7 — Verify all containers

```sh
docker ps --format "table {{.Names}}\t{{.Status}}\t{{.Image}}"
```

Expected:
```
NAMES             STATUS    IMAGE
traefik           Up        traefik:3.6.10
tailscale         Up        tailscale/tailscale:latest
dnsdist           Up        powerdns/dnsdist-19
blocky            Up (healthy) spx01/blocky:v0.35.0
cloudflared       Up        cloudflare/cloudflared:<version>
crowdsec          Up (healthy) crowdsecurity/crowdsec:<version>
api               Up        ghcr.io/ashishbhatiya18/citrusdental-admin-api:rewrite
peripheral        Up        ghcr.io/ashishbhatiya18/citrusdental-admin-peripheral:rewrite
dockerproxy       Up        ghcr.io/tecnativa/docker-socket-proxy:latest
arcane            Up        ghcr.io/getarcaneapp/arcane-headless:latest
```

Spot checks:
```sh
# Tailscale — node should appear in your admin console
docker exec tailscale tailscale status

# dnsdist → Blocky (from the Mac: full DNS + ingress suite)
dig @127.0.0.1 -p 5354 doubleclick.net   # Blocky: 0.0.0.0
scripts/net-test.sh                      # on the Mac, from the repo

# Traefik routing table
docker exec traefik traefik version
```

---

## Phase 8 — GitOps workflow

From this point no manual deployments are needed.

```
Edit compose or config in repo  →  git commit  →  git push main
  └─► GitHub Actions: validate every compose file of the node, publish node-cd bundle
        └─► home deploy job (every 15 min, from your Mac): sync changed files,
            start changed stacks in order, health check, rollback on failure
```

For Cloudflare tunnels, routes and DNS (from the Mac):
```
Edit cloud/tunnels/*.yaml or cloud/zones/*.yaml  →  home cloud plan  →  home cloud apply
```

---

## Troubleshooting

| Symptom | Likely cause | Fix |
|---|---|---|
| `home deploy` cannot pull the bundle | No GHCR login on the node | `docker login ghcr.io` (read:packages token) |
| `network internal_bridge not found` | Stack started without node.sh | `~/localstack/stacks/node.sh start <stack>` (creates networks first) |
| Traefik fails to start | `data/traefik/acme.json` missing or wrong permissions | `touch /home/dietpi/localstack/data/traefik/acme.json && chmod 600 $_` |
| `api` or `peripheral` won't start | Missing secret file | Check `secrets/api/env`, `secrets/peripheral/env` and credential files exist |
| A push is not deployed | Bundle build failed validation, or the Mac was asleep | Check the *Node bundles* run in Actions; `home jobs` / `home deploy dietpi` |
