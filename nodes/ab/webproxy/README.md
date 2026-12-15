# webproxy

Extensible reverse proxy for websites that are unreachable from a client
network (for example `hugproxy.ab18.in` -> `https://huggingface.co`).

Each site is protected by a secret path prefix stored outside git in
`/home/dietpi/localstack/secrets/webproxy/<site>_prefix` and follows upstream
`301`/`302`/`303`/`307`/`308` redirects (including CDN redirects) server-side.

## Adding another website

1. Generate a prefix secret on node `ab`:
   ```sh
   openssl rand -hex 16 > /home/dietpi/localstack/secrets/webproxy/<site>_prefix
   chmod 600 /home/dietpi/localstack/secrets/webproxy/<site>_prefix
   ```
2. Add `<site>_prefix` under `secrets:` in `compose.yaml`, and add its hostname
   to the Traefik router rule (`Host(...)` or a new router label).
3. Copy `config/templates/hugproxy.conf.template` to
   `config/templates/<site>.conf.template`, updating `server_name`,
   `$upstream_target_host`, and `${<SITE>_PREFIX}`.
4. Add the hostname to `cloud/tunnels/ab18-localstack.yaml` via
   `home route add <host>`.
