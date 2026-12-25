# xo

`xo` is an offline-first knowledge workspace backed by Automerge. Native and
browser clients keep durable local replicas, accept edits without connectivity,
and synchronize through one self-hosted `xo-syncd` workspace. Concurrent
revisions and conflicts are retained instead of being overwritten.

- **`xo`** — terminal UI, local Markdown projection, import/export, and plugin
  manager.
- **`xo-syncd`** — authoritative synchronization server, OAuth-protected item
  API, webhook receiver, and host for the embedded PWA.
- **`xo-pwa`** — installable browser client served by `xo-syncd`.
- **`xo-lsp`** — diagnostics and completion for projected Markdown.

## Quick start

### 1. Install xo

Download and run the release installer:

```console
curl -fsSL https://raw.githubusercontent.com/gnur/exokephalos/main/install.sh -o install.sh
bash install.sh
```

It installs binaries in `~/.local/bin` and can create a systemd user service for
`xo-syncd`. When bootstrapping older releases, existing server configuration can
be preserved in place or replaced with timestamped configuration/state backups.

After installing a release with self-update support, use `xo update` to upgrade
in place, migrate local configuration, and restart previously running managed
services. Preview with `xo update --dry-run` or check availability with
`xo update --check`. Release verification requires GitHub CLI (`gh`) with
attestation support. Repeat installer runs delegate to this updater.
See [updating and recovery](docs/updating.md) for custom config paths, platform
support, manual migration blockers, and recovery instructions. On Windows,
`xo update` directs you to the documented manual release setup; it does not
replace Windows executables.

### 2. Configure Pocket ID

Create an API resource in Pocket ID for your public xo origin, for example
`https://notes.example.com`, with these permissions:

- `xo:read`
- `xo:write`
- `xo:sync`

Create a **public** OIDC client that allows authorization code with PKCE and
refresh tokens. Grant it all three API permissions and register these exact
callback URLs:

```text
https://notes.example.com/
http://127.0.0.1:9465/callback
```

The HTTPS URL is used by the PWA. The fixed loopback URL is used when `xo` opens
the browser for native login.

### 3. Set up the synchronization server

Select the `xo-syncd` option in the installer and enter the Pocket ID values, or
create `~/.config/xo-syncd/config.scm` yourself:

```scheme
(xo-syncd-config
  (schema 1)
  (state-dir "~/.local/share/xo-syncd")
  (bind "127.0.0.1:9464")
  (oidc-issuer "https://id.example.com")
  (oidc-audience "https://notes.example.com")
  (oidc-client-id "YOUR_PUBLIC_CLIENT_ID"))
```

Generate the same template with:

```console
mkdir -p ~/.config/xo-syncd
xo-syncd config-init > ~/.config/xo-syncd/config.scm
systemctl --user enable --now xo-syncd
curl -fsS http://127.0.0.1:9464/healthz
```

Put an HTTPS reverse proxy in front of `127.0.0.1:9464`. It must preserve
`Authorization`, `Sec-WebSocket-Protocol`, and normal WebSocket upgrade headers.
`xo-syncd` validates OAuth tokens but deliberately leaves TLS termination to the
proxy.

### 4. Connect the native client

Create `~/.config/xo/config.scm`:

```scheme
(xo-config
  (schema 5)
  (state-dir "~/.local/share/xo")
  (client-id #f)
  (server "https://notes.example.com")
  (projection "~/notes"))
```

Then run:

```console
xo
```

The first login opens Pocket ID in your browser. Native OAuth credentials are
stored in `~/.config/xo/auth.json` with mode `0600`. Open
`https://notes.example.com/` for the PWA and install it from the browser if
wanted.

### 5. Configure two item types

Workspace behavior is replicated to every client. In the TUI, open the `:`
action picker and run `edit_workspace_config`. This minimal configuration
manages notes and books as separate views:

```scheme
(workspace-config
  (schema 1)
  (default-view "notes")
  (query-limit 500)
  (views
    (view
      (id "notes")
      (name "Notes")
      (key "n")
      (show-tags #t)
      (title-field "title")
      (subtitle-field #f)
      (sort-field "created")
      (descending #t)
      (preview #f)
      (predicate (field-equals "type" "note"))
      (subviews))
    (view
      (id "books")
      (name "Books")
      (key "b")
      (show-tags #t)
      (title-field "title")
      (subtitle-field "author")
      (sort-field "created")
      (descending #t)
      (preview #f)
      (predicate (field-equals "type" "book"))
      (subviews)))
  (actions)
  (templates)
  (capability-grants))
```

