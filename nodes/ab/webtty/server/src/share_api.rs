//! Share viewer at /share: the same model as term.ab18.in/share. Every Claude
//! Code session gets a share space, `<share root>/s/<session-id>/` (created
//! by the SessionStart hook that `provision` installs), and the viewer lists
//! sessions, renders their chat history from the transcript JSONL in
//! `~/.claude/projects`, and shows the documents Claude published there.
//!
//! Everything is read over SFTP as the host `webtty` user, like the file
//! explorer. This runs on the same origin as /ws (which spawns shells), so
//! anything Claude wrote is only served from /share/raw with
//! "CSP: sandbox": an opaque origin with no same-origin access to the app.

use crate::config::AppConfig;
use crate::ssh::SshPool;
use anyhow::{Context, Result};
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use russh_sftp::client::SftpSession;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, OnceCell};
use tracing::warn;

const MAX_SESSIONS: usize = 30;
const TITLE_SCAN_BYTES: usize = 256 * 1024;
const DOC_TITLE_SCAN_BYTES: usize = 4096;
const MAX_RAW_BYTES: u64 = 25 * 1024 * 1024;
const MAX_TRANSCRIPT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TOOL_INPUT_CHARS: usize = 2000;
const MAX_TOOL_RESULT_CHARS: usize = 4000;

/// Published files may run their own scripts (an HTML report with a chart),
/// but get an opaque origin; only the viewer itself may frame them.
const RAW_CSP: &str = "sandbox allow-scripts; frame-ancestors 'self'";

#[derive(Clone)]
pub struct SharePaths {
    pub home: String,
    pub share_root: String,
    pub projects_dir: String,
}

#[derive(Clone)]
pub struct ShareState {
    pub cfg: AppConfig,
    pub ssh: SshPool,
    paths: Arc<OnceCell<SharePaths>>,
    summaries: Arc<Mutex<HashMap<String, Summary>>>,
}

impl ShareState {
    pub fn new(cfg: AppConfig, ssh: SshPool) -> Self {
        Self {
            cfg,
            ssh,
            paths: Arc::new(OnceCell::new()),
            summaries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Host paths, resolved once from the SSH user's home directory unless
    /// SHARE_DIR / CLAUDE_PROJECTS_DIR override them.
    pub async fn paths(&self, sftp: &SftpSession) -> Result<SharePaths> {
        self.paths
            .get_or_try_init(|| async {
                let home = sftp
                    .canonicalize(".")
                    .await
                    .context("cannot resolve the SSH user's home directory")?;
                let home = home.trim_end_matches('/').to_string();
                let share_root = self
                    .cfg
                    .share_dir
                    .clone()
                    .unwrap_or_else(|| format!("{home}/share"));
                let projects_dir = self
                    .cfg
                    .claude_projects_dir
                    .clone()
                    .unwrap_or_else(|| format!("{home}/.claude/projects"));
                Ok::<_, anyhow::Error>(SharePaths {
                    home,
                    share_root,
                    projects_dir,
                })
            })
            .await
            .cloned()
    }
}

// --- validation ---------------------------------------------------------------

pub fn is_session_id(id: &str) -> bool {
    let b = id.as_bytes();
    if b.len() != 36 {
        return false;
    }
    b.iter().enumerate().all(|(i, c)| match i {
        8 | 13 | 18 | 23 => *c == b'-',
        _ => c.is_ascii_hexdigit(),
    })
}

/// Flat file names only: no separators, no leading dot, nothing odd.
fn is_doc_name(name: &str) -> bool {
    let b = name.as_bytes();
    if b.is_empty() || b.len() > 200 || name == "manifest.json" || name.ends_with(".tmp") {
        return false;
    }
    if !(b[0].is_ascii_alphanumeric() || b[0] == b'_') {
        return false;
    }
    b.iter()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b' '))
}

fn ext_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, ext)) => format!(".{}", ext.to_ascii_lowercase()),
        None => String::new(),
    }
}

fn doc_type(name: &str) -> &'static str {
    match ext_of(name).as_str() {
        ".md" | ".markdown" => "markdown",
        ".html" | ".htm" => "html",
        ".png" | ".jpg" | ".jpeg" | ".gif" | ".webp" | ".svg" => "image",
        ".pdf" => "pdf",
        ".js" | ".mjs" | ".ts" | ".tsx" | ".jsx" | ".json" | ".py" | ".go" | ".rs" | ".sh"
        | ".bash" | ".yaml" | ".yml" | ".toml" | ".ini" | ".sql" | ".css" | ".java" | ".c"
        | ".h" | ".cpp" | ".rb" | ".php" | ".tf" | ".hcl" | ".xml" | ".diff" | ".patch"
        | ".dockerfile" => "code",
        ".txt" | ".log" | ".csv" | ".tsv" => "text",
        _ => "other",
    }
}

