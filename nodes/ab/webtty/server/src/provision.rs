//! Installs the share space for Claude Code on the host, as the SSH user,
//! so deploying this image is all it takes: the SessionStart hook script in
//! `~/.claude/hooks/`, its registration in `~/.claude/settings.json` (merged:
//! the user's other settings are kept), and the share directory itself,
//! which Claude may write to without a permission prompt.

use crate::share_api::ShareState;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::time::Duration;
use tracing::{info, warn};

const HOOK_TEMPLATE: &str = include_str!("share-hook.sh");
const HOOK_FILE_NAME: &str = "webtty-share-hook.sh";

/// Retries in the background until the host is reachable, so a slow SSH
/// start never delays the server itself.
pub fn spawn(st: ShareState) {
    tokio::spawn(async move {
        let mut delay = Duration::from_secs(2);
        loop {
            match run(&st).await {
                Ok(()) => return,
                Err(e) => {
                    warn!(error = %format!("{e:#}"), retry_in = ?delay, "share provisioning failed");
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(300));
                }
            }
        }
    });
}

async fn mkdir_p(sftp: &russh_sftp::client::SftpSession, path: &str) -> Result<()> {
    let mut cur = String::new();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        cur.push('/');
        cur.push_str(part);
        if sftp.metadata(&cur).await.map(|m| m.is_dir()).unwrap_or(false) {
            continue;
        }
        sftp.create_dir(&cur)
            .await
            .with_context(|| format!("cannot create {cur}"))?;
    }
    Ok(())
}

async fn write_if_changed(sftp: &russh_sftp::client::SftpSession, path: &str, content: &[u8]) -> Result<bool> {
    if let Ok(existing) = sftp.read(path).await {
        if existing == content {
            return Ok(false);
        }
    }
    create_file(sftp, path, content).await?;
    Ok(true)
}

async fn create_file(sftp: &russh_sftp::client::SftpSession, path: &str, content: &[u8]) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut f = sftp
        .create(path)
        .await
        .with_context(|| format!("cannot create {path}"))?;
    f.write_all(content).await?;
    f.shutdown().await?;
    Ok(())
}

/// Adds the hook and the share directory to settings, keeping everything
/// else. Returns None when nothing needs to change.
pub fn merge_settings(current: &Value, command: &str, share_root: &str) -> Option<Value> {
    let mut s = if current.is_object() { current.clone() } else { json!({}) };
    let before = s.clone();

    let session_start = s
        .as_object_mut()?
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()?
        .entry("SessionStart")
        .or_insert_with(|| json!([]));
    if let Some(groups) = session_start.as_array_mut() {
        // Drop stale copies of our hook (e.g. an older path), keep the rest.
        for g in groups.iter_mut() {
            if let Some(hooks) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                hooks.retain(|h| {
                    let c = h["command"].as_str().unwrap_or("");
                    !c.contains(HOOK_FILE_NAME) || c == command
                });
            }
        }
        groups.retain(|g| g["hooks"].as_array().is_none_or(|h| !h.is_empty()));
        let present = groups.iter().any(|g| {
            g["hooks"]
                .as_array()
                .is_some_and(|hs| hs.iter().any(|h| h["command"] == command))
        });
        if !present {
            groups.push(json!({
                "hooks": [{ "type": "command", "command": command, "timeout": 10 }]
            }));
        }
    }

    let dirs = s
        .as_object_mut()?
        .entry("permissions")
        .or_insert_with(|| json!({}))
        .as_object_mut()?
        .entry("additionalDirectories")
        .or_insert_with(|| json!([]));
    if let Some(arr) = dirs.as_array_mut() {
        if !arr.iter().any(|d| d == share_root) {
            arr.push(json!(share_root));
        }
    }

    (s != before).then_some(s)
}

async fn run(st: &ShareState) -> Result<()> {
    let sftp = st.ssh.open_sftp().await?;
    let paths = st.paths(&sftp).await?;
    let base_url = st.cfg.share_base_url.trim_end_matches('/');

    mkdir_p(&sftp, &format!("{}/s", paths.share_root)).await?;

    let hooks_dir = format!("{}/.claude/hooks", paths.home);
    mkdir_p(&sftp, &hooks_dir).await?;
    let hook_path = format!("{hooks_dir}/{HOOK_FILE_NAME}");
    let script = HOOK_TEMPLATE
        .replace("@SHARE_DIR@", &paths.share_root)
        .replace("@SHARE_BASE_URL@", base_url);
    if write_if_changed(&sftp, &hook_path, script.as_bytes()).await? {
        info!(path = %hook_path, "installed share hook");
    }

    let settings_path = format!("{}/.claude/settings.json", paths.home);
    let current = match sftp.read(&settings_path).await {
        Ok(data) => match serde_json::from_slice::<Value>(&data) {
            Ok(v) => v,
            Err(e) => {
                // Never clobber a file the user is halfway through editing.
                let _ = sftp.close().await;
                warn!(path = %settings_path, error = %e, "settings.json is not valid JSON; share hook not registered");
                return Ok(());
            }
        },
        Err(_) => json!({}),
    };
    let command = format!("bash {hook_path}");
    if let Some(merged) = merge_settings(&current, &command, &paths.share_root) {
        let mut text = serde_json::to_string_pretty(&merged)?;
        text.push('\n');
        create_file(&sftp, &settings_path, text.as_bytes()).await?;
        info!(path = %settings_path, "registered share hook in Claude settings");
    }

    let _ = sftp.close().await;
    info!(share_root = %paths.share_root, "share space ready");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_without_losing_settings() {
        let cmd = "bash /home/w/.claude/hooks/webtty-share-hook.sh";
        let cur = json!({
            "theme": "auto",
            "hooks": { "SessionStart": [
                { "hooks": [{ "type": "command", "command": "echo hi" }] },
                { "hooks": [{ "type": "command", "command": "bash /old/webtty-share-hook.sh" }] }
            ]},
            "permissions": { "allow": ["Bash(ls)"] }
        });
        let merged = merge_settings(&cur, cmd, "/home/w/share").unwrap();
        assert_eq!(merged["theme"], "auto");
        assert_eq!(merged["permissions"]["allow"][0], "Bash(ls)");
        assert_eq!(merged["permissions"]["additionalDirectories"][0], "/home/w/share");
        let groups = merged["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(groups.len(), 2, "{merged}");
        assert_eq!(groups[0]["hooks"][0]["command"], "echo hi");
        assert_eq!(groups[1]["hooks"][0]["command"], cmd);
        assert!(merge_settings(&merged, cmd, "/home/w/share").is_none());
    }
}