See [`example-config.scm`](example-config.scm) for subviews, compound predicates,
sorting, and actions that move books through a reading workflow.

See [`docs/recipe-grid.md`](docs/recipe-grid.md) for structured recipe tables
that render in the web preview.

## Using xo

### Indexed pages

Items with boolean frontmatter `index: true` are always listed before ordinary
items. Within the indexed and ordinary groups, xo still uses the active
view/subview sort field and direction. This makes a `type: stats, index: true`
item a useful default page for a view.

### Offline synchronization and storage

A write is acknowledged only after the local replica is durable. Clients
reconnect to `/api/sync` with bounded backoff and exchange Automerge sync
messages. `xo-syncd` persists accepted changes before notifying other clients.
HLC ordering selects a visible revision while concurrent heads remain available
in conflict history.

The Markdown directory is a projection, not the synchronization transport or a
complete backup. Back up both server state (`~/.local/share/xo-syncd`) and each
native client's state (`~/.local/share/xo`) with the corresponding process
stopped. Do not run two native processes against one client state directory.

### Image uploads

In the web Markdown editor, choose **Upload image**, select a PNG, JPEG, GIF, or
WebP, then save the note. Uploads require connectivity and insert a portable
`![image](assets/CONTENT_HASH.png)` reference. Files are limited to 10 MiB,
8192 pixels per side, and 16 million pixels; metadata is removed and animation
becomes a static PNG. Uploaded assets synchronize to native projections.

API clients can `POST` raw bytes to `/api/assets` with `xo:write`, then use
the returned `markdown` in a note. `GET`/`HEAD /api/assets/ID.png` requires
`xo:read`; links are not public. Browser previews fetch assets privately with
bearer headers and do not cache images for offline viewing. All authorized
workspace readers can read assets; there is no per-note or per-user ACL.
See `/llm.txt` for curl examples, limits, and error responses. Configure proxy
rate limits and storage quotas for trusted writers. Cancelling an edit leaves
its uploaded assets stored; asset deletion is not currently exposed.

### TUI navigation and actions

Press `:` to open the action picker, type to filter, use Up/Down to select, and
press Enter to run the highlighted action. Useful defaults include:

- `g` — choose a view (in Preview, `gg` is the top-of-preview motion).
- Tab / Shift-Tab — cycle subviews.
- `h` / `l` or Left / Right — move between Tags, Notes, and Preview.
- In the focused Preview pane, `j` / `k` and Up / Down scroll; `gg` and `G`
  jump to the beginning and end, and Ctrl-U / Ctrl-D scroll by half a page.
- Standalone local Markdown image links under the projection render with the
  Kitty graphics protocol in detected Kitty-compatible terminals. Remote image
  URLs remain Markdown text; image files are never fetched over the network.
- `/` — search titles.
- `c`, `e`, `d`, `u` — create, edit, delete, and restore.
- `p` — show connected clients.
- `q` — quit.

The keymap is created at `~/.config/xo/keys.scm` and hot-reloaded. Generate it
explicitly with `xo keymap-init`. Bind keys to named actions with forms such as:

```scheme
(keys
  (bind "j" cursor_down)
  (bind "k" cursor_up)
  (bind "tab" focus_subview_next)
  (bind "backtab" focus_subview_previous)
  (bind "b" (goto_view "books/all"))
  (bind ":" action_picker)
  (bind "q" quit))
```

### Workspace behavior

Views and subviews filter items with `always`, `field-equals`, `has-tag`, `not`,
`all`, and `any` predicates. They can choose title, subtitle, and sort fields.
Actions can `add-tag`, `remove-tag`, `set-field`, and `append-body`.
`(set-field "started" (now))` uses a host-supplied RFC 3339 timestamp.

Any action that changes an item needs an explicit capability grant:

```scheme
(actions
  (action
    (id "mark-done")
    (description "Mark item as done")
    (predicate (has-tag "todo"))
    (effects (add-tag "done"))))
(capability-grants
  (grant
    (action "mark-done")
    (capabilities mutate-note)))
```