fn raw_content_type(name: &str) -> &'static str {
    match ext_of(name).as_str() {
        ".html" | ".htm" => "text/html; charset=utf-8",
        ".svg" => "image/svg+xml",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        ".pdf" => "application/pdf",
        _ => "text/plain; charset=utf-8",
    }
}

fn iso(secs: u32) -> String {
    chrono::DateTime::from_timestamp(i64::from(secs), 0)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn truncate(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}\n… ({} more characters)", count - max)
}

// --- SFTP helpers ---------------------------------------------------------------

async fn read_head(sftp: &SftpSession, path: &str, max: usize) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut file = sftp.open(path).await.ok()?;
    let mut buf = vec![0u8; max];
    let mut n = 0;
    while n < max {
        match file.read(&mut buf[n..]).await {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    buf.truncate(n);
    Some(buf)
}

/// Reads a published file, refusing anything that isn't a plain file sitting
/// directly in the session's share directory: in particular a symlink planted
/// there pointing at e.g. ~/.claude/.credentials.json.
async fn resolve_doc(sftp: &SftpSession, root: &str, id: &str, name: &str) -> Option<(String, u64, u32)> {
    if !is_session_id(id) || !is_doc_name(name) {
        return None;
    }
    let path = format!("{root}/s/{id}/{name}");
    let lmeta = sftp.symlink_metadata(&path).await.ok()?;
    if !lmeta.file_type().is_file() {
        return None;
    }
    let canon_root = sftp.canonicalize(root).await.ok()?;
    let real = sftp.canonicalize(&path).await.ok()?;
    if real != format!("{}/s/{id}/{name}", canon_root.trim_end_matches('/')) {
        return None;
    }
    Some((path, lmeta.size.unwrap_or(0), lmeta.mtime.unwrap_or(0)))
}

// --- transcripts ----------------------------------------------------------------

#[derive(Clone, Default, Serialize)]
pub struct Summary {
    title: Option<String>,
    cwd: Option<String>,
    started_at: Option<String>,
}

struct TranscriptEntry {
    file: String,
    mtime: u32,
}

async fn list_transcripts(sftp: &SftpSession, projects_dir: &str) -> HashMap<String, TranscriptEntry> {
    let mut out = HashMap::new();
    let Ok(projects) = sftp.read_dir(projects_dir).await else {
        return out;
    };
    for dir in projects {
        let dname = dir.file_name();
        if dname.starts_with('.') || !dir.metadata().is_dir() {
            continue;
        }
        let dpath = format!("{projects_dir}/{dname}");
        let Ok(files) = sftp.read_dir(&dpath).await else {
            continue;
        };
        for f in files {
            let name = f.file_name();
            let Some(id) = name.strip_suffix(".jsonl") else {
                continue;
            };
            if !is_session_id(id) {
                continue;
            }
            let mtime = f.metadata().mtime.unwrap_or(0);
            let entry = TranscriptEntry {
                file: format!("{dpath}/{name}"),
                mtime,
            };
            if out.get(id).is_none_or(|e: &TranscriptEntry| e.mtime < mtime) {
                out.insert(id.to_string(), entry);
            }
        }
    }
    out
}

async fn find_transcript(sftp: &SftpSession, projects_dir: &str, id: &str) -> Option<TranscriptEntry> {
    let projects = sftp.read_dir(projects_dir).await.ok()?;
    for dir in projects {
        let dname = dir.file_name();
        if dname.starts_with('.') || !dir.metadata().is_dir() {
            continue;
        }
        let file = format!("{projects_dir}/{dname}/{id}.jsonl");
        if let Ok(meta) = sftp.metadata(&file).await {
            return Some(TranscriptEntry {
                file,
                mtime: meta.mtime.unwrap_or(0),
            });
        }
    }
    None
}

fn user_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Slash commands, their output and system caveats are recorded as user
/// messages wrapped in tags like <command-name> / <local-command-stdout>.
fn is_command_noise(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<command-") || t.starts_with("<local-command-") || t.starts_with("<system-reminder")
}

fn summarize(head: &[u8]) -> Summary {
    let mut s = Summary::default();
    for line in String::from_utf8_lossy(head).lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue; // blank, or the last line cut off by the scan limit
        };
        if s.cwd.is_none() {
            s.cwd = entry["cwd"].as_str().map(str::to_string);
        }
        if s.started_at.is_none() {
            s.started_at = entry["timestamp"].as_str().map(str::to_string);
        }
        if entry["type"] != "user"
            || entry["isMeta"].as_bool().unwrap_or(false)
            || entry["isSidechain"].as_bool().unwrap_or(false)
        {
            continue;
        }
        let text = user_text(&entry["message"]["content"]);
        let text = text.trim();
        if text.is_empty() || is_command_noise(text) {
            continue;
        }
        s.title = Some(text.lines().next().unwrap_or("").chars().take(120).collect());
        break;
    }
    s
}

