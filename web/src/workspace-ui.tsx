import React, { useEffect, useMemo, useState } from 'react';
import { MarkdownPreview, uploadImage } from './assets';
import {
  ArrowLeft,
  Check,
  CircleAlert,
  Cloud,
  CloudOff,
  Database,
  KeyRound,
  Menu,
  Plus,
  Radio,
  RefreshCw,
  Search,
  Settings,
  Tags,
  Trash2,
  X,
} from 'lucide-react';
import './legacy.css';
import type {
  DocumentEntry,
  FrontmatterValue,
  NoteMutationInput,
  NoteQueryInput,
  RuntimeReport,
  WorkspaceNote,
} from './protocol';

type Pane = 'items' | 'tags' | 'detail' | 'settings';

export function WorkspaceExperience({
  report,
  accessToken,
  busy,
  error,
  activeView,
  activeSubview,
  search,
  updateAvailable,
  onView,
  onSubview,
  onSearch,
  onQuery,
  onMutate,
  onRefresh,
  onUpdate,
  onWipe,
}: {
  report: RuntimeReport;
  accessToken: string;
  busy: boolean;
  error: string;
  activeView: string;
  activeSubview?: string;
  search: string;
  updateAvailable: boolean;
  onView: (view: string) => void;
  onSubview: (subview?: string) => void;
  onSearch: (search: string) => void;
  onQuery: (input: NoteQueryInput) => Promise<WorkspaceNote[]>;
  onMutate: (input: NoteMutationInput) => Promise<RuntimeReport | undefined>;
  onRefresh: () => void;
  onUpdate: () => void;
  onWipe: () => void;
}) {
  const initialPath = useMemo(() => window.location.pathname.split('/').filter(Boolean), []);
  const initialParameters = useMemo(() => new URLSearchParams(window.location.search), []);
  const [pane, setPane] = useState<Pane>(initialPath[0] === 'views' && initialPath[2] ? 'detail' : 'items');
  const [menuOpen, setMenuOpen] = useState(false);
  const [notes, setNotes] = useState<WorkspaceNote[]>([]);
  const [unfilteredNotes, setUnfilteredNotes] = useState<WorkspaceNote[]>([]);
  const [selectedId, setSelectedId] = useState<string | undefined>(initialPath[0] === 'views' && initialPath[2] ? decodeURIComponent(initialPath[2]) : undefined);
  const [selectedTags, setSelectedTags] = useState<string[]>(() => (initialParameters.get('tags') || '').split(',').map((tag) => tag.trim()).filter(Boolean));
  const [editing, setEditing] = useState(false);
  const [editingId, setEditingId] = useState<string>();
  const [draft, setDraft] = useState('');
  const [createTitle, setCreateTitle] = useState('');
  const [queryError, setQueryError] = useState('');
  const [queryLoading, setQueryLoading] = useState(false);
  const [saving, setSaving] = useState(false);

  const workspace = report.workspace;
  const entriesFingerprint = useMemo(
    () => report.entries.map((entry) => `${entry.keyBase64}:${entry.contentHash}:${entry.pending ? 'p' : ''}`).join('|'),
    [report.entries],
  );
  const view = workspace?.behavior.views.find((candidate) => candidate.id === activeView);
  const selected = notes.find((note) => note.id === selectedId);

  useEffect(() => {
    const routeKeepsDetail = initialPath[0] === 'views'
      && initialPath[2]
      && decodeURIComponent(initialPath[1] || '') === activeView;
    if (!routeKeepsDetail) setPane('items');
  }, [activeView, activeSubview, initialPath]);

  useEffect(() => {
    const onPopState = () => {
      const parts = window.location.pathname.split('/').filter(Boolean);
      const parameters = new URLSearchParams(window.location.search);
      const nextView = parts[0] === 'views' && parts[1] ? decodeURIComponent(parts[1]) : activeView;
      onView(nextView);
      onSubview(parameters.get('subview') || undefined);
      onSearch(parameters.get('q') || '');
      setSelectedTags((parameters.get('tags') || '').split(',').map((tag) => tag.trim()).filter(Boolean));
      if (parts[0] === 'views' && parts[2]) {
        setSelectedId(decodeURIComponent(parts[2]));
        setPane('detail');
      } else {
        setPane('items');
      }
    };
    window.addEventListener('popstate', onPopState);
    return () => window.removeEventListener('popstate', onPopState);
  }, [activeView, onSearch, onSubview, onView]);

  useEffect(() => {
    if (!activeView || pane === 'settings' || editing) return;
    const path = pane === 'detail' && selectedId
      ? `/views/${encodeURIComponent(activeView)}/${encodeURIComponent(selectedId)}`
      : `/views/${encodeURIComponent(activeView)}`;
    const parameters = new URLSearchParams();
    if (activeSubview) parameters.set('subview', activeSubview);
    if (search.trim()) parameters.set('q', search.trim());
    if (selectedTags.length) parameters.set('tags', selectedTags.join(','));
    const route = parameters.size ? `${path}?${parameters}` : path;
    if (`${window.location.pathname}${window.location.search}` !== route) {
      window.history.replaceState(null, '', route);
    }
  }, [activeSubview, activeView, editing, pane, search, selectedId, selectedTags]);

  useEffect(() => {
    if (!activeView) return;
    let active = true;
    // Never leave the previous view's rows visible while its replacement is loading.
    setNotes([]);
    setUnfilteredNotes([]);
    setQueryLoading(true);
    const base: NoteQueryInput = search.trim()
      ? { view: 'all', search, tags: [] }
      : { view: activeView, subview: activeSubview, search, tags: [] };
    const queries = selectedTags.length
      ? Promise.all([onQuery({ ...base, tags: selectedTags }), onQuery(base)])
      : onQuery(base).then((next) => [next, next] as const);
    void queries.then(([next, unfiltered]) => {
        if (!active) return;
        setQueryError('');
        setQueryLoading(false);
        setNotes(next);
        setUnfilteredNotes(unfiltered);
        setSelectedId((current) => next.some((note) => note.id === current) ? current : next[0]?.id);
      })
      .catch((cause: unknown) => {
        if (active) {
          setQueryLoading(false);
          setQueryError(errorMessage(cause));
        }
      });
    return () => { active = false; };
  }, [activeView, activeSubview, search, selectedTags, entriesFingerprint, onQuery]);

  const tagCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const note of unfilteredNotes) {
      for (const tag of noteTags(note)) counts.set(tag, (counts.get(tag) ?? 0) + 1);
    }
    for (const tag of selectedTags) if (!counts.has(tag)) counts.set(tag, 0);
    return [...counts.entries()].sort((left, right) => right[1] - left[1] || left[0].localeCompare(right[0]));
  }, [selectedTags, unfilteredNotes]);

  function selectNote(note: WorkspaceNote) {
    setSelectedId(note.id);
    setPane('detail');
    window.history.pushState(null, '', `/views/${encodeURIComponent(activeView)}/${encodeURIComponent(note.id)}`);
  }

  function startCreate() {
    setEditingId(undefined);
    setCreateTitle('');
    setDraft('---\ntitle: \ntype: \ntags: []\n---\n');
    setEditing(true);
  }

  function startEdit(note: WorkspaceNote) {
    setEditingId(note.id);
    setCreateTitle(noteTitle(note, view?.title_field));
    setDraft(note.markdown);
    setEditing(true);
  }

  async function saveDraft() {
    const input = {
      operation: 'save' as const,
      noteId: editingId,
      title: createTitle,
      markdown: draft,
    };
    setEditing(false);
    setPane('items');
    setSaving(true);
    const saved = await onMutate(input);
    if (saved) setSelectedId(saved.mutatedNoteId);
    setSaving(false);
  }

  async function remove(note: WorkspaceNote) {
    if (!window.confirm(`Delete “${noteTitle(note, view?.title_field)}”?`)) return;
    const saved = await onMutate({ operation: 'delete', noteId: note.id });
    if (saved) setPane('items');
  }

  function chooseView(id: string, subview?: string) {
    onView(id);
    onSubview(subview);
    setSelectedTags([]);
    setMenuOpen(false);
    setPane('items');
    const path = `/views/${encodeURIComponent(id)}`;
    window.history.pushState(null, '', subview ? `${path}?subview=${encodeURIComponent(subview)}` : path);
  }

  const statusMessage = error || report.syncError || queryError
    || (report.status.connection !== 'connected' ? 'Working from the durable local replica while the server reconnects.' : '');
  const screenTitle = pane === 'settings'
    ? 'Settings'
    : pane === 'tags'
      ? 'Tags'
      : pane === 'detail'
        ? noteTitle(selected, view?.title_field)
        : view?.name || 'Items';

  return (
    <div className="legacy-shell">
      <header className="legacy-topbar">
        <div>
          <p className="legacy-eyebrow">exokephalos · {report.runtime.version}</p>
          <h1>{screenTitle}</h1>
        </div>
        <img className={queryLoading || busy ? 'brand-logo loading' : 'brand-logo'} src="/logo.svg" alt="" aria-hidden="true" />
      </header>

      {saving || report.pendingWrites ? (
        <div className="sync-warning" role="status"><RefreshCw className={saving ? 'spin' : ''} /> <span>{saving ? 'Saving locally…' : `${report.pendingWrites} saved change${report.pendingWrites === 1 ? '' : 's'} waiting to sync`}</span></div>
      ) : !navigator.onLine || statusMessage ? (
        <div className="sync-warning" role="status"><CloudOff /> <span>{statusMessage || 'sync offline'}</span></div>
      ) : null}
      {updateAvailable ? (
        <div className="update-banner" role="status">
          <span>A newer xo release is available.</span>
          <button onClick={onUpdate}><RefreshCw /> Update</button>
        </div>
      ) : null}

      <main className="legacy-content">
        {editing ? (
          <EditorPane
            accessToken={accessToken}
            editingId={editingId}
            title={createTitle}
            draft={draft}
            busy={busy}
            error={error}
            onTitle={setCreateTitle}
            onDraft={setDraft}
            onCancel={() => setEditing(false)}
            onSave={() => void saveDraft()}
          />
        ) : pane === 'tags' ? (
          <TagsPane
            tags={tagCounts}
            selected={selectedTags}
            onToggle={(tag) => setSelectedTags((current) => current.includes(tag)
              ? current.filter((value) => value !== tag)
              : [...current, tag])}
            onClear={() => setSelectedTags([])}
            onDone={() => setPane('items')}
          />
        ) : pane === 'detail' ? (
          <DetailPane
            accessToken={accessToken}
            note={selected}
            titleField={view?.title_field}
            onBack={() => setPane('items')}
            onEdit={() => selected && startEdit(selected)}
            onDelete={() => selected && void remove(selected)}
          />
        ) : pane === 'settings' ? (
          <SettingsPane
            report={report}
            accessToken={accessToken}
            busy={busy}
            onRefresh={onRefresh}
            onRestore={(noteId) => void onMutate({ operation: 'restore', noteId })}
            onWipe={onWipe}
          />
        ) : (
          <ItemsPane
            notes={notes}
            viewName={view?.name || 'Notes'}
            subviewName={activeSubview
              ? view?.subviews.find((subview) => subview.id === activeSubview)?.name || activeSubview
              : undefined}
            showTags={Boolean(view?.show_tags)}
            sortField={(activeSubview ? view?.subviews.find((subview) => subview.id === activeSubview)?.sort_field : undefined) || view?.sort_field || 'created'}
            loading={queryLoading}
            selectedTagCount={selectedTags.length}
            deleted={workspace?.deleted ?? []}
            onTags={() => setPane('tags')}
            onSelect={selectNote}
            onRestore={(noteId) => void onMutate({ operation: 'restore', noteId })}
          />
        )}
      </main>

      {menuOpen ? (
        <div className="menu-panel">
          <nav aria-label="Workspace" className="menu-section">
            {workspace?.behavior.views.map((candidate) => (
              <React.Fragment key={candidate.id}>
                <button className={activeView === candidate.id && !activeSubview ? 'menu-item active' : 'menu-item'} onClick={() => chooseView(candidate.id)}>
                  {candidate.name || candidate.id}
                </button>
                {candidate.subviews.map((subview) => (
                  <button key={`${candidate.id}/${subview.id}`} className={activeView === candidate.id && activeSubview === subview.id ? 'menu-item active subview' : 'menu-item subview'} onClick={() => chooseView(candidate.id, subview.id)}>
                    {subview.name || subview.id}
                  </button>
                ))}
              </React.Fragment>
            ))}
          </nav>
          <div className="menu-actions">
            <button className="button" disabled={busy} onClick={onRefresh}><Radio /> Sync now</button>
            <button className="button" onClick={() => { setPane('settings'); setMenuOpen(false); }}><Settings /> Settings</button>
          </div>
        </div>
      ) : null}

      <div className="bottom-search" role="search">
        <button className="icon-button menu-trigger" onClick={() => setMenuOpen((open) => !open)} aria-label={menuOpen ? 'Close navigation' : 'Open navigation'}>
          {menuOpen ? <X /> : <Menu />}
        </button>
        <Search />
        <input value={search} onChange={(event) => { onSearch(event.target.value); setPane('items'); }} placeholder="Search" aria-label="Search notes" />
        <button className="new-button" disabled={busy} onClick={startCreate} aria-label="New note"><Plus /></button>
      </div>
      <footer className="app-footer">xo {report.runtime.version}</footer>
    </div>
  );
}

