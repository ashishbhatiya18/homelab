# webtty (`term.ab18.in`)

A `FROM scratch` Rust WebTTY workspace (`axum` + `russh` + `russh-sftp` + embedded `@xterm/xterm` / `diff2html` UI) that connects over SSH to a restricted `webtty` user on node `ab`.

webtty's source, tests and releases are in [`ashishbhatiya18/cli`](https://github.com/ashishbhatiya18/cli/tree/main/webtty) (features, configuration). This directory is only the stack: `compose.yaml`, the host setup script, and the `Dockerfile` that puts a webtty release's static Linux executable (`VERSION`, checksum-verified) into a `FROM scratch` image, built by `.github/workflows/build-webtty.yml` as `ghcr.io/ashishbhatiya18/webtty` (`:latest` and `:<version>`).

To update webtty: release it in the cli repo (`webtty-vX.Y.Z` tag), bump `VERSION` in the `Dockerfile`, push, then `home stack update dietpi-l` (or `home deploy`).

## Host Setup on Node `ab` (`dietpi-l`)

1. Run the host setup script on `ab`:
   ```sh
   sudo bash scripts/setup-host.sh
   ```
2. Copy the printed `SHA256:...` host fingerprint into `SSH_HOST_FINGERPRINT` in `compose.yaml`.
3. Install `claude` and `agy` for the `webtty` user (or globally in `/usr/local/bin`), and ensure `/home/dietpi/localstack/secrets/webtty/ssh_key` is readable by uid `1000`.
4. Ensure host firewall (`ufw`/`nftables`) allows TCP `22` from `11.11.11.0/24` (`internal_bridge` subnet) to `11.11.11.1`.
5. Push to `main` (builds `ghcr.io/ashishbhatiya18/webtty:latest` from the release in `Dockerfile`), apply Cloudflare ingress with `home cloud apply`, and deploy with `home deploy dietpi-l`.