fn stringify_tool_input(input: &Value) -> String {
    if input.is_null() {
        return String::new();
    }
    if let Some(obj) = input.as_object() {
        if obj.len() <= 3 {
            for key in ["command", "file_path", "pattern", "url", "query", "description"] {
                if let Some(v) = obj.get(key).and_then(Value::as_str) {
                    return truncate(v, MAX_TOOL_INPUT_CHARS);
                }
            }
        }
    }
    truncate(
        &serde_json::to_string_pretty(input).unwrap_or_default(),
        MAX_TOOL_INPUT_CHARS,
    )
}

fn tool_result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|b| match b["type"].as_str() {
                Some("text") => b["text"].as_str().unwrap_or("").to_string(),
                Some("image") => "[image]".to_string(),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum ChatBlock {
    Text { text: String },
    Meta { text: String },
    Tool { name: String, input: String },
    Result {
        text: String,
        #[serde(rename = "isError")]
        is_error: bool,
    },
}

#[derive(Serialize)]
struct ChatMessage {
    role: &'static str,
    ts: Option<String>,
    blocks: Vec<ChatBlock>,
}

/// Turns a transcript into a compact list of chat messages. Tool results
/// arrive as user-role entries but belong to the assistant's turn, so they
/// are folded into the preceding assistant message.
fn read_chat(data: &[u8]) -> Vec<ChatMessage> {
    let mut messages: Vec<ChatMessage> = Vec::new();
    let mut push = |role: &'static str, ts: Option<String>, blocks: Vec<ChatBlock>| {
        if blocks.is_empty() {
            return;
        }
        if let Some(last) = messages.last_mut() {
            if last.role == role {
                last.blocks.extend(blocks);
                return;
            }
        }
        messages.push(ChatMessage { role, ts, blocks });
    };

    for line in String::from_utf8_lossy(data).lines() {
        if line.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry["isSidechain"].as_bool().unwrap_or(false) || entry["message"].is_null() {
            continue;
        }
        let ts = entry["timestamp"].as_str().map(str::to_string);
        let content = &entry["message"]["content"];
        match entry["type"].as_str() {
            Some("user") => {
                if entry["isMeta"].as_bool().unwrap_or(false) {
                    continue;
                }
                if let Some(s) = content.as_str() {
                    let text = s.trim();
                    if !text.is_empty() {
                        let block = if is_command_noise(text) {
                            ChatBlock::Meta { text: text.to_string() }
                        } else {
                            ChatBlock::Text { text: text.to_string() }
                        };
                        push("user", ts, vec![block]);
                    }
                    continue;
                }
                let Some(arr) = content.as_array() else {
                    continue;
                };
                let mut user_blocks = Vec::new();
                let mut result_blocks = Vec::new();
                for b in arr {
                    match b["type"].as_str() {
                        Some("tool_result") => result_blocks.push(ChatBlock::Result {
                            text: truncate(&tool_result_text(&b["content"]), MAX_TOOL_RESULT_CHARS),
                            is_error: b["is_error"].as_bool().unwrap_or(false),
                        }),
                        Some("text") => {
                            let t = b["text"].as_str().unwrap_or("");
                            if !t.trim().is_empty() {
                                user_blocks.push(if is_command_noise(t) {
                                    ChatBlock::Meta { text: t.to_string() }
                                } else {
                                    ChatBlock::Text { text: t.to_string() }
                                });
                            }
                        }
                        Some("image") => user_blocks.push(ChatBlock::Meta {
                            text: "[image]".to_string(),
                        }),
                        _ => {}
                    }
                }
                push("assistant", ts.clone(), result_blocks);
                push("user", ts, user_blocks);
            }
            Some("assistant") => {
                let Some(arr) = content.as_array() else {
                    continue;
                };
                let mut blocks = Vec::new();
                for b in arr {
                    match b["type"].as_str() {
                        Some("text") => {
                            let t = b["text"].as_str().unwrap_or("");
                            if !t.trim().is_empty() {
                                blocks.push(ChatBlock::Text { text: t.to_string() });
                            }
                        }
                        Some("tool_use") => blocks.push(ChatBlock::Tool {
                            name: b["name"].as_str().unwrap_or("tool").to_string(),
                            input: stringify_tool_input(&b["input"]),
                        }),
                        _ => {} // thinking blocks are intentionally skipped
                    }
                }
                push("assistant", ts, blocks);
            }
            _ => {}
        }
    }
    messages
}