function ItemsPane({ notes, viewName, subviewName, showTags, sortField, loading, selectedTagCount, deleted, onTags, onSelect, onRestore }: {
  notes: WorkspaceNote[];
  viewName: string;
  subviewName?: string;
  showTags: boolean;
  sortField: string;
  loading: boolean;
  selectedTagCount: number;
  deleted: WorkspaceNote[];
  onTags: () => void;
  onSelect: (note: WorkspaceNote) => void;
  onRestore: (noteId: string) => void;
}) {
  const groups = groupNotesByYear(notes, sortField);
  return (
    <section className="pane-shell">
      <div className="items-header notes-toolbar">
        <div><p className="legacy-eyebrow">Workspace</p><h1>{viewName}</h1><p>{notes.length} item{notes.length === 1 ? '' : 's'}{subviewName ? ` · ${subviewName}` : ''}</p></div>
        {showTags ? <button className="button" onClick={onTags}><Tags /> Tags{selectedTagCount ? ` (${selectedTagCount})` : ''}</button> : null}
      </div>
      <div className="list-pane">
        <div className="item-list note-list" aria-label="Notes">
          {groups.map(([year, groupedNotes], groupIndex) => (
            <React.Fragment key={`${year}-${groupIndex}`}>
              <h2 className="year-heading">{year}</h2>
              {groupedNotes.map((note) => (
                <button key={note.id} className="item-row note-list-item" onClick={() => onSelect(note)}>
                  <strong>{noteTitle(note)}</strong>
                  <span>{noteField(note, 'type') || note.path} · {noteDate(note)}</span>
                  <span className="row-tags">{note.conflict ? <i>conflict</i> : null}{noteTags(note).map((tag) => <i key={tag}>{tag}</i>)}</span>
                </button>
              ))}
            </React.Fragment>
          ))}
          {loading ? <div className="empty-state loading-state"><RefreshCw className="spin" /> Loading items…</div> : !notes.length ? <div className="empty-state">No matching items.</div> : null}
        </div>
        {deleted.length ? (
          <details className="deleted-panel"><summary>Deleted notes ({deleted.length})</summary>{deleted.map((note) => <div key={note.id}><span><strong>{noteTitle(note)}</strong><small>{note.id}</small></span><button className="button" onClick={() => onRestore(note.id)}>Restore</button></div>)}</details>
        ) : null}
      </div>
    </section>
  );
}