Workspace configuration and optional `modules/**/*.scm` are replicated. Local
executable plugins are not replicated.

### Import and export

Import a copy of an existing Markdown tree, never the active projection itself:

```console
xo import ~/incoming-notes
xo import ~/incoming-books --type book
```

`xo` validates all files before committing any item, leaves the source
untouched, assigns missing IDs and required frontmatter, and reports collisions.

Export current winning revisions to a new or empty directory:

```console
xo export ~/xo-export
xo export ~/books-export --type book
```

Output is grouped by item type, year, and month. Export is the portable handoff
format for legacy workspaces.

Fetch an item directly from the configured server as YAML (the same shape as
`GET /api/items/{id}`), for use with tools such as `yq`:

```console
xo get ITEM_ID | yq .frontmatter
```

### Editor integration

Launch `xo-lsp` as a stdio language server for the projection. It reports
frontmatter and ID problems and completes `[[note-links]]` and tags. Use
`xo-lsp --workspace ~/notes` when an editor does not provide a workspace folder.

## Installing and managing plugins

Executable Steel plugins are local to each native client and stored as direct
`.scm` files in:

```text
~/.config/xo/plugins/
```

Manage them without manually copying files:

```console
xo plugin list
xo plugin install example ./example.scm
xo plugin update example ./new-example.scm
xo plugin remove example
```

Use `-` to install from standard input. For example, install the included
Hardcover integration directly from this repository:

```console
curl -fsSL https://raw.githubusercontent.com/gnur/exokephalos/main/plugins/hardcover.scm \
  | xo plugin install hardcover -
export HARDCOVER_TOKEN='your-token'
xo
```

The plugin contributes `hardcover-search` to the main action list. Run it from
`:` and enter a title or author. Put `HARDCOVER_TOKEN` in the environment used
to launch `xo`; the token is read only because the plugin declares the
`read-secret` capability.

Install validates the manifest and refuses to replace an existing plugin;
`update` validates before atomically replacing it. All valid `.scm` files in the
directory are auto-discovered at startup and register their declared actions.
Plugins are not copied to `xo-syncd` or synchronized, so install them separately
on every native client that should provide those actions.

The bundled [`plugins/manage-tags.scm`](plugins/manage-tags.scm) is another
example. Install it, select notes with the `toggle_selection` action, then run
`manage-tags` to apply tags through xo's native multi-item picker.

## Plugin maker guide

### Steel environment

Each manifest and action executes in a size- and time-bounded Steel
`Engine::new_sandboxed()` VM. Plugin code can use Steel's ordinary language
features—functions, lexical bindings, control flow, lists, vectors, hash maps,
strings, numbers, and JSON conversion with `string->jsexpr` and
`value->jsexpr-string`.

There is no ambient filesystem, environment, process, socket, terminal, or clock
access. Network, secrets, item reads, and mutations are available only through
xo host functions and declared capabilities. xo owns prompts, result selection,
persistence, IDs, immutable revisions, and TUI rendering.

### Plugin contract

A plugin defines `xo-plugin-manifest`, which returns a JSON string:

```scheme
(define (xo-plugin-manifest)
  "{\"schema\":1,\"actions\":[{\"id\":\"example-search\",\"description\":\"Search an example service\",\"prompt\":\"Search terms\",\"entrypoint\":\"xo-plugin-run\",\"capabilities\":[\"network\",\"create-note\"]}]}")
```

Each action may declare:

- `id` — unique action name.
- `description` — text shown in action lists.
- `prompt` — native input prompt.
- `entrypoint` — Steel function name; defaults to `xo-plugin-run`.
- `predicate` — optional item predicate.
- `effects` — optional declarative workspace effects.
- `capabilities` — requested host capabilities.
- `interaction` — `prompt` (default) or `tag-picker`.

A prompt entrypoint receives the user's input string and returns a JSON string
with `choices` and optional `operations`:

```scheme
(define (xo-plugin-run input)
  (value->jsexpr-string
    (hash "choices"
      (list
        (hash "label" input
              "note" (hash "frontmatter" (hash "type" "note"
                                                "title" input)
                           "body" "Created by a plugin"))))))
```

Each choice has a display `label` and a note containing `frontmatter` and `body`.
The selected choice is committed as a normal replicated item.