// --- sessions -----------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DocInfo {
    file: String,
    title: String,
    #[serde(rename = "type")]
    kind: &'static str,
    size: u64,
    mtime: String,
    #[serde(skip)]
    mtime_secs: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionInfo {
    id: String,
    title: String,
    cwd: Option<String>,
    started_at: Option<String>,
    updated_at: String,
    has_transcript: bool,
    doc_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    docs: Option<Vec<DocInfo>>,
}

fn doc_title(head: &[u8], name: &str, kind: &str) -> String {
    let text = String::from_utf8_lossy(head);
    let found = match kind {
        "markdown" => text
            .lines()
            .find_map(|l| l.strip_prefix("# ").map(|t| t.trim().to_string())),
        "html" => {
            let lower = text.to_ascii_lowercase();
            lower.find("<title").and_then(|start| {
                let open_end = start + lower[start..].find('>')? + 1;
                let close = open_end + lower[open_end..].find("</title>")?;
                Some(text[open_end..close].trim().to_string())
            })
        }
        _ => None,
    };
    match found {
        Some(t) if !t.is_empty() => t.chars().take(160).collect(),
        _ => name.to_string(),
    }
}

async fn list_docs(sftp: &SftpSession, root: &str, id: &str) -> Vec<DocInfo> {
    let dir = format!("{root}/s/{id}");
    let Ok(entries) = sftp.read_dir(&dir).await else {
        return Vec::new();
    };
    let mut docs = Vec::new();
    for e in entries {
        let name = e.file_name();
        let meta = e.metadata();
        // readdir attributes are lstat's, so a symlink is never listed.
        if !is_doc_name(&name) || !meta.file_type().is_file() {
            continue;
        }
        let kind = doc_type(&name);
        let title = if kind == "markdown" || kind == "html" {
            match read_head(sftp, &format!("{dir}/{name}"), DOC_TITLE_SCAN_BYTES).await {
                Some(head) => doc_title(&head, &name, kind),
                None => name.clone(),
            }
        } else {
            name.clone()
        };
        let mtime_secs = meta.mtime.unwrap_or(0);
        docs.push(DocInfo {
            file: name,
            title,
            kind,
            size: meta.size.unwrap_or(0),
            mtime: iso(mtime_secs),
            mtime_secs,
        });
    }
    docs.sort_by(|a, b| b.mtime_secs.cmp(&a.mtime_secs).then_with(|| a.file.cmp(&b.file)));
    docs
}

async fn read_manifest(sftp: &SftpSession, root: &str, id: &str) -> Option<Value> {
    let data = read_head(sftp, &format!("{root}/s/{id}/manifest.json"), 64 * 1024).await?;
    serde_json::from_slice(&data).ok()
}

impl ShareState {
    /// A session's first prompt never changes once written, so a found title
    /// is cached for good; sessions without one yet are re-read each time.
    async fn summary(&self, sftp: &SftpSession, file: &str) -> Summary {
        if let Some(s) = self.summaries.lock().await.get(file) {
            if s.title.is_some() {
                return s.clone();
            }
        }
        let summary = match read_head(sftp, file, TITLE_SCAN_BYTES).await {
            Some(head) => summarize(&head),
            None => Summary::default(),
        };
        self.summaries
            .lock()
            .await
            .insert(file.to_string(), summary.clone());
        summary
    }

