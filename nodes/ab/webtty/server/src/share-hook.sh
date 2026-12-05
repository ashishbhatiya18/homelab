#!/usr/bin/env bash
# Claude Code SessionStart hook for term2.ab18.in, installed and kept up to
# date by the webtty server on every start (nodes/ab/webtty/server/src/
# share-hook.sh in the homelab repo): local edits are overwritten.
#
# Runs before the first prompt (and on resume, /clear and compaction) to give
# the session its share space: creates <share dir>/s/<session-id>/ with a
# manifest.json, then injects the directory, its viewer URL and the rules for
# publishing into the session's context. It must never block a session from
# starting, so it always exits 0.

set -u
SHARE_DIR='@SHARE_DIR@'
SHARE_BASE_URL='@SHARE_BASE_URL@'

command -v jq >/dev/null 2>&1 || { echo "share hook: jq not installed, skipping" >&2; exit 0; }

input=$(cat)
id=$(jq -r '.session_id // empty' <<<"$input" 2>/dev/null)
if ! [[ "$id" =~ ^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$ ]]; then
  echo "share hook: unexpected session_id '$id', skipping" >&2
  exit 0
fi

dir="$SHARE_DIR/s/$id"
url="$SHARE_BASE_URL/s/$id"
now=$(date -u +%Y-%m-%dT%H:%M:%SZ)
src=$(jq -r '.source // "startup"' <<<"$input")
cwd=$(jq -r '.cwd // ""' <<<"$input")

if mkdir -p "$dir" 2>/dev/null; then
  if ! manifest=$(jq --arg s "$src" --arg t "$now" '.last_event = {source: $s, at: $t}' "$dir/manifest.json" 2>/dev/null); then
    manifest=$(jq -n --arg id "$id" --arg cwd "$cwd" --arg url "$url" --arg t "$now" --arg s "$src" \
      '{session_id: $id, cwd: (if $cwd == "" then null else $cwd end), url: $url, started_at: $t, last_event: {source: $s, at: $t}}')
  fi
  printf '%s\n' "$manifest" >"$dir/manifest.json.tmp" && mv -f "$dir/manifest.json.tmp" "$dir/manifest.json"
else
  echo "share hook: cannot create $dir" >&2
fi

read -r -d '' context <<'EOF'
Share space for this session:
- Directory: @DIR@/
- Viewer URL: @URL@
- Link to a single document: @URL@#<file-name>

This terminal runs in a browser at term2.ab18.in, where long output is hard to read and copy. Files in the share directory appear in the "Artifacts" tab of the workspace's left panel and on the viewer URL above, next to this session's chat history. The link opens for anyone the user shares it with who can sign in to ab18.in.

When to publish: write a file to the share directory instead of printing in the terminal when the output is
- a design, plan, proposal, report, review, write-up, summary or explanation longer than ~40 lines
- a table longer than ~10 rows, or any comparison matrix
- a diagram, chart or anything visual
- something the user asks to share, show, view, write up or open in the browser
Short answers, status updates and conversation stay in the terminal as usual.

How to publish:
- Markdown (.md) is the default. Start the file with a "# Title" line, which the viewer uses as the document's title. Fenced code blocks get syntax highlighting.
- HTML (.html) is for visual or interactive content. Make it a single self-contained file with inline CSS/JS, and give it a <title>. It runs in a sandboxed iframe without cookies or same-origin access.
- Code, data or logs: save the file with its real extension (.py, .json, .csv, .log ...).
- Images: .svg, .png, .jpg, .webp. Markdown can embed images from the same directory with a relative path, e.g. ![chart](chart.svg).
- File names: lowercase-kebab-case, flat (no subdirectories), e.g. share-viewer-design.md. To revise a document, overwrite the same file.
- Never write secrets (tokens, passwords, private keys, .env values) into a shared file.

After publishing, reply in the terminal with the direct link (<viewer URL>#<file-name>) and a 2-5 line summary of what the document says. Don't also paste the whole document into the terminal.
EOF
context=${context//@DIR@/$dir}
context=${context//@URL@/$url}

jq -n --arg c "$context" '{hookSpecificOutput: {hookEventName: "SessionStart", additionalContext: $c}}'
exit 0