function TagsPane({ tags, selected, onToggle, onClear, onDone }: {
  tags: [string, number][];
  selected: string[];
  onToggle: (tag: string) => void;
  onClear: () => void;
  onDone: () => void;
}) {
  return <section className="tags-pane"><div className="tag-list">{tags.map(([tag, count]) => <button key={tag} className={selected.includes(tag) ? 'tag-row active' : 'tag-row'} onClick={() => onToggle(tag)}><span>{tag}</span><strong>{count}</strong></button>)}{!tags.length ? <div className="empty-state">No tags in this result set.</div> : null}</div><div className="tag-actions"><button className="button" disabled={!selected.length} onClick={onClear}>Clear</button><button className="button primary" onClick={onDone}>View results</button></div></section>;
}

function DetailPane({ note, titleField, accessToken, onBack, onEdit, onDelete }: {
  accessToken: string;
  note?: WorkspaceNote;
  titleField?: string;
  onBack: () => void;
  onEdit: () => void;
  onDelete: () => void;
}) {
  if (!note) return <div className="empty-state">No item selected.</div>;
  return (
    <article className="detail-pane note-preview">
      <div className="detail-toolbar"><button className="button back-button" onClick={onBack}><ArrowLeft /> Items</button><div><button className="button" onClick={onEdit}>Edit</button><button className="icon-button danger" onClick={onDelete} aria-label="Delete"><Trash2 /></button></div></div>
      <div className="detail-heading"><div><p className="legacy-eyebrow">{note.id}</p><h2>{noteTitle(note, titleField)}</h2><p>{note.path}</p></div></div>
      {note.conflict ? <div className="conflict-callout"><CircleAlert /><span>This item has {note.conflict.concurrent_revisions.length} concurrent revision(s). Saving joins all current heads.</span></div> : null}
      <dl className="frontmatter-grid">{Object.entries(note.frontmatter).map(([key, value]) => <div key={key}><dt>{key}</dt><dd>{displayFrontmatter(value)}</dd></div>)}</dl>
      <MarkdownPreview markdown={note.renderedBody || ''} accessToken={accessToken} />
      <details className="history-panel"><summary>Revision history ({note.history.length})</summary>{note.history.slice().reverse().map((revision) => <div key={revision.id}><code>{short(revision.id)}</code><span>{localTimestamp(revision.physicalMs)} · {short(revision.author)}{revision.deleted ? ' · deleted' : ''}</span></div>)}</details>
    </article>
  );
}