    async fn session_info(
        &self,
        sftp: &SftpSession,
        root: &str,
        id: &str,
        transcript: Option<&TranscriptEntry>,
    ) -> SessionInfo {
        let manifest = read_manifest(sftp, root, id).await;
        let docs = list_docs(sftp, root, id).await;
        let summary = match transcript {
            Some(t) => self.summary(sftp, &t.file).await,
            None => Summary::default(),
        };
        let manifest_str = |key: &str| {
            manifest
                .as_ref()
                .and_then(|m| m[key].as_str())
                .map(str::to_string)
        };
        let started_at = summary.started_at.clone().or_else(|| manifest_str("started_at"));
        let mut updated = transcript.map(|t| t.mtime).unwrap_or(0);
        for d in &docs {
            updated = updated.max(d.mtime_secs);
        }
        let updated_at = if updated > 0 {
            iso(updated)
        } else {
            started_at.clone().unwrap_or_default()
        };
        SessionInfo {
            id: id.to_string(),
            title: summary
                .title
                .clone()
                .or_else(|| docs.first().map(|d| d.title.clone()))
                .unwrap_or_else(|| "Untitled session".to_string()),
            cwd: summary.cwd.clone().or_else(|| manifest_str("cwd")),
            started_at,
            updated_at,
            has_transcript: transcript.is_some(),
            doc_count: docs.len(),
            docs: Some(docs),
        }
    }
}

// --- handlers -----------------------------------------------------------------

fn err(status: StatusCode, msg: impl std::fmt::Display) -> Response {
    (status, Json(serde_json::json!({ "error": msg.to_string() }))).into_response()
}

async fn open(st: &ShareState) -> Result<(SftpSession, SharePaths), Response> {
    let sftp = st
        .ssh
        .open_sftp()
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
    let paths = st
        .paths(&sftp)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
    Ok((sftp, paths))
}

/// Only the most recent sessions are listed. Candidates are picked by a cheap
/// recency key (transcript mtime, or the share directory's mtime, which
/// changes whenever a document is added) so only those few get read.
pub async fn api_sessions(State(st): State<ShareState>) -> Response {
    let (sftp, paths) = match open(&st).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let transcripts = list_transcripts(&sftp, &paths.projects_dir).await;
    let mut candidates: HashMap<String, u32> =
        transcripts.iter().map(|(id, t)| (id.clone(), t.mtime)).collect();
    if let Ok(shared) = sftp.read_dir(format!("{}/s", paths.share_root)).await {
        for d in shared {
            let id = d.file_name();
            if !is_session_id(&id) || !d.metadata().is_dir() {
                continue;
            }
            let m = d.metadata().mtime.unwrap_or(0);
            let e = candidates.entry(id).or_insert(0);
            *e = (*e).max(m);
        }
    }
    let mut ranked: Vec<(String, u32)> = candidates.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1));
    ranked.truncate(MAX_SESSIONS);

    let mut sessions = Vec::with_capacity(ranked.len());
    for (id, _) in ranked {
        let mut info = st
            .session_info(&sftp, &paths.share_root, &id, transcripts.get(&id))
            .await;
        info.docs = None;
        sessions.push(info);
    }
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let _ = sftp.close().await;
    Json(serde_json::json!({ "sessions": sessions })).into_response()
}

pub async fn api_session(State(st): State<ShareState>, Path(id): Path<String>) -> Response {
    if !is_session_id(&id) {
        return err(StatusCode::NOT_FOUND, "not found");
    }
    let (sftp, paths) = match open(&st).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let transcript = find_transcript(&sftp, &paths.projects_dir, &id).await;
    let has_dir = sftp
        .metadata(format!("{}/s/{id}", paths.share_root))
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false);
    if transcript.is_none() && !has_dir {
        let _ = sftp.close().await;
        return err(StatusCode::NOT_FOUND, "not found");
    }
    let info = st
        .session_info(&sftp, &paths.share_root, &id, transcript.as_ref())
        .await;
    let _ = sftp.close().await;
    Json(info).into_response()
}

pub async fn api_chat(State(st): State<ShareState>, Path(id): Path<String>) -> Response {
    if !is_session_id(&id) {
        return err(StatusCode::NOT_FOUND, "no transcript");
    }
    let (sftp, paths) = match open(&st).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(t) = find_transcript(&sftp, &paths.projects_dir, &id).await else {
        let _ = sftp.close().await;
        return err(StatusCode::NOT_FOUND, "no transcript");
    };
    let size = sftp
        .metadata(&t.file)
        .await
        .ok()
        .and_then(|m| m.size)
        .unwrap_or(0);
    if size > MAX_TRANSCRIPT_BYTES {
        let _ = sftp.close().await;
        return err(StatusCode::PAYLOAD_TOO_LARGE, "transcript too large to render");
    }
    let data = match sftp.read(&t.file).await {
        Ok(d) => d,
        Err(e) => {
            warn!(file = %t.file, error = %e, "share: failed to read transcript");
            let _ = sftp.close().await;
            return err(StatusCode::INTERNAL_SERVER_ERROR, "failed to read transcript");
        }
    };
    let _ = sftp.close().await;
    let messages = tokio::task::spawn_blocking(move || read_chat(&data))
        .await
        .unwrap_or_default();
    Json(serde_json::json!({ "messages": messages })).into_response()
}

