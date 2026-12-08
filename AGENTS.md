# AGENTS.md - vtteams

The rules for changing vtteams and a map of the code. How each feature works, what is not yet verified and the known
limitations are in `docs/internals.md`: read the section for the feature you change, and update it in the same change.
Facts about the services are in `docs/teams-web-protocol.md`; user documentation is `README.md`, with the exact rules
and numbers in `docs/details.md`. This file describes the current state: update it when a rule or decision changes, keep
it under 32 KiB (Codex reads no more), and never add a changelog, a status list or a story of how something came about.

## What it is

A Rust + ratatui 0.30 terminal UI for Microsoft Teams chats and channels, over Microsoft Graph (device-code sign-in; the
official route) or the Teams web API (`--teams`; sign-in through the user's own Edge or Chrome; unofficial,
undocumented, presented as Microsoft's web client, at the user's own risk, and liable to change). Both exist because
some tenants refuse Graph and reading channels through it needs admin consent. Left pane: recent chats, with a TEAMS
tab; right pane: the conversation and the message box; bottom row: a command panel. Standard (modeless) keys by default,
vim keys on request. Messages are rendered from Markdown (termimad); fenced code is coloured by tree-sitter
(ObjectScript, SQL, Python, JSON, Rust, TOML and the rest of its bundle) or syntect; pictures are block art or real
terminal graphics. MIT licensed.

## Cautions (each one cost a bug or a design; most have a test)

- **Wording.** The README's Disclaimer (an `[!IMPORTANT]` alert right after the introduction: unofficial, unsanctioned,
  not recommended, own risk, Graph is the official way), `--help`, the `backend` setting's doc, `SECURITY.md`, the crate
  README and the `teams-client` module docs say the same thing. There is deliberately no runtime warning. Keep that
  wording, credit prior art, never copy code or data from AGPL projects (mautrix-teams is AGPL-3.0: read it for
  behaviour only), and never add anything that hides the client from Microsoft or an administrator. The exception is
  the `User-Agent`: requests name `teams-client/<version>`, except to Teams' media service, which refuses anything but
  a browser's and gets the signed-in browser's own (`TeamsAuth::user_agent`).
- **Teams web sign-in drives a Chromium browser over DevTools.** Do not make device code its only path: a tenant's
  Conditional Access can refuse to complete it. Safari and Firefox cannot be driven (no DevTools protocol, and a
  WebDriver session starts clean, losing silent renewal). The pipe transport would avoid the unauthenticated loopback
  debugging port but needs `unsafe`; the README tells people not to sign in this way on a shared computer.
- **SPA refresh tokens die after a fixed 24 hours** (`AADSTS700084`) however they rotate. Never trust a token found in
  the browser profile until Entra accepts it: it is as dead as ours until Teams' SSO has run. A refusal for one scope is
  not a dead sign-in; a tenant can withhold a single scope.
- **Chrome needs `--disable-features=ThirdPartyStoragePartitioning`** on every launch, or a sign-in completes while the
  page's `localStorage` stays empty. The MSAL cache may be encrypted at rest (key in the `msal.cache.encryption`
  cookie); the page decrypts it with WebCrypto, which works on any browser.
- **TLS is `rustls` + `rustls-platform-verifier`, with the `aws-lc-rs` provider from `http::tls_provider` passed
  explicitly** (never a process-global default); ureq, the Trouter `wss://` wrap and the test server all take it from
  there. `prefer-post-quantum` makes the hybrid X25519MLKEM768 the first key-exchange choice, and `ring` has no ML-KEM, so
  `ring` must not come back. Do not switch to `native-tls` (OpenSSL headers on Linux for no benefit) or a bundled root
  list (it keeps trusting a CA the OS has distrusted).
- **Teams' data:** `isFavorite` on a team or channel is not the favourite flag; the "Favorites" conversation folder is
  (the old `favorites` property is only a fallback). An edit of a channel post that does not restate
  `properties.subject` loses it. A mention `<span>`'s attributes come in any order: never match the tag as one string.
  Notes-to-self (`48:notes`) shows "quoted message isn't verified" on every reply: never judge reply quotes there.
  `EntitySets[].IsPartial` is true on ordinary search answers. `properties.edittime` can precede a never-edited
  message's creation. A client that does not hear back resends with one `clientmessageid` and the service stores every
  copy. Graph returns a driveItem's `sharepointIds` only when it is selected.