function EditorPane({ editingId, title, draft, busy, error, accessToken, onTitle, onDraft, onCancel, onSave }: {
  accessToken: string;
  editingId?: string;
  title: string;
  draft: string;
  busy: boolean;
  error: string;
  onTitle: (title: string) => void;
  onDraft: (draft: string) => void;
  onCancel: () => void;
  onSave: () => void;
}) {
  const [uploading, setUploading] = useState(false);
  const [uploadError, setUploadError] = useState('');
  async function attach(file?: File) {
    if (!file) return;
    setUploading(true);
    setUploadError('');
    try {
      const markdown = await uploadImage(file, accessToken);
      onDraft(`${draft.trimEnd()}\n\n${markdown}\n`);
    } catch (cause) {
      setUploadError(errorMessage(cause));
    } finally {
      setUploading(false);
    }
  }
  return <section className="single-pane editor">
    <div className="detail-heading"><div><p className="legacy-eyebrow">{editingId ? `Edit ${editingId}` : 'Create item'}</p><h2>Markdown editor</h2></div><button className="icon-button" disabled={uploading} onClick={onCancel} aria-label="Close editor"><X /></button></div>
    {error || uploadError ? <p className="error-message" role="alert">{error || uploadError}</p> : null}
    {!editingId ? <label>Title<input autoFocus value={title} onChange={(event) => onTitle(event.target.value)} /></label> : null}
    <label>Frontmatter and Markdown<textarea className="raw-editor" disabled={uploading} value={draft} onChange={(event) => onDraft(event.target.value)} spellCheck="true" /></label>
    <label className="image-upload">{uploading ? 'Uploading image…' : 'Upload image'}<input type="file" accept="image/png,image/jpeg,image/gif,image/webp" disabled={busy || uploading} onChange={(event) => { void attach(event.target.files?.[0]); event.target.value = ''; }} /></label>
    <p className="image-upload-help">PNG, JPEG, GIF, or WebP, up to 10 MiB. Requires a connection. Images are stored privately as PNG (first frame only).</p>
    <div className="button-row"><button className="button" disabled={uploading} onClick={onCancel}>Cancel</button><button className="button primary" disabled={busy || uploading || (!editingId && !title.trim())} onClick={onSave}>{busy ? <RefreshCw className="spin" /> : <Check />} Save note</button></div>
  </section>;
}