### xo host functions

Host functions exchange JSON strings so the boundary remains explicit:

```text
(xo-selected-item-ids)             JSON array of selected item IDs
(xo-note-content id)               JSON object with frontmatter and body
(xo-all-tags)                      JSON array of known tags
(xo-secret name)                   value of an A-Z/0-9/_ environment variable
(xo-http-get url headers)          bounded HTTPS GET
(xo-http-post-json url headers body)
(xo-update-items operations)       queue update-item operations
(xo-create-item operation)         queue one create-item operation
```

Each host call checks the capabilities declared for the running action; access
that was not declared is denied:

| Capability | Host access |
| --- | --- |
| `read-secret` | `xo-secret` |
| `network` | `xo-http-get`, `xo-http-post-json` |
| `mutate-note` | `xo-update-items` and declarative mutation effects |
| `create-note` | `xo-create-item` and returned note choices |

HTTP access is HTTPS-only, proxy-free, DNS-pinned to validated public addresses,
redirect-free, time-bounded, header-restricted, and limited to 2 MiB. Plugins
cannot bypass these controls with Steel APIs.

Install a plugin under a temporary name while developing, restart `xo`, and run
its action from `:`:

```console
xo plugin install my-plugin ./my-plugin.scm
xo plugin update my-plugin ./my-plugin.scm
```

Manifest errors are reported by the management command before installation.
Runtime errors are shown in the TUI without granting the plugin additional host
access.

### Read-only Steel Markdown blocks

Any item body may contain a fenced `steel` block. xo evaluates it only for the
preview; it is never saved back into the item. The block must return a Markdown
string, which replaces the fence in both the TUI and PWA preview:

````markdown
```steel
(let ([books (string->jsexpr (xo-query "{\\\"type\\\":\\\"book\\\"}"))])
  (string-append "## Reading stats\\nBooks: " (number->string (length books))))
```
````

Only the fenced block is replaced; surrounding body Markdown is retained. An
evaluation failure replaces that block with
`> Steel block error: <message>`.

Two xo host functions are available:

- `(current-note-id)` returns the ID of the note whose preview is being rendered.
- `(xo-query filter-json)` takes a JSON object and returns a JSON array of
  matching `{id, frontmatter, body}` objects. Use `{}` for all non-deleted items.

The query filter is conjunction-based, top-level, exact equality against
frontmatter fields. It has no nested paths, partial matching, or comparison
operators such as `<` and `>`. Perform nested extraction, comparisons, filtering,
and aggregation in Steel. A portable self-query is:

```scheme
(define self
  (car (string->jsexpr
    (xo-query
      (value->jsexpr-string (hash 'id (current-note-id)))))))
```

`string->jsexpr` converts JSON objects to Steel hash tables and JSON arrays to
Scheme lists. JSON object keys become symbols, so use `(hash-ref item 'id)` and
`(hash-ref item 'frontmatter)`, not string keys. Inspect these values with
`hash?`, `hash-contains?`, and `list?`, and process arrays with `car`, `cdr`,
`map`, `filter`, and `length`.

The normal sandboxed Steel core is present. Commonly useful functions include
arithmetic and comparisons, `quotient`, `modulo`, `substring`, `string-append`,
`string-length`, `number->string`, `string->number`, `inexact->exact`, `map`, and
`filter`. Racket-specific libraries, filesystem module loading, project crates,
and undeclared xo host functions are not available; keep blocks self-contained.

There is deliberately no clock. For time-based output, derive a reference from
the current note's `created` frontmatter or the newest queried item. Compare
normalized date strings (for example, a fixed-offset `YYYY-MM-DD` prefix), or
store a numeric/sortable date field in frontmatter; Steel cannot determine the
actual current time.

Each block runs in a fresh sandbox and cannot mutate notes or access the
filesystem, environment, network, processes, terminal, or clock. Block source
is limited to 64 KiB and its Markdown result to 256 KiB.

## Server API and operation

Public routes:

- `GET /healthz` — returns `ok`.
- `GET /.well-known/xo-configuration` — non-secret OIDC client settings.
- `GET /llm.txt` — URL-aware project, Steel, CLI, and API documentation for LLMs.
- `POST /api/webhook/{source}` — creates a webhook item; protect it with proxy
  rate and body limits when exposed publicly.
