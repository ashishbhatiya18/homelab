import { useEffect, useRef, useState } from 'preact/hooks';
import { api } from './api';
import type { ShareDoc, ShareSession } from './types';

// Lists what Claude sessions published to their share space (see the
// SessionStart hook in server/src/share-hook.sh), newest first. Opening an
// item shows it in the viewer pane; every item has a shareable link.

const POLL_MS = 8000;

interface Props {
  active: boolean;
  onOpen: (session: string, file: string, title: string) => void;
}

export function shareLink(session: string, file?: string) {
  const base = `${location.origin}/share/s/${session}`;
  return file ? `${base}#${encodeURIComponent(file)}` : base;
}

export async function copyText(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    window.prompt('Copy this link:', text);
    return false;
  }
}

function relTime(iso: string | null) {
  if (!iso) return '';
  const s = Math.round((Date.now() - Date.parse(iso)) / 1000);
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  if (s < 86400 * 7) return `${Math.floor(s / 86400)}d ago`;
  return new Date(iso).toLocaleDateString();
}

const TYPE_ICON: Record<ShareDoc['type'], string> = {
  markdown: '📝',
  html: '🌐',
  image: '🖼',
  pdf: '📄',
  code: '⌨',
  text: '📃',
  other: '·',
};

export function ArtifactsPanel({ active, onOpen }: Props) {
  const [sessions, setSessions] = useState<ShareSession[]>([]);
  const [docs, setDocs] = useState<Record<string, ShareDoc[]>>({});
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const [showAll, setShowAll] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [copied, setCopied] = useState<string>('');
  const autoOpened = useRef(false);
  const openRef = useRef(open);
  openRef.current = open;

  const loadDocs = async (id: string) => {
    try {
      const s = await api.getShareSession(id);
      setDocs((prev) => ({ ...prev, [id]: s.docs || [] }));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const refresh = async () => {
    try {
      const list = await api.listShareSessions();
      setSessions(list);
      setError(null);
      setLoaded(true);
      if (!autoOpened.current) {
        autoOpened.current = true;
        const first = list.find((s) => s.docCount > 0);
        if (first) {
          setOpen((prev) => ({ ...prev, [first.id]: true }));
          void loadDocs(first.id);
        }
      }
      for (const id of Object.keys(openRef.current)) {
        if (openRef.current[id]) void loadDocs(id);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  useEffect(() => {
    if (!active) return;
    void refresh();
    const t = window.setInterval(() => {
      if (!document.hidden) void refresh();
    }, POLL_MS);
    return () => window.clearInterval(t);
  }, [active]);

  const toggle = (id: string) => {
    const next = !open[id];
    setOpen((prev) => ({ ...prev, [id]: next }));
    if (next) void loadDocs(id);
  };

  const copy = async (key: string, link: string) => {
    if (await copyText(link)) {
      setCopied(key);
      window.setTimeout(() => setCopied((c) => (c === key ? '' : c)), 1500);
    }
  };

  const visible = showAll ? sessions : sessions.filter((s) => s.docCount > 0);

  return (
    <div class="sidebar-body">
      <div class="sidebar-header">
        <label class="muted artifacts-toggle" title="Also list sessions that haven't published anything (for their chat history)">
          <input
            type="checkbox"
            checked={showAll}
            onChange={(e) => setShowAll((e.target as HTMLInputElement).checked)}
          />
          all sessions
        </label>
        <span>
          <a class="mini-btn" href="/share" target="_blank" rel="noopener" title="Open the share viewer">↗</a>
          <button class="mini-btn" onClick={() => void refresh()} title="Refresh">↻</button>
        </span>
      </div>
      {error && <div class="error-box">{error}</div>}
      {loaded && visible.length === 0 && (
        <div class="muted pad">
          {showAll ? 'No Claude sessions yet.' : 'Nothing published yet. Ask Claude to write something up or share it.'}
        </div>
      )}
      <div class="tree-list">
        {visible.map((s) => {
          const isOpen = Boolean(open[s.id]);
          const list = docs[s.id] || [];
          return (
            <div key={s.id}>
              <div class="tree-row artifact-session" onClick={() => toggle(s.id)} title={`${s.title}\n${s.cwd || ''}`}>
                <span class="tree-icon">{isOpen ? '▾' : '▸'}</span>
                <span class="artifact-title">
                  <span class="tree-name dir">{s.title}</span>
                  <small class="muted">
                    {relTime(s.updatedAt)}
                    {s.docCount > 0 ? ` · ${s.docCount} doc${s.docCount > 1 ? 's' : ''}` : ''}
                  </small>
                </span>
                <button
                  class="mini-btn"
                  title="Copy link to this session"
                  onClick={(e) => {
                    e.stopPropagation();
                    void copy(s.id, shareLink(s.id));
                  }}
                >
                  {copied === s.id ? '✓' : '⧉'}
                </button>
              </div>
              {isOpen && (
                <div>
                  {s.hasTranscript && (
                    <div class="tree-row" style={{ paddingLeft: '24px' }} onClick={() => onOpen(s.id, 'chat', `Chat · ${s.title}`)}>
                      <span class="tree-icon">💬</span>
                      <span class="tree-name file">Chat history</span>
                    </div>
                  )}
                  {list.map((d) => {
                    const key = `${s.id}/${d.file}`;
                    return (
                      <div
                        key={key}
                        class="tree-row"
                        style={{ paddingLeft: '24px' }}
                        onClick={() => onOpen(s.id, d.file, d.title)}
                        title={`${d.title}\n${d.file} · ${relTime(d.mtime)}`}
                      >
                        <span class="tree-icon">{TYPE_ICON[d.type] || '·'}</span>
                        <span class="artifact-title">
                          <span class="tree-name file">{d.title}</span>
                          {d.title !== d.file && <small class="muted">{d.file}</small>}
                        </span>
                        <button
                          class="mini-btn"
                          title="Copy shareable link"
                          onClick={(e) => {
                            e.stopPropagation();
                            void copy(key, shareLink(s.id, d.file));
                          }}
                        >
                          {copied === key ? '✓' : '⧉'}
                        </button>
                      </div>
                    );
                  })}
                  {list.length === 0 && !s.hasTranscript && (
                    <div class="muted pad">Nothing published yet.</div>
                  )}
                </div>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}