function SettingsPane({ report, accessToken, busy, onRefresh, onRestore, onWipe }: {
  report: RuntimeReport;
  accessToken: string;
  busy: boolean;
  onRefresh: () => void;
  onRestore: (noteId: string) => void;
  onWipe: () => void;
}) {
  const [page, setPage] = useState<'general' | 'api-keys'>('general');
  return <section className="single-pane settings-pane">
    <div className="settings-tabs" role="tablist" aria-label="Settings">
      <button className={page === 'general' ? 'active' : ''} onClick={() => setPage('general')}>General</button>
      <button className={page === 'api-keys' ? 'active' : ''} onClick={() => setPage('api-keys')}><KeyRound /> API keys</button>
    </div>
    {page === 'api-keys' ? <ApiKeysPane accessToken={accessToken} /> : <>
      <div className="settings-section"><p className="legacy-eyebrow">Automerge workspace</p><h2>Synchronization</h2><div className="status-grid compact"><Status icon={<Cloud />} label="Server" value={report.status.connection} /><Status icon={<Radio />} label="Connected clients" value={String(report.status.clients.length)} /><Status icon={<Check />} label="Pending writes" value={String(report.pendingWrites)} /><Status icon={<Database />} label="Workspace" value={short(report.status.workspaceId)} /></div><button className="button" disabled={busy} onClick={onRefresh}><RefreshCw className={busy ? 'spin' : ''} /> Sync now</button></div>
      <div className="settings-section"><p className="legacy-eyebrow">Presence</p><h2>Connected clients</h2>{report.status.clients.length ? report.status.clients.map((client) => <div className="entry-row" key={client}><div><strong>{client}</strong><span>{client === report.clientId ? 'this browser' : 'connected through xo-syncd'}</span></div></div>) : <p>No clients are currently connected. Offline editing remains available.</p>}</div>
      {report.workspace?.deleted.length ? <details className="deleted-panel"><summary>Deleted notes ({report.workspace.deleted.length})</summary>{report.workspace.deleted.map((note) => <div key={note.id}><span><strong>{noteTitle(note)}</strong><small>{note.id}</small></span><button className="button" onClick={() => onRestore(note.id)}>Restore</button></div>)}</details> : null}
      {report.workspace?.diagnostics.map((diagnostic) => <p className="error-message" key={diagnostic}>{diagnostic}</p>)}
      <details className="raw-panel"><summary>Raw Automerge records ({report.entries.length})</summary><div className="entry-list">{report.entries.map((entry) => <EntryRow key={entry.keyBase64} entry={entry} />)}</div></details>
      <div className="settings-section danger-zone"><p className="legacy-eyebrow">Authentication and local data</p><h2>Sign out</h2><p>Sign out and remove the client label, OAuth credentials, durable Automerge replica, pending synchronization state, and offline application files from this browser.</p><button className="button danger-button" disabled={busy} onClick={onWipe}><Trash2 /> Sign out and wipe this browser</button></div>
    </>}
  </section>;
}

