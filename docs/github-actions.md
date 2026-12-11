# GitHub Actions

| Workflow | Trigger | What it does |
|---|---|---|
| `validate.yml` | every push to `main` and every PR | `docker compose config --quiet` on changed compose files (with stub env files); `shellcheck nodes/node.sh`; the container hardening audit (`scripts/hardening-audit.py`) on every compose file |
| `node-bundles.yml` | push to `main` touching `nodes/**` or the bundle Dockerfile; by hand | validates **every** compose file of each changed node, then publishes `ghcr.io/ashishbhatiya18/node-<node>` (`:latest`, `:<sha>`) |
| `build-webtty.yml`, `build-kopia.yml` | push to `main` touching the image's Dockerfile (kopia: its directory) | build the custom images `ghcr.io/ashishbhatiya18/{webtty,kopia}` (nodes never build images); webtty's image wraps a release executable from `ashishbhatiya18/cli` (`VERSION` in its Dockerfile) |
| `image-bump.yml` | `repository_dispatch` `image-published` from an app repo's CI (nikview) | re-pin every stack running that image to `image:tag@digest`, commit to `main`, start `node-bundles.yml` for its node; `home-deploy` rolls it out |
| `immich-bump.yml` | daily, or by hand | if Immich has a newer GitHub release than `nodes/ab/immich` runs: open one PR (label `dependencies`) pinning server and machine learning to it; Dependabot ignores Immich (its thousands of tags made runs slow and rate limited). Needs "Allow GitHub Actions to create and approve pull requests" |

Cloudflare (tunnels, routes, DNS) is not deployed by CI: it is declared in
`cloud/` and applied from the Mac with `home cloud plan|apply` (token in the
Keychain, set up with `home cloud setup`).

## `node-bundles.yml`

A bundle is a `FROM scratch` image holding the node's stacks, `node.conf` and
`node.sh` under `/stacks`. Nodes have no checkout and no agent: `home deploy`
(and its background job on the Mac) rolls the bundle out over SSH. Runs are
queued in commit order so an older run never overwrites `:latest`; it can be
run by hand for one node or both.

## Secrets

GHCR pushes use the workflow's `GITHUB_TOKEN`; `validate.yml` and
`node-bundles.yml` need no secrets. (The CLIs and their Homebrew releases moved
to `ashishbhatiya18/cli`.)

## Troubleshooting

| Symptom | Likely cause | Fix |
|---|---|---|
| compose validate fails on secrets paths | Absolute secret paths (`/home/dietpi/...`) don't exist on the runner | Expected — stub env files are generated; if you see a syntax error instead, fix it |
| shellcheck SC2086 / SC2046 warnings | Unquoted variables in scripts | Quote the variable or add `# shellcheck disable=SC2086` with a comment |