pub async fn raw(State(st): State<ShareState>, Path((id, name)): Path<(String, String)>) -> Response {
    let not_found = || (StatusCode::NOT_FOUND, "not found").into_response();
    let (sftp, paths) = match open(&st).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some((path, size, _)) = resolve_doc(&sftp, &paths.share_root, &id, &name).await else {
        let _ = sftp.close().await;
        return not_found();
    };
    if size > MAX_RAW_BYTES {
        let _ = sftp.close().await;
        return (StatusCode::PAYLOAD_TOO_LARGE, "file too large").into_response();
    }
    let data = sftp.read(&path).await;
    let _ = sftp.close().await;
    let Ok(data) = data else {
        return not_found();
    };
    let mut res = Response::new(Body::from(data));
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(raw_content_type(&name)));
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(RAW_CSP));
    h.insert("X-Frame-Options", HeaderValue::from_static("SAMEORIGIN"));
    res
}

pub fn shell_csp() -> HeaderValue {
    HeaderValue::from_static(
        "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_ids_and_names() {
        assert!(is_session_id("0f8fad5b-d9cb-469f-a165-70867728950e"));
        assert!(!is_session_id("0f8fad5b-d9cb-469f-a165-70867728950"));
        assert!(!is_session_id("../../etc/passwd-aaaa-bbbb-cccc-dddddddddddd"));
        assert!(is_doc_name("plan.md"));
        assert!(is_doc_name("Report 2026.html"));
        assert!(!is_doc_name(".env"));
        assert!(!is_doc_name("manifest.json"));
        assert!(!is_doc_name("a/b.md"));
        assert!(!is_doc_name(".."));
        assert!(!is_doc_name("x.md.tmp"));
    }

    #[test]
    fn titles_and_types() {
        assert_eq!(doc_type("a.MD"), "markdown");
        assert_eq!(doc_type("a.svg"), "image");
        assert_eq!(doc_title(b"intro\n# Hello there\n", "a.md", "markdown"), "Hello there");
        assert_eq!(
            doc_title(b"<html><head><TITLE> Chart </TITLE>", "a.html", "html"),
            "Chart"
        );
        assert_eq!(doc_title(b"<p>no title", "a.html", "html"), "a.html");
    }

    #[test]
    fn summarizes_and_reads_chat() {
        let jsonl = concat!(
            r#"{"type":"user","cwd":"/w","timestamp":"t0","message":{"content":"<command-name>/x</command-name>"}}"#, "\n",
            r#"{"type":"user","timestamp":"t1","message":{"content":"Fix the bug\nplease"}}"#, "\n",
            r#"{"type":"assistant","timestamp":"t2","message":{"content":[{"type":"thinking","thinking":"…"},{"type":"text","text":"On it"},{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]}}"#, "\n",
            r#"{"type":"user","timestamp":"t3","message":{"content":[{"type":"tool_result","content":"a\nb","is_error":false}]}}"#, "\n",
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"hidden"}]}}"#, "\n",
        );
        let s = summarize(jsonl.as_bytes());
        assert_eq!(s.title.as_deref(), Some("Fix the bug"));
        assert_eq!(s.cwd.as_deref(), Some("/w"));
        assert_eq!(s.started_at.as_deref(), Some("t0"));

        let chat = serde_json::to_value(read_chat(jsonl.as_bytes())).unwrap();
        assert_eq!(chat.as_array().unwrap().len(), 2, "{chat}");
        assert_eq!(chat[0]["role"], "user");
        assert_eq!(chat[0]["blocks"][0]["kind"], "meta");
        assert_eq!(chat[0]["blocks"][1]["kind"], "text");
        assert_eq!(chat[1]["role"], "assistant");
        assert_eq!(chat[1]["blocks"][1]["input"], "ls");
        assert_eq!(chat[1]["blocks"][2]["kind"], "result");
        assert_eq!(chat[1]["blocks"][2]["isError"], false);
    }
}