type ApiKey = { id: string; label: string; permissions: string[]; created_at: number };

function ApiKeysPane({ accessToken }: { accessToken: string }) {
  const [keys, setKeys] = useState<ApiKey[]>([]);
  const [label, setLabel] = useState('');
  const [permissions, setPermissions] = useState<string[]>(['xo:read']);
  const [created, setCreated] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const headers = { Authorization: `Bearer ${accessToken}`, 'Content-Type': 'application/json' };
  const load = async () => {
    const response = await fetch('/api/api-keys', { headers });
    if (!response.ok) throw new Error(await apiError(response));
    setKeys(await response.json() as ApiKey[]);
  };
  useEffect(() => { void load().catch((cause: unknown) => setError(errorMessage(cause))); }, []);
  const toggle = (permission: string) => setPermissions((current) => current.includes(permission)
    ? current.filter((value) => value !== permission)
    : [...current, permission]);
  const create = async () => {
    setBusy(true); setError(''); setCreated('');
    try {
      const response = await fetch('/api/api-keys', { method: 'POST', headers, body: JSON.stringify({ label, permissions }) });
      if (!response.ok) throw new Error(await apiError(response));
      const key = await response.json() as ApiKey & { token: string };
      setCreated(key.token); setLabel(''); await load();
    } catch (cause) { setError(errorMessage(cause)); } finally { setBusy(false); }
  };
  const remove = async (key: ApiKey) => {
    if (!window.confirm(`Revoke API key “${key.label}”? This cannot be undone.`)) return;
    setBusy(true); setError('');
    try {
      const response = await fetch(`/api/api-keys/${encodeURIComponent(key.id)}`, { method: 'DELETE', headers });
      if (!response.ok) throw new Error(await apiError(response));
      await load();
    } catch (cause) { setError(errorMessage(cause)); } finally { setBusy(false); }
  };
  return <div className="settings-section api-keys-pane"><p className="legacy-eyebrow">Developer access</p><h2>API keys</h2><p>Create scoped bearer tokens for scripts and integrations. A token is shown only once; store it in a password manager.</p>
    {created ? <div className="api-key-created"><strong>Copy this new API key now</strong><code>{created}</code><button className="button" onClick={() => void navigator.clipboard.writeText(created)}>Copy key</button></div> : null}
    {error ? <p className="error-message">{error}</p> : null}
    <label>Label<input value={label} onChange={(event) => setLabel(event.target.value)} maxLength={120} placeholder="Deploy integration" /></label>
    <fieldset><legend>Permissions</legend>{['xo:read', 'xo:write', 'xo:sync'].map((permission) => <label key={permission}><input type="checkbox" checked={permissions.includes(permission)} onChange={() => toggle(permission)} /> {permission}</label>)}</fieldset>
    <button className="button primary" disabled={busy || !label.trim() || !permissions.length} onClick={() => void create()}><KeyRound /> Create API key</button>
    <div className="api-key-list">{keys.map((key) => <div className="entry-row" key={key.id}><div><strong>{key.label}</strong><span>{key.permissions.join(', ')} · created {new Date(key.created_at * 1000).toLocaleDateString()}</span></div><button className="button danger-button" disabled={busy} onClick={() => void remove(key)}>Revoke</button></div>)}{!keys.length ? <p>No API keys created yet.</p> : null}</div>
  </div>;
}