- Other `GET` routes — embedded PWA with SPA fallback.

In **Settings → API keys**, an authenticated user can create, list, and revoke
personal scoped API keys. The secret is displayed once and only its SHA-256 hash
is stored in the server state directory. API keys use the normal `Bearer` header
and can grant `xo:read`, `xo:write`, and/or `xo:sync`; they cannot manage API
keys themselves.

Authenticated management routes are `GET` and `POST /api/api-keys` plus
`DELETE /api/api-keys/{id}`. They require an OAuth access token, not an API key.


Authenticated routes:

- `GET /api/sync` — WebSocket sync; requires `xo:read`, `xo:write`, and `xo:sync`.
- `GET /api/items/{id}` — read an item.
- `POST /api/items` — safely capture a public URL.
- `POST /api/item/{type}` — create an item from plain text or JSON.
- `PATCH /api/items/{id}` — create an updated revision.
- `DELETE /api/items/{id}` — create a deleted revision.

`POST /api/item/{type}` requires `xo:write`. It accepts a UTF-8 body with
`Content-Type: text/plain`, or an `application/json` object containing a required
string `body` and optional `frontmatter` object. The server generates and
overrides `id` and `created`, supplies default `title` and `tags` when needed,
and returns `201 Created` with the complete item. The URL `{type}` always
overrides a conflicting `frontmatter.type`.

Create a plain Markdown item:

```console
curl -X POST https://notes.example.com/api/item/note \
  -H 'Authorization: Bearer …' \
  -H 'Content-Type: text/plain; charset=utf-8' \
  --data-binary 'A plain Markdown note.'
```

Create a structured item (this creates a `task`, not a `note`):

```console
curl -X POST https://notes.example.com/api/item/task \
  -H 'Authorization: Bearer …' \
  -H 'Content-Type: application/json' \
  --data '{"frontmatter":{"title":"Ship release","type":"note","tags":["todo"]},"body":"Run the release checklist."}'
```

Types must be 1–64 ASCII letters, digits, dots, underscores, or hyphens. Invalid
types or JSON return `400`, unsupported media types return `415`, and bodies over
1 MiB return `413`.

`GET /api/items/{id}` represents an item as `{ "frontmatter": {}, "body": [] }`.
The `body` array contains plaintext segments joined with implicit newlines.
`PATCH /api/items/{id}` continues to accept the existing JSON object form, and
also accepts RFC 6902 with `Content-Type: application/json-patch+json`. For
example, append and prepend without managing newline characters:

```console
curl -X PATCH https://notes.example.com/api/items/ITEM_ID \
  -H 'Authorization: Bearer …' \
  -H 'Content-Type: application/json-patch+json' \
  --data '[
    {"op":"add","path":"/body/0","value":"Prepended paragraph"},
    {"op":"add","path":"/body/-","value":"Appended paragraph"}
  ]'
```

Send access tokens as `Authorization: Bearer …`. Reads require `xo:read` and
writes require `xo:write`. JSON bodies are limited to 1 MiB. URL capture checks
DNS and every redirect and rejects private or special addresses.

To run the combined daemon, API, and PWA container:

```console
docker run --rm -p 9464:9464 -v xo-data:/data \
  ghcr.io/gnur/xo-syncd:latest \
  --state-dir /data --bind 0.0.0.0:9464 \
  --oidc-issuer https://id.example.com \
  --oidc-audience https://notes.example.com \
  --oidc-client-id YOUR_PUBLIC_CLIENT_ID
```

## Building from source

Rust 1.89 or newer is required:

```console
cargo build --release -p xo -p xo-lsp -p xo-syncd
```

To build the embedded PWA locally:

```console
cargo install wasm-pack --version 0.13.1 --locked
cd web
npm ci
npm run build:wasm
npm run build
cd ..
XO_PWA_DIR="$PWD/web/dist" cargo build --release -p xo-syncd
```

Without `XO_PWA_DIR`, development daemon builds contain a diagnostic fallback
page. Release binaries and published containers embed the tested production
PWA.

## Current limitations

- One `xo-syncd` process hosts one workspace.
- TLS termination requires an HTTPS reverse proxy.
- The public webhook route does not authenticate senders.
- Local mutable native state is single-process locked.
