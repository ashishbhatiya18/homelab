# webtty (Canary at `term2.ab18.in`)

A `FROM scratch` Rust WebTTY workspace (`axum` + `russh` + `russh-sftp` + embedded `@xterm/xterm` / `diff2html` UI) that connects over SSH to a restricted `webtty` user on node `ab`.

## Features
- **Multi-tab PTY sessions**: `Claude`, `agy`, and `Shell` tabs with 256 KB ANSI scrollback replay across disconnects and optional `tmux` persistence.
- **File Explorer**: SFTP-backed directory tree and syntax-highlighted preview scoped strictly to `WORKSPACE_ROOT` (canonicalized, symlink-escape blocked, read-only by default).
- **Git Diff Viewer**: Repo status, unstaged/staged/HEAD diffs, and recent commit diffs rendered with `diff2html`.
- **Artifacts / share links**: the same share model as `term.ab18.in/share`. Each Claude session gets a share space, `~webtty/share/s/<session-id>/`, and is told about it by a SessionStart hook. Whatever Claude publishes there appears in the left panel's **Artifacts** tab, and at `https://term2.ab18.in/share/s/<session-id>#<file>` next to the session's chat history. That link works for anyone who can sign in through Authelia. Published HTML/SVG is only served from `/share/raw` with `CSP: sandbox`, giving it an opaque origin.
- **OAuth Callback Relay**: Paste any `http://localhost:<port>/callback?...` URL from your local browser into the **OAuth Relay** modal to deliver it to `127.0.0.1:<port>` on `ab`.

### Share space setup (automatic)

On every start the server installs, over SFTP as the SSH user:
- `~/.claude/hooks/webtty-share-hook.sh` (from `server/src/share-hook.sh`; needs `jq` on the host)
- a SessionStart hook entry for it, plus the share directory in `permissions.additionalDirectories`, merged into `~/.claude/settings.json` (other settings are kept; an invalid file is left alone)
- the share directory itself

Settings (all optional): `SHARE_BASE_URL` (default `https://term2.ab18.in/share`), `SHARE_DIR` (default `~/share`), `CLAUDE_PROJECTS_DIR` (default `~/.claude/projects`). Sessions started before the hook was installed have no share space until they're resumed or restarted.

## Host Setup on Node `ab` (`dietpi-l`)

1. Run the host setup script on `ab`:
   ```sh
   sudo bash scripts/setup-host.sh
   ```
2. Copy the printed `SHA256:...` host fingerprint into `SSH_HOST_FINGERPRINT` in `compose.yaml`.
3. Install `claude` and `agy` for the `webtty` user (or globally in `/usr/local/bin`), and ensure `/home/dietpi/localstack/secrets/webtty/ssh_key` is readable by uid `1000`.
4. Ensure host firewall (`ufw`/`nftables`) allows TCP `22` from `11.11.11.0/24` (`internal_bridge` subnet) to `11.11.11.1`.
5. Push to `main` (builds `ghcr.io/ashishbhatiya18/webtty:latest`), apply Cloudflare ingress with `home cloud apply`, and deploy with `home deploy dietpi-l`.