async function apiError(response: Response) {
  const value = await response.json().catch(() => undefined) as { error?: string } | undefined;
  return value?.error || `Request failed (${response.status})`;
}

function Status({ icon, label, value }: { icon: React.ReactNode; label: string; value: string }) {
  return <div className="status-card"><span>{icon}</span><div><small>{label}</small><strong>{value}</strong></div></div>;
}

function EntryRow({ entry }: { entry: DocumentEntry }) {
  return <article className="entry-row"><div><strong>{entry.key}</strong><span>{entry.value ?? `${entry.contentLen} binary bytes`}</span></div><div className="entry-meta"><code>{short(entry.author)}</code><span>{entry.pending ? 'pending' : 'replicated'}</span></div></article>;
}

function groupNotesByYear(notes: WorkspaceNote[], sortField: string): Array<[string, WorkspaceNote[]]> {
  const groups: Array<[string, WorkspaceNote[]]> = [];
  for (const note of notes) {
    const value = noteField(note, sortField);
    const year = /^\d{4}/.exec(value)?.[0] ?? 'No year';
    const current = groups.at(-1);
    if (current?.[0] === year) current[1].push(note);
    else groups.push([year, [note]]);
  }
  return groups;
}

function noteField(note: WorkspaceNote, field?: string) {
  if (!field) return '';
  const value = note.frontmatter[field];
  return typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean' ? String(value) : '';
}

function noteTitle(note?: WorkspaceNote, field = 'title') {
  if (!note) return 'Items';
  return noteField(note, field) || noteField(note, 'title') || 'Untitled';
}

function noteDate(note: WorkspaceNote) {
  const value = noteField(note, 'created');
  if (!value) return 'creation date unknown';
  const parsed = new Date(value);
  return Number.isNaN(parsed.valueOf()) ? value : parsed.toLocaleDateString();
}

function noteTags(note: WorkspaceNote) {
  const tags = note.frontmatter.tags;
  if (Array.isArray(tags)) return tags.filter((tag): tag is string => typeof tag === 'string');
  if (typeof tags === 'string') return tags.split(',').map((tag) => tag.trim()).filter(Boolean);
  return [];
}

function displayFrontmatter(value: FrontmatterValue) {
  const displayed = withoutDisplayedTimezone(value);
  if (displayed === null) return 'null';
  if (typeof displayed === 'object') return JSON.stringify(displayed);
  return String(displayed);
}

function withoutDisplayedTimezone(value: FrontmatterValue): FrontmatterValue {
  if (typeof value === 'string' && /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/.test(value)) {
    const milliseconds = Date.parse(value);
    if (!Number.isNaN(milliseconds)) return localTimestamp(milliseconds);
  }
  if (Array.isArray(value)) return value.map(withoutDisplayedTimezone);
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([key, nested]) => [key, withoutDisplayedTimezone(nested)]));
  return value;
}

function localTimestamp(milliseconds: number) {
  const instant = new Date(milliseconds);
  const pad = (value: number) => String(value).padStart(2, '0');
  return `${instant.getFullYear()}-${pad(instant.getMonth() + 1)}-${pad(instant.getDate())}T${pad(instant.getHours())}:${pad(instant.getMinutes())}:${pad(instant.getSeconds())}`;
}

function short(value?: string) {
  if (!value) return 'not connected';
  return value.length > 18 ? `${value.slice(0, 9)}…${value.slice(-7)}` : value;
}

function errorMessage(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}