- **The environment:** the Windows console delivers a paste as typing and terminal replies as key events with the ESC
  lost; a throttling service refuses every request of a burst; a dead grant shows first in presence and sends while
  cached tokens keep reads working; a console program vtteams starts shares its console unless told otherwise.

## Code map

Workspace: the binary `vtteams` (`src/`) and the reusable library `crates/teams-client`. `build.rs` sets
`VTTEAMS_BUILD_VERSION` (`git describe --always --dirty`, or `dev`) for the header and `--version`.

### The binary

- `main.rs`: CLI (flags, `login`, `logout`, `config`), start-up, the event loop (Press events only; frames drawn with
  the cursor hidden inside a synchronized update), panic hook, `--dump`, `--terminal-report`. `workers.rs`: two lanes of
  worker threads plus `spawn_cpu_task` (`Workers::inline()` for tests). `paste.rs`: key presses that are really a paste
  become one `Event::Paste`.
- `app.rs` coordinates polling, routing of background events (`Ev`), global key precedence (`App::on_key`), chat
  selection and send dispatch. Everything it uses of the machine comes in through `Desktop` (workers, `Clipboard`,
  `Opener`, picture and Downloads folders), so `App::for_test` replaces all of it.
- `app/` components each own their transitions: `chat.rs` (messages, pending sends and render caches are private; one
  `Option<Fetch>` is the request in flight), `chats.rs`, `reactions.rs`, `read.rs`, `reply.rs`, `edit.rs`, `post.rs`,
  `sign_in.rs`, `images.rs`, `favorites.rs`, `roster.rs`, `mention.rs`, `notify.rs`, `presence.rs`, `status.rs`,
  `search.rs`, `teams.rs` (the TEAMS tab), `gfx.rs`, `cache.rs`, `attachments.rs` (files for a prompt, pictures and
  files for a message), `saving.rs` (saving a message's files), the assistant's `agent_*.rs`, and `input.rs` (popup,
  pane, editor, command and mouse handlers). Integration tests: `app/tests.rs` and `app/tests/*.rs`.
- `agent/`: the optional ACP client. `link.rs` and `scripted.rs` are the transport boundary and a deterministic peer,
  `acp.rs` supervises the child and the protocol, `guard.rs` owns the child process, `mcp.rs` serves session-scoped tool
  connections, `tools.rs` defines Teams capabilities and jobs, `confirm.rs` gates writes, `permit.rs` lays out
  approvals, `transcript.rs` stores cleaned assistant rows, `briefing.rs` writes a session's first prompt.
- Pure policy: `cadence.rs` (polling), `status.rs` (own availability), `presence.rs` (how availability is drawn),
  `bell.rs`, `banner.rs`, `sign_in_modal.rs` (`plan` is the one layout for drawing and hit-testing), `attach.rs` (what a
  paste of files is; std-only and shared with ai-core's AI shell, so keep it so), `files.rs` (safe file names).
- Drawing: `view.rs` (pure layout; `Geometry` is shared by drawing, scrolling and mouse hit-testing), `ui.rs`
  (`prepare`, the only code that changes drawing state, then `draw`, which takes `&App`), `transcript.rs` (messages to
  lines; a per-message cache keyed by `message_key`), `render.rs` (a Markdown body to lines; `ImageStore`), `theme.rs`
  (contrast-tested), `form/` (the reusable dialog form), `output.rs` (one write a frame).
- Text: `convert.rs` (Teams HTML <-> Markdown), `inline_style.rs` (underline, colour and highlight as private-use marker
  characters remote text can never contain), `fence.rs` (the one place that recognises a code fence), `termtext.rs`,
  `highlight.rs` (code colouring), `emoji.rs`, `hyperlink.rs`. `editor/` is a pure modal editor (`standard.rs` is the
  modeless keymap; both keymaps have random-key invariant tests).
- Settings and security: `settings.rs` (pure: the `KEYS` table, `resolve`), `config.rs` (the only place that reads the
  environment and the settings file or picks paths), `vault.rs` (seals credentials and cache), `cache.rs` (start-up
  cache format), `clipboard.rs` (`System`, `Terminal` via OSC 52, `Layered`), `opener.rs`, `title.rs`, `diag.rs`
  (`vtteams.log`), `testdir.rs`, `chat_settings.rs`, `assistant_state.rs` (saved assistant sessions).
- Pictures: `imgart.rs` (block art) and `gfx/` (real graphics: `detect.rs` and its strict reply reader, `probe.rs`,
  `encode.rs` for Sixel/Kitty/iTerm2, `plan.rs`, `present.rs`, `report.rs`). `demo.rs`: the offline `Backend` for
  `--demo`, which builds Teams' markup by hand.

### The library (`crates/teams-client`)

`publish = false`, `#![forbid(unsafe_code)]`, `missing_docs` warned. It never prints, takes no settings from the
environment and picks no paths (browser discovery consults `PATH`, skipping relative entries, and the standard folders).

- `lib.rs` is the public surface: `Backend` and the model (`model.rs`), errors (`error.rs`), `CredentialStore` with
  `FileStore`/`MemoryStore` (`store.rs`), `clean`/`html_to_plain`/`id_tag`/`preview_text` (`text.rs`), `graph::*`,
  `teams::*`. `http.rs`: shared `ureq` plumbing. `tls.rs`: the one TLS provider (AWS-LC, hybrid first) and the once-per-host log line for a classical key exchange. `shares.rs`: SharePoint/OneDrive links through Graph's Shares API.
  `emoji.rs`: reaction keys. Diagnostics: `record.rs` (`ShapeRecorder`), `headerlog.rs` (`HeaderLog`), `watch.rs`.
- `graph/`: `auth.rs`, `mod.rs` (`GraphBackend`). `teams/`: `mod.rs` (`TeamsBackend`, the largest file), `auth.rs` (MSAL
  refresh token to spaces token to skypetoken), `browser.rs`, `parse.rs` (pure JSON <-> model;
  `Parsed::{Item, Skipped, Malformed}`), `incremental.rs`, `favourites.rs`, `files.rs` (a file for a message:
  OneDrive, grant, `properties.files`), `search.rs`, `teams.rs`, `channels.rs`, `emoji_catalog.rs`, `trouter.rs` (push),
  `webrecord.rs` (`record-web`: the web app's own requests, masked).
  `testserver.rs`: the test-only scripted loopback server.

### Documents

- `docs/internals.md`: how each feature works, what is not verified, known limitations. A change to a mechanism updates
  it.
- `docs/teams-web-protocol.md`: update it whenever a live session teaches something about a service. Facts only, in the
  present tense: no dates, no account of how a fact was found, no real names or ids; mark what is not observed
  `(unverified)`.
- `README.md` (what it does, install, sign-in, keys, settings, a few sentences per behaviour) and `docs/details.md` (the
  exact rules and numbers behind each): a change of behaviour updates both. Also `SECURITY.md`, `CONTRIBUTING.md`,
  `deny.toml`, `.github/`. Edit documentation with the write-docs skill when it is available.

## Architecture and design decisions

`teams_client::Backend` is the one seam: Graph, Teams web and the demo implement it, the app never sees service JSON,
and a capability is a method with a "cannot" default (`can_edit`, `can_download`, `uploads`), so another messaging
service could implement it. Everything the app does to the machine is injected (`Desktop`, `Clipboard`, `Opener`,
`Workers`, `CredentialStore`, credential-store keys), so tests are deterministic. Drawing is `ui::prepare` (mutates)
then `ui::draw` (read-only) over the pure layout. `App` coordinates components that each own their transitions, so a
change to messages cannot forget to invalidate the transcript, request flags cannot overlap and retry policies have one
owner.

| Decision | Reason |
|----------|--------|
| Teams web sign-in drives the user's Edge/Chrome over DevTools; Entra bearer tokens plus a skypetoken | Graph is unavailable on some tenants; no Node or Playwright |
| Remote images only from the signed-in service and only near the screen | Sender-chosen URLs leak the IP; bounded memory |
| Our own modal editor, not `tui-textarea` | Real vim semantics and Markdown/fence highlighting |
| `syntect` `default-fancy`; `rustls` with the platform verifier | No onig or OpenSSL to build against; the OS decides who is trusted; AWS-LC (C, prebuilt for MSVC) is the one TLS provider with ML-KEM |
| All Microsoft connectivity in `teams-client`: typed errors, injected stores, no environment, paths or CLI text | Other projects can depend on it |
| Remote JSON stays untyped; unreadable items are counted and warned (`Parsed::Malformed`) | Typed structs would reject shapes that cannot be checked against every tenant |
| Fixed worker pool with panic containment; failing polls back off; throttling never triggers browser renewal | An in-flight flag must always clear; no retry storm |
| Modeless `standard` keymap beside vim, and it is the default | Most people expect a text box that behaves like every other |
| ACP assistant sessions share one supervised process and connection; only a profile's `live_sessions` run, the rest sleep (`session/close`, loaded again on need) | The assistant owns provider tools; vtteams owns the UI and its session-scoped Teams MCP tools; a Claude session costs a process of 200 MB, and every chat can have one |
| Logging records names, types and counts, never content | A service change shows as a new field name without recording anyone's messages |

## Conventions

### Build, gates and dependencies

- **Toolchain.** `rust-toolchain.toml` pins the latest stable and `rust-version` in `Cargo.toml` follows it; bump both
  together. Default rustfmt. Workspace lints: `unsafe_code = forbid`, `rust_2018_idioms`,
  `missing_debug_implementations`, and clippy `dbg_macro`, `todo`, `unimplemented`, `mem_forget`, `unwrap_used` (tests
  may unwrap).
- **Gates.** CI (`.github/workflows/ci.yml`; Linux, Windows, macOS; `--locked`, `-Dwarnings`) runs
  `cargo fmt --all --check`, `cargo clippy --workspace --all-targets`, `cargo test --workspace` and `cargo doc`; a
  second job builds, lints, tests and documents the library with no backend, `graph` only and `teams` only; a third runs
  `cargo deny check` through EmbarkStudios' action, pinned by commit (its version is the cargo-deny version, so a bump
  needs `deny.toml` to pass under it first). Run the same locally before finishing.
- **Dependencies track the latest releases.** The ObjectScript highlighter crates are git dependencies pinned to a tag
  of `hkimura-intersys/syntax-color-objectscript` (MIT), the one git source `deny.toml` allows; move the tag forward as
  it releases. `deny.toml` ignores the `chrono` unmaintained advisory with a reason.
- **Editing files.** PowerShell 5.1 `Get-Content`/`Set-Content` corrupt UTF-8; use the editor tools or .NET
  `ReadAllText`/`WriteAllText` with UTF-8.

### Errors and failure handling

- **Typed errors.** The library returns `teams_client::Error` (`thiserror`, `#[non_exhaustive]`, layered `AuthError`,
  `BrowserError`, `StoreError`, dependency errors as `#[source]`, an `operation` field). Never `anyhow`,
  `Box<dyn Error>`, `Other(String)` or string-matching on messages (match `Error::Status { status, .. }`). 429 is
  `Throttled { retry_after }`; `is_transient()` and `needs_sign_in()` classify. `Unsupported`, `TooLarge` and
  `TooManyRedirects` are local decisions; `Unexpected` is for a well-formed answer that is wrong.
- **A write that may have been delivered.** `Error::delivery_unknown` is an exhaustive match, so a new variant forces
  the decision. `Error::NotSent` wraps a failure before the request was written, so a dropped connection to the token
  endpoint reads as "send failed" with the text given back. The library never repeats a write.
- **Only a grant rejection triggers browser renewal** (`AuthError::is_grant_problem`), never throttling or a 5xx; a
  client misconfiguration (`invalid_request`, `unauthorized_client`) is an error, never read as "no session".
- **Renewing credentials:** `TeamsBackend::live` takes `live_gate` before `live`, never the other way round, and holds
  `live` only to read or replace the cache. A retrying caller passes the token it was refused (`stale`) and is never
  served it. A whole silent renewal keeps to one deadline (`browser::Deadline`): a new step's timeout comes from it. See
  `docs/internals.md`, "Renewing credentials under lock" and "Sign-in and renewal".
- **Side calls never mean "signed out".** Only calls on the main chat credentials can declare the sign-in lost
  (`Ev::sign_in_error`: profile, chat list, messages, send, edit, open chat). A picture, people search, favourites,
  teams, reactions list, read marker, search, presence, status or download can each be refused on a permission of its
  own while chat reading works, so their errors are shown as they are (`describe_side`) and change nothing.
  `Backend::take_warnings` carries non-fatal problems to the status line and log; errors become text only at the UI
  boundary (`app::describe`).
- **On the first evidence of a problem, try to fix it or tell the person; backing off is the last step.** A failure that
  degrades quietly and retries on a timer leaves a dead sign-in hammering the token endpoint and the person to find out
  by chance. Pauses (`REFUSAL_PAUSE`, `RENEWAL_PAUSE`) come after a repair was tried, never instead. When adding a
  failure path ask: what could repair this first, and who is told if it cannot be repaired?

### Background work

- **Two lanes.** Every backend call runs on a worker: `App::spawn_call` (background: 8 `vtteams-worker-N` threads, for
  polling, lookups, pictures from scrolling, presence, marking read, reporting activity, and anything that can run for
  minutes such as `sign_in_again`) or `App::spawn_action` (interactive: 2 `vtteams-action-N` threads with their own
  queue, for what a person has just asked for: send, post, edit, react, favourite, status, `find_people`, `open_chat`,
  searches, an explicit picture load, a download, and a message fetch with a spinner; see `Fetch::lane`). Only a call
  that ends after about one request belongs on the interactive lane, and a lane's threads are never added to. A panic in
  either lane becomes an error result, so request states always clear. Browser launches and cache writes run as
  `spawn_task`, picture encoding on its own thread (`spawn_cpu_task`). `App::settled()` requires `Workers::in_flight()`
  to be 0.
- **Quiet refreshes.** The spinner is for what a person asked for or waits on. A scheduled refresh of something already
  loaded, an automatic older-page fetch and a seek run `quiet` and show nothing unless they fail. Every message fetch
  honours the service's hold-off and refuses while offline (`start_message_fetch`).
- **Shutdown.** `Workers` joins its threads on `Drop`, bounded by `SHUTDOWN_BUDGET`, and `main` ends with
  `std::process::exit`: returning normally makes the runtime wait for stragglers and can hang or give an unrelated exit
  code. Before exit the app asks owned sign-in browsers to end.
- **Panic hook.** A panic off the main thread leaves the screen alone (workers, the clipboard thread and the HTML
  converter report an error instead); a UI-thread panic restores every terminal mode. It logs the thread and place,
  never the message, which can quote the text being processed.

### Security and untrusted input

- **Credentials go only to their own service.** Graph's bearer to `graph.microsoft.com`; the Teams bearer and skypetoken
  to hosts that pass `teams/auth.rs::trusted_url`; the skypetoken as `Authorization: skype_token` for pictures on Teams'
  media hosts (`teams::is_media_url`: `*.asm.skype.com` and https subdomains of `teams.microsoft.com`); the Substrate
  token only to `substrate.office.com`; the SharePoint token only to the OneDrive site Graph names, if it passes
  `files::is_onedrive_site`; Trouter hosts must be `https` and on an allowlist. Paging links and `authz`
  answers naming other hosts are `Error::UntrustedUrl`. Ids given to the app are bare Entra object ids (`8:orgid:`
  stripped); other ids, URLs and cursors are opaque; stored tenant and account ids pass `is_valid_id`.
- **The ACP child is not sandboxed.** vtteams gives it no bearer, skypetoken, vault key or session file, but it inherits
  the environment and runs as the user, so it may reach what that account can. It gets its own console
  (`CREATE_NO_WINDOW`). It receives chat text and attached files from prompts or tools and may send them to its
  provider: document that, and keep assistant logs free of content.
- **Assistant approvals fail closed:** an unverifiable destination cannot be approved, links always need review, Allow
  needs every preview row shown for the current content and layout, and bounded state never weakens a safeguard. See
  `docs/internals.md`, "Assistant write approvals".
- **No redirects, bounded bodies.** `http::agent` sets `max_redirects(0)` (ureq would forward every header but
  `Authorization` to an unchecked host), so a 3xx from an API call is `Error::Status`. Every read goes through
  `http::read_decoded`, which caps decoded bytes (ureq's own limit counts compressed bytes). Picture and file downloads
  follow up to three redirects themselves, only to URLs the backend's rule accepts; a Graph-resolved download must pass
  `shares::is_download_url` (https, a DNS name, no userinfo, default port, no local names) at every hop.
  `http::local_agent` (DevTools on loopback) uses no proxy.
- **Remote content is hostile input.** All free text from the network passes `teams_client::clean` at the library
  boundary and `html_to_plain`/`convert::tidy`; never render remote text without that. `inline_style::strip` removes the
  private-use marker range from anything remote, copied or quoted, including attachment and card names
  (`convert::escape_name`). A name from a sender is made safe before it is a path (`files::safe_file_name`), and a file
  saved from a message never writes over another (`files::save_new`). A picture is judged by its bytes, never its name.
- **Hostile HTML cannot overflow the stack.** html5ever recurses per nesting level and an overflow cannot be caught, so
  there are three layers: `nests_too_deeply`, `has_more_elements_than` (`MAX_HTML_ELEMENTS`), and the conversion on its
  own large-stack thread (`CONVERT_STACK`) with the panic contained. Rendering is cut at `MAX_RENDERED_CHARS`.
- **Terminal replies are untrusted and read only at start-up**, by `gfx::detect::parse_replies` (exact numeric forms,
  everything else dropped), never by the key handler. Never query the terminal's clipboard or old title: a reply would
  let whatever set it type into the terminal. Remotely `Layered::get` is `None` and Ctrl-V pastes `App.last_yank`.
- **No control character may reach a cell**, since ratatui writes a cell's text to the terminal as it is. After every
  frame `output::first_control_cell` checks the buffer and logs once if it finds one; it lets through only links of
  exactly the form `hyperlink::mark` makes (`hyperlink::is_ours`). A link's address is the one remote text that reaches
  an escape sequence (OSC 8), and only one that passes `hyperlink::target`. See `docs/internals.md`, "Links and terminal
  hyperlinks".
- **Stored secrets.** The sign-in and the cache are sealed with a key from the OS credential store; `credentials = file`
  is the one plaintext opt-in, and assistant state is plaintext only when no key provider exists and no sealed state
  does. Credential, profile, picture and log folders are created private (`teams_client::create_private_dir`); `config`
  ignores an empty or relative environment variable, so nothing lands in the current directory.
- **The local machine only.** The system clipboard is read and written, and attachments read from it, only when vtteams
  runs in front of the person (`config::runs_remotely`, `Layered`); over SSH say what cannot be done instead.

### Logging

- Both crates log through the `log` facade; only the binary installs a logger (`diag::init`, `vtteams.log`). Default
  level `trace` in debug builds, `info` in release; vtteams's own targets get the level, other crates warnings only
  (`ureq` would log message bytes; a `diag` test covers it).
- **Records carry no content:** no tokens, message or subject text, names, file names, or URLs beyond the host. Ids go
  through `teams_client::id_tag`, errors through `Error::for_log`, unreadable items as `watch::masked` shapes, `Watch`
  logs field names and JSON types only, remote text in a record is one escaped line. Timings and counts are fine.
  `the_log_describes_what_happens_and_what_changed_without_any_content` plants content in every field and asserts none
  reaches a record: extend it when adding a log line that touches remote data.
- **The assistant logs lifecycle, never content:** start, initialize, sessions, turns with their stop reason, duration
  and chunk counts, permission asks, MCP tool calls and outcomes, exit with the size of stderr. The program is logged by
  its file name, a tool only if it is ours, a session update only by a name the protocol defines (`update_name`).

### Settings and keymaps

- **Settings.** Every user-facing option that is not a diagnostic is a row of `settings::KEYS` and can be a flag, a
  `VTTEAMS_*` variable and a key in `config.toml` (`--config` / `VTTEAMS_CONFIG`). Precedence: flag, environment, file,
  default; blank values do not count. A missing default file is fine; a missing explicit one, an unknown key or a bad
  value stops start-up naming the file, line and column. The file holds no secrets. Assistant profiles and MCP servers
  are typed nested tables, not `KEYS` rows; keep their unknown-key rejection and never put environment-variable values
  in the file.
- **To add a setting:** a `KEYS` row, a field in `Document`, a case in `resolve`, and the flag in `Args::flags`; a test
  resolving every setting fails on a forgotten case. A flag's value is never another option (`--browser --teams` is an
  error).
- **Keymaps.** When adding a key, update that keymap's help (`VIM_HELP`/`STANDARD_HELP`), its footer hints and the
  README table together. The standard keymap has no bare-letter commands in the panes; vim's `Ctrl-h`/`Ctrl-l` and `^W`
  pane keys are handled centrally in `App::on_key`. Windows reports AltGr as Ctrl+Alt: `input::types_text` and
  `ctrl_shortcut` read Ctrl+Alt as text and Ctrl alone as a shortcut.

### Tests

- **App tests are deterministic.** `App::for_test(DemoBackend::instant())` runs jobs on the calling thread, delivers
  results by `on_tick`, and uses an in-memory clipboard, a recording `Opener` and scratch folders. Nothing sleeps or
  touches the real clipboard, browser, config folder, Downloads, OS credential store or terminal. Tests that need a
  folder use `testdir::TestDir` (the library has its own) and leave nothing behind; credential tests use
  `vault::MemoryKeys`.
- HTTP tests use the scripted loopback server (`testserver.rs`; `{origin}` in a body is its address;
  `teams::auth::trust_for_tests` and `allow_download_origin_for_tests` let the backends accept it; `Reply::hang_up()`
  closes without answering). The browser is replaced by `recover_hook`.
- **Mutation-check what you add:** break the rule and see its test fail. Ignored measurements and previews are run by
  hand (`frame_cost`, `preview_a_picture`, `write_sample_pictures`, `sixel_slice_cost`; see their doc comments).

### Files and platform

- Settings and credentials live in `config::config_dir` (`%APPDATA%\vtteams`, `$XDG_CONFIG_HOME/vtteams` or
  `~/.config/vtteams`), with `images/` and `vtteams.log`; the start-up cache in `config::cache_dir`; saved files in
  `config::downloads_dir`. `vtteams logout` (`config::forget_all`) deletes credentials, browser profile, cache and key
  and reports every failure.
- **Windows.** No `unsafe` anywhere, so no `SetConsoleMode`: a paste arrives as key events (`paste::Coalescer`) and
  terminal replies as key events with the ESC lost (`probe::bytes_from_keys`, compiled for Windows and tests only).
  Mouse capture is on, so terminal text selection needs Shift. Start a console child with `CREATE_NO_WINDOW`, or it
  shares our console (its title becomes the tab's, and it can change our console modes or receive our Ctrl-C).

### Sending safety

- An ambiguous send failure (transport failure, unreadable answer, a 5xx or 408) leaves the message in the transcript as
  "not confirmed ... check the chat" and does not restore the text; a refusal the service itself issued gives it back.
- The first post or reply to a channel each session asks first, and a held key never confirms (`POST_CONFIRM_GAP`,
  `POST_CONFIRM_WINDOW`); `F6` on a sign-in that is fine asks first.
- A full name shared by two different ids is never sent as a mention; it stays text and the person is told.
- Nothing is dropped silently when copying or editing: yank copies `message_markdown_in_full`, and editing a message
  holding private-use characters says they will be lost on saving.
- Nothing from a person's machine leaves it unasked: a file reaches an agent or a chat only when attached explicitly,
  and a file that cannot be verified as from the person's organisation is fetched only after a second, deliberate press.
