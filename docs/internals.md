# vtteams internals

How each feature works and what to watch for when changing it, for contributors and coding agents. `AGENTS.md` holds the
rules every change follows; this file holds the mechanisms. Read the section for the feature you are changing, and
update it in the same change when the mechanism changes. Facts about the services themselves are in
`docs/teams-web-protocol.md`; what a user sees and the exact numbers behind it are in `README.md` and `docs/details.md`.

## Renewing credentials under lock
- **Renewing credentials under lock.** `TeamsBackend::live` has two locks, taken in this order and never the other way
  round: `live_gate` is held across the whole renewal (token refresh, then the service's authorisation) so concurrent
  callers share one renewal, and `live` guards the cached `Live`, held only to read or replace it and never across a
  request or while another lock is taken. A caller takes the gate, looks at the cache again (another caller may have
  renewed while it waited) and renews only if still needed. A retrying caller passes `stale: Option<&str>`, the token it
  was just refused, and is never served that token (a bare `force` flag would rotate the refresh token once per caller).
  Renewal starts while credentials have minutes left, so a caller with no `stale` token whose cached credentials have
  not actually run out uses them at once while another thread renews, instead of queueing behind the network. Callers
  with a `stale` token, with run-out or missing credentials, and every caller once `sign_in_lost()` is true wait for the
  gate as before. The side-scope caches (CSA, presence, Substrate, Graph, IC3) hold their own mutex across their token
  request and share `TeamsAuth::renewing` (the refresh token rotates, so it is redeemed one at a time);
  `GraphBackend::token` still holds its lock while renewing.

## Links and terminal hyperlinks
- **Links.** `app::open_url` opens only `http(s)` and `mailto:` addresses without spaces or control characters, and
  drops a `mailto:`'s parameters. `render::number_links` numbers a label that looks like an address but names another; a
  `[text](...)` is a link only if the parentheses hold one address with a scheme (`render::link_destination`). The `[n]`
  list under a message is never cut: an address wraps under its number, its rows are `Transcript::link_rows` and a click
  on any of them opens the stored address (a sender's label is often a shortened address, and a terminal's own detection
  sees one row).
- **Terminal hyperlinks** (`hyperlink.rs`, the `hyperlinks` setting, default on; off for `--dump` and in tests unless
  set). A link's label in the text and each row of its `[n]` entry are marked with OSC 8, so Ctrl-click opens the whole
  address. The address must pass `hyperlink::target`: `http(s)`/`mailto:`, printable ASCII only (nothing can end the
  sequence), at most `MAX_TARGET` bytes, a `mailto:`'s parameters dropped; anything else is not marked. A label that
  reads as a different address is never marked (`render::label_may_link`). An address shortened with "…" or "..." counts
  as the same one only when the host and port shown before the ellipsis are the destination's; a cut inside the host
  (`login.microsoft` of `login.microsoft.com.example`) is not marked. That includes a host with no scheme, and a scheme
  hidden behind an invisible character. Its `[n]` entry still is, so a link never leads
  somewhere other than what it says. Positions travel through
  termimad's wrapping as an `inline_style::Format::link` marker (`apply_linked`), become `Transcript::link_cells`, and
  `ui::prepare` plans the visible ones (`View.links`; none while a popup, overlay or the mention list is open, none
  under the hint labels). ratatui has no hyperlink type: `hyperlink::mark` puts the whole link in a run's first cell
  with `CellDiffOption::ForcedWidth`, one cell per run of one style, after the picture cells are marked `Skip`, and has
  last frame's link cells written again (`AlwaysUpdate`) where no link is now, so no character keeps a stale link.

## Assistant write approvals
- **Assistant approvals fail closed.** Teams write previews derive destinations from the exact outgoing HTML and show
  the message as a timeline message is drawn (the HTML converted back to Markdown, with underline, strike-through, colour
  and highlight; the preview is not passed through `inline_style::strip`, because `html_to_markdown` already removes any
  marker the HTML carried). The write tools' `body` schema says the body is Markdown (`BODY_DESCRIPTION`); an agent
  that is not told writes plain text, and what it would have put in backticks reaches the preview as ordinary words.
  Unverifiable targets cannot be approved, and links always require review even in session mode. Successful frames must
  show every preview row in a contiguous sequence for the current content and layout, as well as the current dialog,
  selection and required details; display coverage does not establish that a person read them. ACP permission requests
  show bounded operation details and option kinds; unknown, truncated or clipped details block Allow, not rejection or
  cancellation. The exception is `_meta` on the request or its tool call (the Claude adapter names the tool and its MCP
  server there): it is shown as `Metadata` and bounded like any detail, but does not block. On an option it still does. Keep the drawn plan, mouse hitboxes and keyboard selection tied to that successful frame.
- **An assistant reads messages as Markdown.** `message_value` takes `body_preview` from
  `convert::body_markdown_for_assistant`: `html_to_markdown` of the body without its `<blockquote>`s
  (`teams_client::without_quotes`, the same cut `preview_text` made), or `plain_to_markdown` for a body that is not HTML,
  then `inline_style::strip` and `clean`. A code block therefore stays one, which a plain-text read lost, and a link's
  address is now visible to the agent. Those are the new exposure: a message can carry a link or a fence for the agent
  to read, as it could always carry any text; the rules for message text as data, and approval of every write, are
  unchanged. Local search still matches against `preview_text`, and a service hit's `preview` stays plain text. Not
  verified: whether an agent that reads Markdown writes Markdown more often.
- **An assistant is given the time and can look people up.** `with_clock` adds `now` and `weekday` (local time, UTC
  offset) to the results that carry messages and to `teams_me`; `created` and `sent` are written by `local_time`. The
  clock is in the result, not the briefing, which is written once. `teams_find_people` runs `Backend::find_people` on the
  interactive lane (`Operation::People`) and shapes at most `MAX_PEOPLE` rows without the phone number; `scope.rs` lets a
  bound assistant call it, a decision and not a default (the directory is not a conversation), so a stricter reading
  changes that line and its test. Throttling of this call is not tracked as the chat reads are: an error is returned to the
  agent. Not verified: a time zone for a person (no call we make returns one; Graph's `mailboxSettings` would need its
  own scope), and a team's description or a meeting's subject, which nothing reads yet.
- **A session approval covers only turns the person is part of.** `App::session_approval_withheld` names the cases
  where `assistant_confirm = session` must not skip the dialog: a session in `AgentHost::watching_turns` (its turn has
  called `teams_wait_for_messages`, set in `start_watch` even for a refused call and cleared at `PromptFinished`); one
  in `AgentHost::restored_sessions` (`SessionOpened` with a restored id; the agent's history holds reads vtteams has no
  record of); and one whose reads cannot all be shown to be visible to the recipients (next item). Registration then
  uses `confirm_always`, the dialog gets a `with_notice` row instead of the session notice, and `answer_agent_write`
  approves without arming, so a write made in such a state never extends to later ones. A restored session stays in
  this list because its record of reads starts empty. Tests: `a_session_approval_does_not_cover_what_the_assistant_writes_while_watching`,
  `a_session_approval_covers_one_write_in_a_session_restored_from_history`.
- **A watching assistant's drafts wait for the person.** In `queue_prepared_write` a write that needs a dialog, from a
  session in `watching_turns`, and not one the person edited, is stored with `PendingAgentWrite::parked` and opens no
  overlay (a guest who posts in a watched chat would otherwise take the screen with every reply). `restore_agent_modal`
  skips parked writes, `App::parked_drafts` counts them for the banner row (`ui::prepare`, above the activity row),
  and `:agent drafts` (`review_parked_draft`) opens the lowest id, refusing while any other overlay or a draft edit is
  open; answering it opens nothing further. The MCP call stays open until the draft is answered, which is the same wait
  as for any dialog and has no limit; a draft ends when answered, when the gate cancels it or when the assistant is replaced.
  ACP permission requests for the agent's own tools still open their dialog at once, so a steered agent can still raise
  one of those. Tests: `drafts_made_while_the_assistant_watches_wait_until_the_person_asks_for_them`,
  `a_draft_is_not_opened_over_another_dialog_and_one_made_outside_a_watch_still_opens_at_once`.
- **The agent's mode is shown, and "always allow" is not offered.** `agent::mode::oversight` classifies a mode id by
  what the agent leaves unasked (`Asks`, `EditsUnasked`, `Unasked`, `Unknown`; the ids are the Claude adapter's
  `default`, `plan`, `acceptEdits`, `auto`, `bypassPermissions`, plus Codex's `read-only` and `full-access`, which are
  not verified; anything else is `Unknown`, never `Asks`). The mode of each session is `AgentHost::modes`, set from
  `Inbound::SessionConfig` (any session) and `Inbound::SessionMode`, which `handle_notification` sends for
  `current_mode_update` and `config_option_update`; `App::agent_mode_pill` feeds a pill in `draw_chat_title`, drawn on
  `WARN` when it skips asking. `session/new`'s legacy `modes` field is not read, so an agent that lists no mode option
  shows no pill. `handle_server_request` drops `allow_always` options (and their ids from the accepted set) when the
  request also offers `allow_once`, because the agent keeps an "always" itself and vtteams can neither see nor take it
  back. An agent that only offers "always" still shows it. Tests: `an_always_allow_is_not_offered_when_this_one_call_can_be_allowed_and_cannot_be_chosen_either`,
  `an_always_allow_that_is_the_only_way_to_allow_is_kept`, `a_change_of_mode_is_passed_on_as_its_id_whichever_way_the_agent_says_it`,
  `the_title_says_the_mode_the_assistant_is_in_and_marks_one_that_lets_its_tools_act_unasked`.
- **What a session has read is recorded and shown beside each write.** `AgentHost::reads` holds a
  `agent::reads::SessionReads` per session, never written to disk. `App::note_read` records the `conversation_id` of
  `teams_read_messages`, `teams_search` and `teams_wait_for_messages` and that `teams_list_chats`/`teams_list_teams` was
  called, after the reach check and before the call runs (a call that then fails still counts). The agent's own tools run
  in the agent: the live `tool_call` update (`announced`, not a `tool_call_update`; the replay of a restored session is
  skipped) is counted by its ACP `kind` (`read`, `fetch`, `execute`; each call id once). That is a minimum: the agent may
  not report a call, and vtteams never learns what it read. What the Claude adapter reports as the `kind` of vtteams's
  own MCP tools and of its tool search is not verified, so an own-tool count may include them. Advertising `fs` and `terminal` would not put the agent's own Read, Edit and Bash behind vtteams: in `@agentclientprotocol/claude-agent-acp` 0.113.0 (read, not run) nothing consults the client's `fs` or `terminal` capability to choose a tool, and the `fs/*` and `terminal/*` requests are never sent; its `terminalOutput` capability only changes how a command's result is reported. Those tools run inside the Claude Code process, so vtteams hears of them only through `tool_call` updates and, outside the `auto` mode, `session/request_permission`. The Codex adapter has not been looked at. `App::write_rows` turns the
  record into dialog rows with `reads::notes`: a destination chat's members (the signed-in person left out) against each
  read conversation's members, counting the recipients who are not members; a channel or a roster that did not load is
  `Who::Unknown` and is counted as not comparable, never as safe. `PendingAgentWrite::rows` holds what the dialog showed.
  Any row withholds the session approval (`session_approval_withheld`), and `answer_agent_write` computes the rows again
  when Allow is pressed, and if they differ stores them, shows the dialog again and sends nothing
  (`rows_changed_while_waiting`). Not covered: the agent's own tools can read anything the account can, so the rows cannot
  say that something was not read. Tests: `a_session_approval_does_not_cover_a_write_to_people_who_cannot_see_what_the_assistant_read`,
  `reading_only_what_the_recipients_can_see_leaves_the_session_approval_alone`,
  `the_assistants_own_tools_and_the_chat_list_are_shown_with_a_write_and_end_the_session_approval`,
  `what_the_assistant_reads_while_a_write_waits_must_be_seen_before_it_is_allowed`, and the unit tests in `reads.rs`.
- **Bounded assistant state must preserve safety.** `WriteGate` caps active writes and retained approvals within its
  sessions; the app's active and uncertain registries also block duplicates across sessions and session replacement
  using validated-request and rendered-operation identities. Ambiguous delivery fingerprints are not evicted during the
  running process, and saturation blocks later writes; these in-memory safeguards reset when the application restarts.
  Bound transcripts, watches and saved-state reads. Never overwrite unreadable or oversized assistant state; migrate
  legacy plaintext only after a sealed copy succeeds, preserving both files if their histories cannot be reconciled.

## Sign-in and renewal

- **Teams web.** Only the refresh token and identity are persisted. On a grant refusal for the spaces scope
  `TeamsAuth::token` calls `recover` (headless browser on the private profile; `working_session` redeems every refresh
  token in the page's cache issued to the Teams client id, the signed-in account's first, remembering refused ones in a
  `dead` set). A failed renewal pauses silent renewals (`RENEWAL_PAUSE`). **One deadline for the whole renewal**
  (`browser::Deadline`, `SILENT_TIMEOUT` from the start of `recover`): the launch, every look at the page (the tab list,
  the DevTools connection and each read) and every token tried against Entra (`exchange_by`) take their limit from what
  is left (`Deadline::cap`/`within`), so the parts cannot add up to more than the whole; closing the browser afterwards
  has its own `CLOSE_BUDGET`. A new step's timeout must come from the deadline too. The silent wait fails early with
  `BrowserError::SignInPage` when the headless browser stays at the Microsoft sign-in page for `SIGN_IN_PAGE_POLLS`
  polls in a row, and with `BrowserError::NoRenewal` when the page's storage has been refused and has not changed for
  `QUIET_LIMIT`: only a person can fix either. Single sign-on hops pass through the page faster, and single sign-on
  rewrites the storage within seconds. The visible browser never gives up these ways. Both numbers are judgements (the
  quiet one from one observed success, about four seconds). `TeamsAuth::renewing_silently` (through
  `Backend::renewing_sign_in`) is true while it runs and the footer says so (`ui::draw_footer`), since every call waits
  for it. `capture` and `wait_for_sign_in` log the time of each part at debug (launch, looks with the slowest look and
  token check, close), never content.
- **A refusal for any other scope** goes through `token_locked`: ask the main scope at once. Fine: only that scope is
  withheld and the app shows it as a side call. Refused too: renew now, ask again, and on failure mark the sign-in lost
  (`sign_in_lost`) so `TeamsBackend::live` fails as `AuthError::Expired` at the next poll. Refusals are remembered per
  scope (`TeamsAuth::refusals`) and not asked about until a growing pause ends; success forgets them and `adopt` clears
  all. Only a refused grant is remembered, never throttling, a 5xx or a configuration problem.
- **The app takes over** when an `Ev` fails with `needs_sign_in()` while `Backend::can_sign_in_again()`:
  `SignIn::Expired` stops polling, picture fetches and marking read, the footer shows a banner and `Overlay::SignIn`
  opens by itself (keys other than F6 and clicks are ignored for 700 ms after it opens, since it may appear mid-typing;
  it never opens over another popup).
- **`F6` / `:signin`** runs `Backend::sign_in_again` on a worker (`TeamsAuth::reauthenticate`: visible browser, same
  account only, waits for a different refresh token, `INTERACTIVE_TIMEOUT`). While it runs `token()` fails at once with
  `SignInInProgress`; `Ev::SignedIn` resumes everything. The editor is never touched, so a draft survives.
- **Browser hygiene.** A browser left on the profile makes the next exit at once (Chromium "profile in use"):
  `browser::close_leftover` asks it to quit through the port in `DevToolsActivePort` (a launch must not delete that file
  first). `wait_for_sign_in` ends when the window closes (`BrowserError::Closed`). Graph cannot sign in again while
  running, and shows a device-code address only if it is `https`.

## Polling and cadence

- `cadence.rs` is policy only: time since input, terminal focus and time since the last exchange give an `Engagement`
  (conversation, active, idle, away) and from it the message and list intervals (seconds when engaged, minutes when
  away). `Schedule` times one resource: last fetch, a fetch-at-once flag, failures (back-off doubling, capped) and a
  hold-off when the service asked to wait (`Throttled`, default 30 s, capped at 10 minutes; it beats a back-off or a
  refresh-now). Only the open chat is polled at that pace; `App::set_focused(true)` asks for an immediate refresh.
  "Away" looks at input only. A chat bound to an assistant that is not open is read at the open pace only when
  `App::list_has_news_for` says the chat or channel list has a newer message than the state holds, and otherwise at
  `BACKGROUND_FLOOR` (3 minutes; `cadence::background_chat_poll`): at the open pace regardless, a chat per assistant
  cost a request every 4 to 8 seconds each, which does not scale to an assistant in every chat. A watched conversation
  has its own 15-second schedule. A message edited or deleted does not change the newest message's time, so only the
  floor finds it.
- **An unchanged poll does no UI work.** `merge_messages` reports whether anything changed (`Merged::changed`: a new
  message, or a replaced copy that differs; `Msg` is `PartialEq` for this) and `ChatState::receive_page` bumps the
  transcript `version` only then, so the layout is not rebuilt for a page the app already holds. The transcript key also
  carries the local date, so `Today`/`Yesterday` labels still refresh after midnight. The repeat diagnostics in
  `TeamsBackend::watch_repeats` return at once unless info logging is on (they only feed a log line; `without_resends`
  is separate and always runs).
- A scheduled list refresh only moves the selection off a chat that left the list when nothing of the person's is at
  risk (empty draft, focus off the editor), so a silent refresh cannot retarget a send. The TEAMS tab asks nothing until
  shown, then rarely (a large answer); `:refresh`/F5 asks at once.

## TLS and the key exchange

Every TLS connection (ureq for Graph and the Teams web API, the Trouter `wss://` dial, the test server) takes its
cryptography from `http::tls_provider`, which is `tls::provider`: `rustls`'s `aws-lc-rs` provider with the
`prefer-post-quantum` feature, so the hybrid X25519MLKEM768 is the first key-exchange group offered, followed by X25519
and the NIST curves. `ring` is
not in the build: it has no ML-KEM. Trust is still the operating system's (`rustls-platform-verifier`). A server that
does not know the hybrid group answers with another and the connection goes on, so nothing depends on the services
changing. Each group of the provider is wrapped (`tls::Watched`), so a connection that ends up without a post-quantum part is
written to the log once per host and group in a run, at `info` (every Microsoft host does it today, so a warning would
fire on each start with nothing to do about it): when a non-hybrid exchange completes (`complete`), and
when the server takes only the X25519 half of the hybrid share (`complete_hybrid_component`). A group does not know the
server's name, so the host comes on the thread: every agent's resolver (`tls::HostNoting`, given to `Agent::with_parts`
in `http::build_agent`) records the host it is asked about, and the Trouter dial records its own, just before the
handshake that happens on that thread. A request does its connect and its handshake on one thread and one at a time, so
the recorded host is the right one; a handshake with no recorded host is reported as "(host not known)". Behind a proxy
the resolver may be asked about the proxy, and the line then names that. A reused pooled connection does no exchange
and says nothing. The record holds at most 256 host and group pairs. Tests: in `tls.rs`, one handshake for each of the
three outcomes (a server that takes only P-384, only X25519, and the hybrid), a handshake with no named host, the
resolver, and the bound; `a_classical_key_exchange_is_logged_against_the_host_of_the_request` in `http.rs` drives a real
agent against a P-384-only server. Removing a report or the resolver's note fails them. `which_key_exchange_the_services_negotiate` is an ignored test that connects to the real hosts and
prints what each chose, with a host that does accept the hybrid group as a control.

What the services choose is measured, not assumed: the Microsoft hosts the backends use choose `secp384r1` whether the
offer starts with the hybrid group or with X25519 (see `docs/teams-web-protocol.md`). So today's traffic to Microsoft
is the same with or without this provider; the hybrid group is used the day a service accepts it. What is not
covered: the certificate chains the services present (RSA; the client verifies them but cannot change them), the
sealing of local files (XChaCha20-Poly1305 with a 256-bit key, which is not a CNSA 2.0 algorithm), and TLS in the
sign-in browser, which is the browser's own.

## Push (Trouter)

- A background connection (`teams/trouter.rs`): register, socket.io handshake, WebSocket dial on the host the answer
  names, registrar POST per app, ping, reconnect with backoff from registration (`failures_after`; `HEALTHY_AFTER`
  resets the backoff, `SILENCE_LIMIT` replaces a silent connection). Queue, frame size and timeouts are bounded by named
  constants.
- **It is only a hint, never a second way to apply an update.** `Backend::poll_pushes` is drained every tick and a
  `PushHint::Chat(id)`, `Unknown` or `Titles` only calls `Schedule::hint(floor)` on the existing schedules, so the tested
  poll-and-merge path fires sooner but never closer to the last read than `HINT_FLOOR_MESSAGES` (3 s), `HINT_FLOOR_CHATS`
  (10 s) or `HINT_FLOOR_PRESENCE` (15 s), and not at all sooner than the interval while reads are failing. Hints that
  come close together are one read (`started()` answers every hint so far). `Titles` (the backend's own roster work, see
  "Conventions in detail") reads only the list. A person's `F5`, a returned window or a send use `refresh_soon()`, which
  has no floor. Without the floors a stream of hints (the roster work after each list read, or events when the
  connection opens) read the list, every roster and the names in a loop: ten list reads, 39 roster reads and eleven
  name lookups in thirteen seconds, ending in a 429. A frame's body is JSON inside a string; `extract_chat_id` tries `conversationid` and
  `conversationLink` on `resource` and the body, and `trailing_id` cuts `;messageid=` so a channel reply names the
  channel. An unrecognised shape broadens to `Unknown`. `handle_frame` is pure.
- `connect_push(self: &Arc<Self>)` is called once from `main`; the thread holds only a `Weak`, so it cannot keep the
  backend alive. The `push` setting off never starts it; `--dump` starts none.

## Incremental reads (Teams web)

- After the first full read the backend asks only for what changed and returns the same whole page or list
  (`teams/incremental.rs`). Messages: `startTime` = newest version seen minus a margin; a message's `version` changes on
  edit, reaction and delete, so those come back; the remembered page is trimmed to `KEEP` and a trim forces a full read.
  Chat list: follow the `syncState` link one step per call and merge by id (`ChatIndex`). The index keeps at most
  `MAX_CHATS` (500, the full-read page): past that the least recently updated conversation is dropped until the next
  full read.
- A full read happens on a schedule (`FULL_REFRESH`, 5 minutes, for a chat's messages and the favourites;
  `FULL_REFRESH_CHATS`, 30 minutes, for the chat list, whose full answer is hundreds of kilobytes and whose feed
  carries every change), when an answer has 50 or more items (it may be cut short), and after a 4xx to an incremental
  request. A full list read keeps following the chain already in use (`ChatIndex::from_full`), so the catch-up of about
  fourteen feed calls happens once per session, not at each full read. `Backend::want_full_chat_list` (the `:refresh`
  / F5 command calls it before the read) sets `chat_list_in_full`: the next list read skips the feed and is a full one,
  and the flag is cleared only when that read has worked, so a failed one is asked for again. A returned window, a
  push hint or a send do not set it. What a longer interval costs: a chat left or hidden on another device stays
  listed for up to 30 minutes unless someone presses F5; a change the feed does carry (a new message, a rename)
  is not delayed. Incremental reads are given up for the session only after three such refusals
  in a row (`MAX_INCREMENT_REFUSALS`); `with_incremental_reads(false)` turns them off.

## Unread and marking read

- `Chat::is_unread` (shared rule `model::unread_after`): the newest message is after the read marker, is not yours and
  is not `Preview.automated` (a service posting under a person's id). A chat with no marker is unread unless it is a
  meeting chat. A channel has no read marker here, so no "new" divider (`ReadState::channel_unread`).
- While the open chat is loaded, the terminal is focused and the person is not away, `mark_current_read_on_the_service`
  calls `Backend::mark_read` once per newest non-local sent message. The local override applies at once; a failure is
  logged, not shown, and pauses marking. `App.read_only` (`--dump`) tells the service nothing and starts no push
  channel, so a diagnostic frame cannot change what other devices show as unread.
- A chat holding too few real messages (joins, calls and recordings arrive as system messages) gets older pages fetched
  by the app itself, quietly and within a budget enforced only when a request starts (`AUTOFILL_*`).

## Messages, mentions and replies

- **Conversion.** `Msg.body` reaches the app already normalised by the library (mention spans to `<at id>`, code blocks
  to fences), so `convert.rs` has one mention tag to recognise. `message_markdown` is what is drawn,
  `message_markdown_in_full` what yank copies. `termtext::normalize_emphasis` runs first (termimad's emphasis is looser
  than CommonMark): do not hand-craft `_..._` italics elsewhere. `Chat::title` never claims you are alone when people
  are merely unknown. The chat list's preview is introduced by `ui::preview_prefix`: "You: ", a group sender's first
  name, and nothing for a 1:1 chat, a cached list or an unknown sender (never a bare ": ").
- **Tables.** Outgoing, pulldown-cmark writes a column's alignment as `style="text-align: ..."` on each cell. htmd
  has no word for it and always writes a plain delimiter row, so `convert::mark_column_alignment` puts a plane-15
  marker at the start of each aligned `<th>` (`text-align` style, else the `align` attribute) and
  `apply_column_alignment` turns it into `---:`, `:-:` or `:--` under that header and removes every marker, wherever
  it ended up. The markers are stripped from incoming HTML first, so a message cannot plant one, though a numeric
  reference that decodes to one still gets through to align a column (which the sender could do with a style). Only
  the header row decides, and a table inside a quote loses its alignment. termimad draws the body cells by
  the delimiter row but always centres a header cell, and trims every space from a cell, so
  `termtext::pad_table_cells` puts a plane-15 `CELL_PAD` on each side of a non-empty cell (not in a quoted table) and
  `render_markdown` turns it into a space once the layout is done. Whether Teams keeps `text-align` on a table it stores is not
  verified: a table that comes back without it is shown left-aligned.
- **Mentions.** `Msg.mentions` and `Msg::mentions_me` come from the service's structured data, never from text. A
  mention of you is drawn bold red (`theme::MENTION_ME`), anyone else's link blue, per `<at>` tag; a message mentioning
  you gets an `@` badge. Graph's `<at id>` is not comparable to a real id, so a Graph mention is always the "someone
  else" colour. Typing: `App::mention_suggestions` filters `App::mention_candidates` (a chat's roster; for a channel the
  people who posted in its loaded messages); at send `convert::extract_mentions` matches `@Full Name` and an unmatched
  name stays text. The message box colours by the same rule (`convert::mention_ranges`, through `ui::MentionPeople`,
  whose fingerprint keys the editor's caches), so what is drawn as a mention while typing is what is sent as one; an
  `@word` that matches nobody is coloured as one word, as before. Shortcodes and mentions skip code, inline code and
  addresses.
- **Reply quotes.** Reading fills the empty time `<span>` of Teams' reply `<blockquote>` from `itemid` (`quote_time`).
  Sending: `r` / `Ctrl-R` marks a message (`App.replying`, the box is untouched); `App::send` hands the backend a plain
  `ReplyTarget` and only `TeamsBackend::send` builds Teams' markup (`reply_quote_html`), plus `properties.qtdMsgs`, the
  full `properties` shape every genuine message carries, and an IC3-scoped bearer (`send_message`). The quoted name is
  the sender's real one, not "You". Replying to a `local-` message is refused; the pending reply is restored with the
  text on a refused send. Graph ignores it. While a reply is being written `ui::draw_reply_connector` frames the message
  replied to in the box's border colour (`╭─╮` on the blank row above it, `├─╯` on the one below; the right side in the
  transcript's last column, which every message row leaves free: text, headers and reaction rows) and runs the left
  side, in the column between the sender bar and the text, on down to a `┴` on the box's top border; `↑` at the top when
  the message is above the screen, nothing when it is below it or not loaded.
- **Blank lines are sent as blank paragraphs** (`convert::with_blank_lines`). Markdown ends a paragraph at a blank line
  and says no more, and the Teams client draws consecutive `<p>` with no gap, so a sender's blank line vanished. Each
  blank source line between two top-level blocks (paragraph, code block, list, rule, ...) becomes a `<p>&nbsp;</p>`, as
  the Teams composer sends one, up to `MAX_BLANK_LINES` (10) in a row; leading and trailing blank lines are still
  trimmed, and blank lines inside a block (a code block's, a loose list's) are left to it. The gap is measured from
  the last non-blank character of the previous block, because pulldown-cmark's range for a list runs on over the blank
  lines after it. Reading `<p>&nbsp;</p>` back gives the same single blank line (`tidy` collapses runs), so editing
  a message does not grow its blank lines.
- **Code blocks** are not a logical element: Teams draws HTML it is given as a card. Each backend gets its own form
  (`Backend::code_block_style`): Teams web `EditorCard` (a marker paragraph plus `<pre class="language-x">`; the service
  rewrites every other form), Graph `Codeblock` (documented, unverified). Teams colours only six classes but stores
  inline `style="color:#rrggbb"`, so `convert::code_body` sends an equal-luminance palette (`highlight::class_colour`).
  Reading accepts `<codeblock>`, any `<pre>` and a bare `<code>` holding `<br>`; `highlight::guess_language` colours an
  untagged block as ObjectScript on strong signs. Every fence decision goes through `fence.rs`.
  `highlight::language_for` picks the colouring language: a block with no label (or `text`) that holds a fence line is
  coloured as Markdown, so the block inside it gets its own language (an extension: by CommonMark the inner fence is
  plain text); a labelled block is never second-guessed.
- **Attachments.** `convert::is_image_attachment` judges from `Attachment::content_type`, deliberately "content type or
  file extension" (Graph says `image/png`, Teams web the bare `png`). A picture pasted into Teams is on the sender's
  OneDrive, where neither backend's bearer works: `shares.rs` resolves it through Graph's Shares API.
- **Files are a backend capability**, phrased so another messaging service (Slack, Discord, IRC) can implement them.
  - **Downloads.** `Backend::can_download` / `download(url, outside)` return a `Download`: the bytes as stored, with the
    service's media type and `Content-Disposition` name, cleaned. They go through the same plan as pictures
    (`TeamsBackend::fetch_plan`, `GraphBackend::fetch_with`: which address, which credential, which redirect hosts) and
    `http::download` (`MAX_DOWNLOAD_BYTES`, `DOWNLOAD_TIMEOUT`); `http::fetch_image` is that fetch plus a decode.
  - **Uploads.** The Teams web backend and the demo implement them; Graph does not. `uploads()` says what a backend
    takes (`UploadSupport`: pictures, files and their size limits; none by default).
    `upload(chat, &OutgoingFile)` returns an opaque `Uploaded` whose `reference` only that backend understands, and
    `send_with_files` sends a message with them (with none it is `send`), so a backend could resend without uploading
    again. The app does not: a send that fails before delivery gives back the paths, and the next send uploads anew,
    leaving the earlier upload in OneDrive (a known limitation).
  - **The app.** `app/saving.rs` (`Overlay::Files`: vim `s`, standard `Ctrl-S`, `:files`) saves to
    `Desktop.downloads_dir` (`config::downloads_dir`; a scratch folder in tests) through `files.rs` (`safe_file_name`,
    `with_extension_for`, `free_path`, `save_new`, which creates new and never writes over a file). It copies a picture
    with `Clipboard::set_picture`, which, like reading, reaches only a clipboard in front of the person, and says when
    vtteams runs remotely (`App::set_remote`). A file that fails the tenant check comes back as `Ev::DownloadOutside`
    and reopens the list on that file (`FilesView::confirm`); only Enter or `c` pressed there fetches it with `outside`,
    and closing the list grants nothing.
- **Only pictures from the signed-in tenant are drawn automatically**, and only its files saved without asking:
  `sharepointIds.tenantId` against the session's tenant. Graph returns `sharepointIds` only when selected, so a plain
  driveItem without it is asked again through `shares::shared_driveitem_tenant_url` (`$select=sharepointIds`). A missing
  id or a mismatch is `Error::UnverifiedContent`; such pictures show a placeholder and `Ctrl-L` / `L` loads one
  explicitly (`App.explicit_loads`, `Backend::image_from_outside`). Failed pictures are retried on `:refresh`/F5, not on
  a timer.
- **A message sent again is shown once** (`TeamsBackend::without_resends`, before parsing, full and incremental): the
  same sender, `clientmessageid` and content is one message and the first copy is kept; a shared id with different
  words, or no id, is never dropped.

## Reactions

- `Ctrl-E` (standard), `+` in the vim conversation pane and `F2` open `Overlay::Emoji`; focus decides the target (the
  box inserts, the conversation reacts to the selected non-system message). A reaction applies locally at once
  (`App::apply_reaction`), `Backend::react` runs on a worker and `Ev::Reacted` confirms or withdraws it; choosing one
  already in `mine` removes it; changes are serialised per message.
- **Two lists, one picker, one load.** Reacting takes only what the service accepts (`Backend::reaction_emoji`, the
  classic six until it arrives). Writing takes that same list followed by the shortcode table's other emoji
  (`emoji::insertable`, both built by `emoji::merge`; just the table, 72 entries, until the list arrives), so everything
  that can be reacted with can be written. Opening either picker asks for the list (`Reactions::start_catalog`) and a
  failed load is said only when someone was reacting (the table still serves writing). An emoji the Teams catalogue
  lacks is refused before any request, because an unknown id is stored and shown to everyone as a broken image. Teams'
  own list has over 1,500 entries, so the picker's title counts the list (and the matches of what is typed),
  `PgUp`/`PgDn` move `EMOJI_ROWS` rows, and a particular emoji is found by searching its name or keywords (`turkey`,
  `xmas`), not by scrolling.
- **Reading.** A reaction key is made drawable by `emoji::shown`. A plain word id (`salute`, `fire`) cannot be derived
  from the emoji, so `parse::word_or_glyph` keeps it whole and `TeamsBackend::resolve_reaction_ids` looks it up in the
  catalogue (downloaded once, only when needed) in full and incremental reads, merging two ids for one emoji without
  double counting.

- **Who reacted.** `Reaction::names` runs parallel to `users`: the backend's display name, or empty. Teams web fills it
  from its name cache at the end of every read (`fill_reactor_names`, full and incremental) and hands ids it has never
  asked about (not you) to the `teams-names` helper (the same one-at-a-time flag and pauses as the titles' lookups; each
  id asked once), then queues `PushHint::Chat(chat)` only if a name was learned; not attached, nothing is asked. Graph
  uses `displayName` when the answer has one. The transcript (`transcript::reactor_names`) draws, dim after each chip,
  "You" first, then first names (full names when two share one), at most `REACTORS_SHOWN`, then "+N" (named but not
  shown, unknown, or counted without a name); names missing from the backend come from the chat's people and loaded
  senders (`App` passes them as `known_names`); nothing when nobody can be named. Rows break between reactions only, and
  one too wide for a row has its names cut. The formatted names and the signed-in id are part of `message_key`, and the
  id is part of `TranscriptKey`, so a name that arrives later, or another account in the same process, redraws the
  message.
## Editing

- `F4`, vim `e`, and `Up` in an empty standard-keymap box call `begin_edit` (`app/edit.rs`): yours, sent and not deleted
  (`why_not_editable`), saving the box's text as `Editing.draft`, loading the message as Markdown and focusing the box.
  `Enter` is `finish_edit`: unchanged is "no change", empty is refused, else `Ev::Edited` and `ChatState::apply_edit`
  (which leaves `Msg::modified` alone so the service's own timestamp is not treated as stale). A refusal keeps the text.
  Esc, `select_chat` and `show_chat` call `cancel_edit`; a second edit while one is open is refused.
- **Cancelling an edit does not cancel its request.** A second edit of the same message gets its own token
  (`App.edit_tokens`) and `on_edited` drops a confirmation whose token is not the latest, so a late answer cannot revert
  it.
- **`Msg::edited`** comes from `properties.edittime` / `lastEditedDateTime`, never from `modified`, and only when
  strictly after `created`. Formatting the box cannot hold (`<u>`, colour, highlight, images, tables) is lost on saving
  and the status line says so. Graph cannot edit (`can_edit` false).

## Search

- `Backend::can_search_messages` / `search_messages` (Teams: Substrate `searchservice/api/v2/query`, `teams/search.rs`;
  the default and Graph answer `Unsupported`, so the popup then searches loaded messages only) and
  `search_conversations` for the channels of a team. The popup (`app/search.rs`): vim `/`, standard `Ctrl-F`,
  `:search <text>`. While typing the rows are loaded matches and nothing is sent; `Enter` with changed text searches the
  server once, `Enter` on a current list opens the hit; `Tab` switches chat and team scope in a channel; `n`/`N` and
  `F3`/`Shift-F3` step through hits.
- **The phrase is untrusted and no backslash escape is relied on.** `normalise_phrase` treats every `"` and `\` like
  whitespace and collapses runs, so the query's fixed text cannot be extended. Refused as `InvalidInput` before any
  request: nothing left, over 200 characters, a control character, and a chat id that is empty, long or holds a quote,
  backslash or control character. Relax only on a clear "escapes HONOURED" from a live, read-only probe.
- **A hit must belong to the scope asked about** (`Source.ClientThreadId`, else `ClientConversationId` up to
  `;messageid=`); other hits are skipped, counted and warned once. A result without a usable digits-only message id or
  time is left out. `HasParseException`, no `EntitySets`, or a result set with neither `Results` nor a zero `Total` is
  `Error::Unexpected`, never "no hits"; **`IsPartial` is ignored**. At most `MAX_SEARCH_CONVERSATIONS` ids are searched.
- **Results race.** `Ev::Searched` carries chat, scope and a sequence number and is used only if all match the request
  `pending` waits for. It is a side call (never "signed out"); `Unsupported` turns server search off for the session.
  Going to a hit (`ChatState::seek`) pages older messages quietly until it is loaded or `MAX_SEEK_PAGES` is reached.

## Favourites

- Teams: a chat is a favourite when its id is in the "Favorites" conversation folder of the chat service aggregator (its
  own bearer scope, `Bearer::Csa`), falling back to the old `favorites` user property only for an account with no
  folder. A read that failed for the moment is an error, so a hiccup never flips the remembered source
  (`favourite_source`). Read with each `chats()` (`add_favourites`) and carried as `Chat::favorite`; favourites older
  than the page are fetched singly and kept when the list is cut to `max_chats`.
- **Writing:** when the property is the source `set_favorite` reads the whole property, changes the map and puts it back
  (`favourite_write` serialises calls); when the folder is the source it refuses (`folder_write_unsupported`; the
  folder's write call is unexplored) and `can_favorite` says so.
- App: `f` (vim) and `F7` call `toggle_favorite` (one change per chat in flight; applied at once, put back on refusal);
  `F`/`F8` toggle pinning (`favorites = top|off`); `view::list_row` / `list_capacity` are the one definition of the list
  rows that drawing, scrolling and clicking share.

## Teams and channels

- **Reading:** `Backend::can_list_teams` / `teams()` / `channel_activity()` (`teams/teams.rs`: the aggregator's `v3`
  list, big and slow, so callers ask rarely). A team's id is its General channel's. Teams are in the person's own order
  from the `teamsOrder` user property (the rest alphabetically, **a guess**); failing to read it keeps the service's
  order with one warning. Archived teams are hidden but their data stays loaded. Favourite channels come from the
  Favorites folder in the same answer (never `isFavorite`). `ChannelKind` and `Channel::shown` are guesses. `chats()`
  records what the plain conversation list says about channels as `ChannelActivity` (bounded, replaced by each read) for
  freshness at no extra request.
- **A channel is opened like a chat** by id (`open_channel` -> `select_chat`), so polling, read tracking, search and
  reactions are unchanged. `current_chat()` is `None` for it and `current_channel()` is the check, so roster, presence
  and attendee paths do nothing (a test fails if `members` is asked: a channel has no roster to read). A channel's feed
  mixes posts and replies: `Msg::root_id` is set only for a reply and only a post has a `subject`.
- **Rows** (`Teams::rows(filter, pin)`): favourite channels first as `Team › Channel` (they never fold), then the teams
  tree; `view::teams_row`, `teams_capacity` and `teams_scroll` share the pinned-divider logic with the chat list. Moving
  the cursor opens nothing (only Enter/Right on a channel does). `Ev::Teams` is a side call and `Unsupported` hides the
  tab.
- **Writing** (`Backend::post_to_channel` / `edit_post`, `teams/channels.rs`; `app/post.rs`): a post is the chat send
  with `properties.subject`; a reply goes to `{channel};messageid={root}` with no quote; `edit_post` always restates the
  subject. Ids, thread, subject (1-200 characters, not on a reply) and mentions are checked before any request.
  `:subject <text>|-` sets the next post's title (a `SUBJECT` pill, restored on a refused send); editing a reply is
  refused; there is no delete.

## Presence and your own status

- `Backend::can_presence` / `presence(ids)`; the app asks (`app/presence.rs`) for the open chat's person, the 1:1 chats
  the list shows and you, about every minute (never when away), at once for someone new, backing off like any poll. It
  is a side call: a failure is said once and never means signed out; `Unsupported` stops it. `AvailableIdle` is drawn as
  away and `BusyIdle` as busy, as the Teams client shows them. Group chats show nothing; names line up whether or not a
  chat has a mark. `Presence::last_active` (`lastActiveTime`; a year-1 or future time is no time) is said in the 1:1
  header as `last seen N min ago` (`presence::last_seen`, DIM) only for someone not at the keyboard, never for
  available, busy or do-not-disturb, whose time is just their last action; whether the service sends it for each
  availability is unverified.
- **Own status.** `Backend::can_set_status` / `set_status` / `report_activity`. **Away is the service's idea, from what
  the program reports:** `status::Reporter` decides when to say "active" from the keys pressed in vtteams (it cannot see
  other windows, hence `away_after`, `never` and `:status away-after`). The `activity` setting off means vtteams does
  not make you appear online at all; `--dump` reports and sets nothing. Choose a status with `F9` (`Overlay::Status`) or
  `:status busy|dnd|brb|away|offline|available|reset`.

- **Status messages and out of office.** `presence.note` (a status message) and `presence.calendarData.outOfOfficeNote`
  are `{message, expiry, publishTime}`; `message` can hold HTML. `StatusNote::new` makes it plain, one line, at most 300
  characters and never empty, private-use characters out. `parse::presence(answer, now)` drops a note that has expired,
  treats an expiry over about five years away as none, and reads the out-of-office note only when `isOutOfOffice` is
  true. `Presence` is not `Copy`. `app/presence.rs` also asks for every person of the open group or meeting chat
  (`GROUP_PEOPLE`, none in a channel); `App::banner_entries(now)` lists whoever has a current note, out-of-office first,
  never you, and nothing when `presence = off`.
- **The banner** (`banner.rs`, pure): at most two rows of notes (and a third, under them, for what the open chat's
  assistant is doing: `Agent is working|thinking|replying…` with a spinner, from `App::agent_activity`, made in
  `ui::prepare` and gone when the turn ends; the title pill says only "agent", and "agent offline", "starting", "restoring" or
  "asleep" (drawn in DIM) when that is so) between the transcript and the message box, `Name: words` in grey (`SUBTLE`) and
  `Name is out of office until <time>: words` in red (`theme::OUT_OF_OFFICE`), `+N more` in the colour of the line it
  ends, plain text only. `view::layout` takes a banner closure and fills `Geometry.banner`; `ui::prepare` decides the
  rows and `draw` only draws them, so clicks and scrolling agree. Not verified: whether the Teams client shows a note to
  people outside your chat, and when; the "show when people message me" choice is not in the answer.
## The assistant in a chat

- The feature is off by default (`assistant` setting); `--demo` and `--dump` keep it off. There are no assistant tabs:
  an assistant is **bound to a chat** and its turns are woven into that chat's timeline. `Ctrl-G` turns the box into a
  prompt to the open chat's assistant (binding one first if there is none) and back to a message; `:agent on` /
  `:agent off` show and hide it (hidden is not deleted: the session and its turn times are kept), `:agent unbind`
  removes it for good, `:agent stop` stops the process. Sessions share one ACP connection. Every chat can have one,
  but only the profile's `live_sessions` run at once (see **Sleeping assistants**); the main session is still started
  and is not counted, though it has no screen of its own (its future is undecided).
- `assistant_profile` selects `[assistant_profiles.NAME]` from `config.toml`; each profile supplies argv, cwd, and names
  of reusable `[assistant_mcp_servers.NAME]` stdio definitions. `assistant_cwd` overrides the profile cwd. MCP
  environment configuration names variables whose values are sent to the agent for the MCP servers; never store literal
  secret values. The built-in `vtteams` MCP server is present in every session. The assistant starts only when a profile
  is selected.
- **The agent's own question about vtteams's tools is removed by the session, not by settings** (cp.rs::session_params):
  a session that declares the `vtteams` MCP server (mcp::OWN_MCP_SERVER, reserved) is created and loaded with
  `_meta.claudeCode.options.allowedTools = ["mcp__vtteams"]`, which the Claude adapter spreads into the Claude Code
  session options (...userProvidedOptions). Without it, default mode asks about every call to an MCP tool the
  agent's settings do not allow: a write is asked about twice, and the agent's question blocked Allow until _meta on a
  tool call stopped counting as unrecognised. The rule is safe only because vtteams gates each write itself
  (WriteGate, ssistant_confirm) and holds reads to the bound chat; keep both if either is changed. Not verified in a
  live run. Never write to the agent's own settings files to get this.
- **A profile's `model`, `effort` and `mode`** are applied to each session with `session/set_config_option` on the
  options the agent files under the `model`, `thought_level` and `mode` categories (`acp.rs::next_setup_step`: model
  first, the effort from the answer's option list, the mode last). `SessionOpened` is held back until all are answered,
  so the first prompt has them; a missing option or a refusal is a notice and the agent's default. Never match on an
  option id or a model name. Spawn the agent directly, not through `npx` (see the README: a launcher gets a Dock icon on
  macOS).
- **The first prompt of a session carries a briefing** (`agent/briefing.rs`): the agent does not otherwise know the
  Teams tools exist, which chat a tab is bound to, or that its working directory is unrelated. It holds the conversation
  id only when plain (`plain_id`) and never a title, which other people write. The transcript shows only what was typed.
- **The turns are an overlay on the chat, not a second transcript** (`agent_layout::overlay_blocks`,
  `App::overlay_for_chat`, `transcript::build_with_overlay`). Each turn is one `OverlayBlock` (a time and laid-out
  lines) that `transcript::build` puts among the chat's messages by time; blocks are never messages
  (`starts`/`ends`/`links` index messages only) and the chat's own data is never written to. Rows go through
  `render::render_body`, the Teams message pipeline, after `inline_style::strip`; no URL is fetchable, so an image an
  agent names is only listed. A block is set apart by a dotted `┆` bar and its prompt row is labelled "Prompt".
  `Interleaved::key` (`overlay_key`: rows' kind, turn, status, text and times, plus the spinner for a running tool)
  is what makes `ChatState::layout` rebuild; zero means no overlay. Tool calls are one row each, updated in place.
- **Turn times** (`agent::transcript::Transcript::turn_times`) are when each turn began, kept with the saved session
  (`SavedSession::turns`, times only) because the agent's replay carries none; `expect_turn_times` gives them back at
  `finish_replay`. A turn still undated is given the agent's `session_info_update` `updatedAt`
  (`SessionUpdate::SessionUpdated`, `Transcript::last_updated`), the time it was last used, so a conversation from
  before times were kept lands where it happened; one with no time at all goes at the end. A cell's time is drawn in the
  margin under its label, or at the right when it has one line (`row_lines`).
- **The agent owns the conversation; vtteams owns the tabs.** To restore, vtteams saves ids, bindings, turn times and
  per-chat settings (including the person's instructions) in `assistant_state.rs`: one `assistant-sessions.enc` in the
  cache dir when a key provider is available, or plaintext `assistant-sessions.json` without one only if sealed state is
  confirmed absent; otherwise persistence is blocked. It does not automatically save chat messages, prompts or titles as
  transcript fields, but saved free-form instructions may contain sensitive text. The file holds a set per agent profile
  and cwd, so switching agents does not lose the other's, and vtteams asks the agent to `session/load` them; the replay
  (`user_message_chunk`, `tool_call`, `agent_message_chunk`) rebuilds the transcript through `Transcript::replay`.
  `NewSession.restore` is a request: an agent that cannot load, or answers with another id, has opened a new session and
  the chat says so (`replaced_sessions`). The main session loads at start, the others when first needed
  (`load_restored_session`, from `switch_to_agent_session` and `select_chat`); `:agent stop` attempts to forget only the current
  profile-and-cwd set, preserving other valid sets and unreadable state; quitting does not. Hidden visibility is not
  saved. Every session request goes through `request_agent_session`. A replay has no stop reasons, so a turn ends at the
  next user message. Our own text in a prompt is wrapped in `<vtteams-briefing>` and stripped from a replayed user
  message at its start only (`briefing::strip`); anything vtteams adds to a prompt later needs the same, or it will show
  up in a restored tab. While a load runs the supervisor holds the pipe when the queue is half full (`is_filling`).
  Check against a real agent with the ignored `real_agent_load_replays_an_earlier_session` (its doc comment says how).
- **Sleeping assistants** (`app.rs`: `free_agent_slot`, `put_agent_session_to_sleep`, `load_restored_session`).
  A Claude adapter session is a Claude Code process of about 200 MB, plus every MCP server of the profile started
  with it (measured: three sessions, about 350 MB each), and the adapter has no limit or idle timeout of its own, so a
  chat that has an assistant must not mean a running session. The saved set keeps every bound chat (`MAX_SAVED` 256)
  and only `assistant_live_sessions` (profile `live_sessions`, 1 to `settings::MAX_LIVE_SESSIONS`, default 4)
  have a session open in the agent. A session is live when it is not `unloaded` and not `dead`; restored sessions
  start `unloaded` and so are not live. A chat that needs a place (`add_agent_session`, or waking one) calls
  `free_agent_slot`, which, while the places are taken, picks the live session with the lowest `last_used` (a counter
  `touch_agent_session` advances on creation, selecting the chat, switching to it and a prompt) among those
  `agent_session_can_sleep` allows: ready, not restoring, no prompt open, no `watching_turns`, no pending permission
  or write, and not the one on screen. `Outbound::CloseSession` makes the transport send `session/close` and forget
  the session at once (its answer is ignored: `Pending::CloseSession`); the app marks the session `asleep` and
  `unloaded`, drops its MCP endpoint, and keeps its transcript. If none can sleep, or the agent did not declare
  `sessionCapabilities.close` (`AgentInfo::closes_sessions`; the capability is an empty object, not a boolean),
  the person is told which chats hold the places and `:agent unbind` is suggested. Waking is a `session/load`, which
  replays history *into* the transcript, so `load_restored_session` first moves the old transcript to
  `AgentSession::shadow` (keeping the turn times) and `overlay_for_chat` draws the shadow, greyed
  (`agent_layout::grey`), until `SessionOpened` or `LoadFailed` drops it. Opening a chat wakes its assistant at
  once when a place is free; when that would put another to sleep it waits until the chat has been open for
  `agent_wake_dwell` (1 s), so moving down the list does not start and stop a session per chat. `:agent unbind`
  closes a running session. The shutdown `session/close` for every open session is registered as pending too, since an
  answer with no request waiting is a protocol error. Not verified against a live agent: a `session/load` of a
  session closed in the same run (the adapter's `closeSession` and `loadSession` read correctly in its source), and
  the time a wake takes with many sessions in the history. `session/resume` (no replay) is declared by the Claude
  adapter and not used; it would make a wake faster and keep the transcript as it is.
- **What the agents do (ACP and MCP) is written down in `docs/details.md`, "ACP and MCP: what the agents do"**: the
  replay shape, config options, which tools load upfront, the MCP revisions, and the research on pushing to an agent
  (channels, tasks, notifications, long-running calls) with what is still unverified. Add to it when a live run teaches
  something. The read tools carry `anthropic/alwaysLoad` through `ToolDefinition::to_mcp`; keep `LOADED_UPFRONT` in step
  with any rename (a test checks every name exists), and keep the write tools deferred.
- **`teams_wait_for_messages` is the one tool that is not a worker job.** It holds the MCP request open (`App::watches`)
  and `service_watches` answers it each tick from messages the app already has; `watched_conversations` schedules
  polling at `WATCH_POLL`, subject to connectivity, in-flight fetches, backoff and service hold-offs. A held request is
  always answered: on arrival, on timeout, on sign-out, when its turn ends (`end_watches` from `PromptFinished`) and
  when the agent exits. Anything added that can hold a request must do the same. Messages go back as tool results
  (data), never as a prompt: see "Watching a conversation" in `docs/details.md`.
- Each session owns its composer, transcript, prompt state and tool registry. **A bound session's reads are limited to
  its conversation** (`agent/scope.rs`: `Reach::of(kind, all_chats)` and `Reach::refusal`, called from
  `App::reach_refusal` at the top of the tool-call branch of `on_mcp_request`, before the watch, write and read paths).
  The check is exact string equality on `conversation_id` and refuses by default: a tool that is not a write and is not
  named in `refusal` is refused, so a new read tool must be given its place there. `ChatSettings::all_chats` (the last
  field of the settings dialog) lifts it; `apply_agent_settings` re-briefs on a change and ends the session's watches
  when it is turned off. Writes are deliberately outside it (each is a reviewed draft naming its recipient). The main
  and workspace sessions are bound to nothing and unrestricted. The briefing's reach text has to follow `Reach`
  (`briefing::briefing` takes `all_chats`), or the agent is told it can reach what is refused. The bound chat is the
  open one, so it is read and marked read like any chat; one that is not open is
  polled quietly, and only when the list shows news or the floor is up (see "Polling and cadence").
- **Attachments** (`app/attachments.rs`, held per session in `AgentHost.attachments`; chips on the prompt box's bottom
  border, `ui::attachment_chips`). Only while prompting, three ways in: a paste (terminal or Ctrl-V text) that
  `attach::paths_in_paste` reads as existing files, Ctrl-V when the clipboard has no text but `Clipboard::attachable`
  (`Attachable::Files` from `CF_HDROP`/a file manager, `Attachable::Png` re-encoded from `arboard`'s pixels), and Alt-V,
  which only attaches. `Layered::attachable` reads only a clipboard in front of the person (never over SSH or through
  OSC 52). A picture goes as an ACP `image` block only when the agent's initialize said `promptCapabilities.image`
  (`AgentInfo::images`, `AgentHost.takes_pictures`), judged by its bytes (`attach::image_kind`), within
  `MAX_PICTURE_BYTES` and `MAX_PICTURES_BYTES`; anything else is a `resource_link` with `attach::file_uri`. A screenshot
  has no file, so an agent without pictures cannot have it. All of a paste or none, at most `MAX_ATTACHMENTS`; Backspace
  in an empty prompt and `:detach` take them off; a refused prompt gives them back. The transcript shows the names after
  a `📎`. Outbound frames have their own cap (`MAX_OUTBOUND_FRAME_BYTES`), larger than what is read from the agent.
  `src/attach.rs` is pure and std-only and is shared with ai-core's AI shell: keep it so, and keep its tests the spec.
- **Pictures and files in a message** use the same `Attached` chips, held per chat in `App.message_attachments`
  (`box_attachments` gives the chips whichever the box is). A clipboard picture (`Attachable::Png`) when
  `Backend::uploads().pictures`; a file (from `:attach`, a pasted path or `Attachable::Files`) when `uploads().files`;
  neither in a channel or an edit (`message_takes_pictures` and `message_takes_files` say why not). A file is held as
  its path (`Attached::path`, with `PromptAttachment::Link` for the chip) and checked for size when attached; its
  bytes are read by `attachments::read_message_file` on the worker when the message is sent, so a file that has gone
  or grown fails the send there. `send` takes them into `App.sending_attachments[local_id]` and runs uploads then
  `send_with_files` on the background lane (several requests, each as large as a file). Each failure before the send
  (reading, uploading, granting) is wrapped `Error::not_sent`, so it reads as a refusal: `Ev::Sent` restores the text
  and, with it, the attachments (`restore_message_attachments`, only into an empty slot); an unconfirmed send drops
  them. `OutgoingFile::inline` is the caller's choice (pasted picture versus attached file), never inferred from the
  media type, because Teams sends a picture *file* as a file.
  - The Teams web backend creates an AMS object on `regionGtms.amsV2` (`Live::ams_upload`, which must pass
    `trusted_url`) with the IC3 bearer, puts the bytes with `http::call_bytes`, and writes the `<img>` with
    `regionGtms.ams` (`Live::ams_view`, which must pass `is_media_url`) and `amsreferences`. `Uploaded::reference` is
    `<id> <width> <height>`, the id held to letters, digits and hyphens because it goes into a URL and HTML. AMS refuses
    a request that does not say which client it is, so both AMS calls send `X-Ms-Client-Version`, `Origin`, `Referer`
    and `TeamsAuth::user_agent`: the signed-in browser's, which `browser::look` reads from the Teams page's
    `navigator.userAgent` (`HeadlessChrome` made `Chrome`, anything not one line of printable ASCII in the Chromium
    form dropped) and `adopt` stores with the session at every sign-in and renewal, else `FALLBACK_USER_AGENT`.
  - A file (`teams/files.rs`): `onedrive_site` asks Graph for `/me/drive/root`'s `sharepointIds.siteUrl` once, and
    `is_onedrive_site` holds it to `https://<x>-my.sharepoint.com/personal/<one segment>`; the SharePoint token
    (`TeamsAuth::sharepoint_token`, scope `https://<host>/.default`) goes only there. `upload_file` gives a picture file
    an `Attached` AMS preview (best effort), then `PUT`s the bytes into "Microsoft Teams Chat Files" with
    `conflictBehavior=rename` on its own agent (`UPLOAD_TIMEOUT`, ten minutes). The answer becomes a `DriveFile`, kept
    as the reference (`file:` and JSON) and checked again when it comes back. `send_with_files` checks every reference
    first, then `share_file` grants the chat's other members (bots and the sender left out; none for notes to self)
    and the entry goes into `properties.files` in the web client's shape. The grant's answer is read by `read_invite`: a link on the OneDrive's own host is the share; permissions with no link at all are a grant that was made, and the entry has a null `shareUrl`/`shareId` (what the answer holds when `sendInvitation` is false and the people are named by id is not verified against every tenant, and whether a recipient opens a file whose message carries no link is not verified either); a link that is off the host, has no address or has an odd id, and an answer with no permissions, is refused and nothing is sent. The log gives the reason and the answer's masked shape. When a send fails with an error that is not `Error::delivery_unknown`, the app's send closure calls `Backend::discard_uploads` for what it uploaded: `discard_file` deletes `{site}/_api/v2.0/drive/items/{item id}` (the id from the upload's own answer, never a path, since the upload renames rather than replaces), best effort and logged. An uploaded picture is not deleted. See "Sending pictures and files" in
    `docs/teams-web-protocol.md`.
  - Vim's `p` puts the editor's register, which follows the clipboard only while it holds text, so `on_key` sends
    `p`/`P` with no clipboard text to `attach_from_clipboard` first. `:attach` reads its name with `attach::typed_path`
    (relative to `Desktop::home_dir`, never the current folder), and `Tab` in either command line calls
    `complete_command_line`, which completes with `attach::complete_path` over `list_folder` (at most 5000 entries).

- **PROMPT or MESSAGE.** The editor is the assistant prompt only while `App::assistant_tab_active()` (the name is from
  the tab days: it means "prompting"). `boxes[chat_id]` parks the Teams text, edit, reply and channel subject while
  prompting, and each session's `composer` holds the prompt, so `Ctrl-G` swaps the two without losing either, and
  carries what is typed in the box across (the text moves to the other box and leaves the one it came from empty; a
  message being edited or replied to is not carried). Opening another chat (`select_chat`) ends prompting and carries
  nothing. A prompt's border and pill are red (`ERR`, in `editor_label`) with the label "PROMPT", so that it cannot be
  taken for a message; a message keeps the colours it had. The box is the same size either way (`view::layout`). The
  title row says "agent" (`agent_chat_status`: working, restoring, starting, offline). Delayed send/edit results update
  the originating Teams box. Agent writes still require `assistant_confirm`; ambiguous delivery is never retried.
  **Editing a draft** (`app/agent_write_edit.rs`): `e` in the confirmation dialog opens `Overlay::AgentWriteEdit`, a
  one-field `Form` (multi-line "Message", buttons Review/Back) holding the agent's Markdown
  (`PreparedWrite::editable_body`, from the `source` request kept with it); the message box and the PROMPT/MESSAGE state
  are never touched. Review (Ctrl-S) prepares the write again with `source_with_body`, re-registered with
  `confirm_always` (so it always shows the dialog) and the old gate entry cancelled only after the new one is accepted;
  `PendingAgentWrite::edited` makes the tool result tell the agent what was sent. `restore_agent_modal` does nothing
  while an edit is open.
- **Per-chat settings** (`chat_settings.rs`, `app/agent_settings.rs`): folders (`additionalDirectories`), instructions
  and the model, effort and mode of one chat's assistant, set in a dialog built on the reusable form (`form/`: text,
  multi-line, choice, checkbox and list fields; both keymaps; Esc leaves the innermost thing first; `Field::placeholder`
  shows a dim hint in an empty single-line text, used for the model, effort and mode: the profile's value, else what the
  main session reports as its own (`Inbound::SessionConfig` from `acp.rs::config_choice`, kept in `AgentHost.reported`;
  its accepted values are listed in the field's help), else "(the agent's own default)" until the agent has started).
  Every popup keeps a blank margin inside its border (one column each side, one row above and below) when the screen can
  spare it and gives it up before anything would scroll or be cut: `ui::popup` grows the box around the same centre so
  its content does not move, `permit::plan`, `permit::write_plan` and `form::layout::plan` do the same in their own
  geometry. `Ctrl-G` or `:agent on` in a chat with no assistant opens it first (`start_assistant_here`; OK starts the
  assistant with the settings, Cancel starts nothing), `:agent settings` edits them. They are kept with the chat's saved
  session (`SavedSession::settings`, validated like everything read back). The chat's own model, effort and mode come
  before the profile's at `NewSession`. A change to a running assistant sends `Outbound::Configure` for model, effort
  and mode (`run_setup` with `announce: false`), sets `briefed = false` for new instructions so the next prompt carries
  the briefing again (the instructions are in it, inside the `<vtteams-briefing>` tags that `briefing::strip` removes),
  and only says that folders apply when the session next loads. The instructions go in the briefing, not in ACP's
  `systemPrompt`, because every agent takes a prompt; using `systemPrompt` where an agent advertises it is still to do.

## The bell, notes to self, new chats

- **Bell** (`bell` setting: `off`, `background`, `always`): a message rings when it is a person's other than yours and
  newer than anything seen in that chat (`Bell::observe`, one watermark counting every sender), after a silent start
  (the first list, a chat's first page). A burst rings once; `background` rings only while unfocused. Fed by
  `bell_for_list` and `bell_for_chat`; `main::event_loop` writes BEL after the tick.
- The chat with yourself is `48:notes` (`streamofnotes`, no members): `parse_conversation` accepts exactly that stream
  as "Notes to self" (the other `48:` streams are feeds) and `open_chat` for your own id returns it. Graph has none.
- `:new <name|email>` (`Backend::find_people` + `open_chat`) opens one match directly or shows a picker
  (`Overlay::People`, at most nine). Each person takes up to three rows (`ui::person_rows`): name, availability and
  status message (the picker's people join `wanted_presence`, asked for at once when it opens); email and phone; job and
  office. `Contact.phone` and `office` come from Graph's `businessPhones`/`mobilePhone`/`officeLocation` and Substrate's
  `Phones`/`OfficeLocation` (unverified; a 400 falls back to the old fields for the session). Details are `SUBTLE`,
  `TEXT` on the highlight (contrast-tested). Who someone reports to and their time zone are not shown: they need
  services not explored yet. A chat with no messages is not in the server's list, so `ChatList` keeps it as pending.
  Teams creates the conversation with `POST .../v1/threads` if the first send gets 403/404; Graph uses `/users?$search`
  + `POST /chats`.

## Stored sign-in and the start-up cache

- **Key-backed sign-in and cache are sealed; assistant state uses an available key provider**. The explicit
  `credentials = file` sign-in policy remains plaintext; assistant state is plaintext only when no key provider is
  available and sealed state is confirmed absent. A sealed or indeterminate state without keys blocks persistence.
  Credential, profile, image and log directories are created private (`teams_client::create_private_dir`: 0700 on Unix;
  Windows relies on `%APPDATA%`'s ACL). `config::config_dir` ignores an environment variable that is empty or not
  absolute, so nothing lands relative to the current directory.
- One random 256-bit key lives in the OS credential store (`OsKeys` over `keyring-core`: Windows Credential Manager with
  local persistence, macOS Keychain, Secret Service); the library never sees it. `vault::seal`/`open` are
  XChaCha20-Poly1305 with a fresh nonce per write and associated data naming format, purpose and identity. Threat model:
  copies of the files, backups, roaming profiles, other accounts; **not** malware running as the same user. The browser
  profile and the log are not encrypted.
- **Fail closed.** The `credentials` setting (`auto` = `keychain`, or `file`) is resolved in `config::open_vault`; an
  unusable store stops start-up with a message offering `file`. `config::open_credentials` opens the sealed file
  (`teams-session.enc`, `token.enc`), or the plain one with `file`. Nothing is converted between them: a plain file
  found while encrypting is not used and is named in a start-up note.
- **Cache** (`cache` setting, default on): one file per service in the cache dir with our own structs and **no message
  text, preview, sender name, subject, attachment name or link**; parts carry read times and are ignored after a week,
  on a version/account/seal mismatch or when oversize; a cache that cannot be used is a log line and a normal first
  load. Never written without the key; not used for `--demo` or `--dump`; `cache = off` deletes it. `App::use_cache`
  shows cached lists marked `cached` until the first real answer replaces them; nothing is selected or fetched from it
  and the bell never sees it. The one thing it does send to the backend is the rosters (see "Rosters for titles"
  below): `CachedChat::roster_at` is when the backend itself read a chat's people (`Backend::rosters_read`, joined to
  the snapshot by `Snapshot::with_rosters`), and `apply_cache` hands the restored ones to `Backend::seed_rosters` before
  the first list read. The field is absent for a chat whose people the list gave and in a file from before it existed
  (no version bump); a time after the file's own is cut back to it.
- **The cache is not written from a list that has not caught up.** The first read after a start returns the newest
  200 or so chats and the change feed brings in the rest over about ten reads (304 chats here), so a write two
  seconds after a start replaced a complete cache with a partial one, and a restart a minute later seeded 17 of the
  44 rosters it could have and read the rest again. `apply_cache` records how many chats it restored and a time one
  `cache_gap` later (`cache_hold`); `cache_would_lose_chats` holds every write while the list is shorter than that
  and the time has not passed. `App::save_cache_on_exit` (called from `run` after the terminal is restored) writes
  at once if anything changed, past the gap and under the same hold, so a session shorter than the gap keeps what it
  read. The write is synchronous: about 120 KB, sealed.

## Pictures

- **Block art** (`imgart.rs`) is the transcript's rendering and the fallback; size comes from the picture's shape and a
  cell budget (`imgart::budget`), the default set is `Blocks` because a font without a glyph draws a box, and fits are
  cached (`ImageStore::art`): rebuilding the transcript must never refit glyphs. `o` / `Ctrl-o` or a click opens the
  full-size picture in the browser (saved under `images/`, since the source URL needs our credentials). Only pictures
  near the viewport are queued (`App::layout_transcript`); decoded ones are evicted beyond a cap; downloads and decodes
  are bounded.
- **The code highlighter is warmed at start-up.** The shared tree-sitter highlighter lives in `highlight::Shared`, built
  under its lock, so concurrent first users share one construction. An interactive run warms it from `main` through
  `highlight::warm_in_background` (`vtteams-warm` thread: one line each for Rust, Python, SQL, JSON, ObjectScript and
  Go, which also loads syntect's engines; a panic is contained and the time is logged at debug); `--dump` stays lazy
  (`warms_at_start`). The cold first block costs about 0.3 s. Measure with
  `cargo test --release highlight_first_use_cost -- --ignored --nocapture` and `highlight_after_warm_up_cost`, each in
  its own process.- **Real graphics** (`gfx/`): `ui::prepare` plans (`plan_graphics`), `ui::draw` marks covered cells
  `CellDiffOption::Skip`, and `main::event_loop` presents after the flush inside the synchronized update. A picture is
  drawn with graphics only inside the free transcript rows and with no overlay, popup, mention list or hint row above
  it; otherwise block art. Never query the terminal outside start-up; every graphics command carries `q=2`. `--dump`
  never queries or draws graphics.
- **A cell size is required** (setting `cell_pixels`, the window's pixel size, or the terminal's answer; crossterm
  cannot give it on Windows), else block art; for Sixel in Windows Terminal only, a labelled assumption
  (`ASSUMED_WINDOWS_TERMINAL_CELL`) stands in and never overrides a told size. The `images` setting is `auto`,
  `sixel|kitty|iterm` (forced) or an art mode; tmux and screen disable detection unless a protocol is named; an
  answering terminal is believed over the environment.
- **Cropping never encodes again** (Sixel is cut by whole 6-pixel bands, Kitty crops with a source rectangle, iTerm2
  cannot, so a partly visible picture stays block art there). A changed `rect` or `rows` is a new placement; an
  unchanged one writes nothing. The transcript's hint labels do not cut a picture (Sixel/iTerm2 redraw the label cells
  over it, Kitty places it under text). Streams are bounded (`MAX_STREAM_BYTES`); encoding runs on `vtteams-encode`;
  `present::emergency_cleanup` runs on every exit and from the panic hook. An encoding result is kept only when that
  slot is still the request that was started (`generation` on the slot and on `Ev::Encoded`); the lookup key stays the
  URL, protocol and pixel size, so a finished picture is found again on the next frame. `vtteams --terminal-report` prints what a
  terminal answers, escaped (`report::escape`).

## The editor and keymaps

- `editor/` is pure. The buffer stores `char`s but Left/Right, vim's `h`/`l` (so `x`, `dl`, ...) and Backspace/Delete
  move and erase by whole grapheme cluster (`cluster_before`/`cluster_after`); word motions and undo stay per-`char`.
  `wrap_line` and `ui::grapheme_col_widths` measure by cluster for the same reason (a variation selector changes a base
  character's width).
- **Standard** (`editor/standard.rs`): no modes (the editor stays in `Mode::Insert`), Shift+movement selects. **Enter:**
  the `enter` setting says whether a plain Enter sends or adds a line and the modified Enter does the other; `Ctrl-S`
  always sends and `Ctrl-J` always adds a line where a terminal cannot tell a modified Enter apart (`main::enhance_keys`
  asks for the Kitty keyboard protocol). Enter inside an open fence keeps only the line's indentation.
- **The message box's layout is cached between frames.** `ui::refresh_editor_rows` keeps the rows in `View.editor_cache`
  (`view::RowsCache`): rows of lines without cursor or selection are cached per line for (editor version, width), and
  `view.editor_rows` is made again only when `RowsKey` (version, width, cursor, selection) changes; a cursor or
  selection change lays out only the lines it touches. `build_editor_rows` (test-only) is the forced rebuild the kept
  rows are tested against, and neighbouring characters of one style share a span, so a row's span count means nothing.
  `md_cells` finds closers through `Closer`, which remembers its last answer, so a failed search for `](`, `)` and the
  like is not repeated for each opener (differential test against `reference_md_cells`; `POSITIONS_LOOKED_AT` bounds the
  work at 8n for 32,000 characters). Measure with `cargo test --release editor_cost -- --ignored --nocapture`.- **Up and
  Down go by screen rows** (`ui::build_editor_rows` records what each drawn row shows, `view::RowSpan`;
  `App::move_editor_by_rows`), because the editor only knows text lines.
- A paste is inserted as it is, with no auto-indent (`Editor::paste`), unless it is files for a prompt (see
  Attachments). Ctrl-V asks the clipboard for text, then (in a prompt) for files or a picture, falling back to the last
  copy; `--dump` keeps the plain system clipboard so no escape sequence lands in the dump. The bottom row is a permanent
  command panel (`:` or click) running `App::run_command`; the editor's own vim `:` line shows above the hints.
- **Terminal title** (`title.rs`): on start `CSI 22;0t` pushes the old title on the terminal's own stack, then OSC 0
  sets "⌨ vtteams"; exit and the UI-thread panic hook pop it (the `title` setting turns it off). The old title is never
  read back.

## Logging and diagnostics

- **One write a frame (`output.rs`).** `Display::frame` draws through `FrameBackend`, which collects cell updates in
  memory and only notes the cursor; `assemble` adds the picture bytes (`Presenter::stage`), the synchronized-update
  markers and the cursor, and everything leaves in one `write_all` plus one flush, so a slow link never sees a
  half-built frame. A frame with no changed cell, no picture bytes and no cursor or shape change writes nothing (decided
  from the collected bytes, not from a dirty flag, so no source of change can be missed); a cursor-only change writes
  just its bytes. Nothing is written until the frame is complete, so a failed draw leaves no update open; a failed write
  discards the staged pictures (`Presenter::discard`) and draws everything again next frame. Rendering still runs every
  loop pass (about 0.5 ms); only the terminal output is skipped. The panic hook, `emergency_cleanup` and teardown still
  write straight to stdout. Windows: frames use std stdout (UTF-16 conversion); only an all-ASCII frame of at least 16
  KiB goes through the duplicate console handle (`TerminalOut`, `fits_whole_write`), because that handle writes bytes in
  the console's code page.
- **An emoji with U+FE0F is written after its hidden cell (`hidden_cells_first`).** `unicode-width` makes a character
  plus U+FE0F two cells wide; terminals disagree (two cells, or one with the selector ignored). ratatui 0.30's diff
  yields the hidden cell, a space, right after the emoji whenever its symbol changed (a scroll, say), and the crossterm
  backend adds no cursor move between adjacent cells. A two-cell terminal then puts that space after the emoji and the
  rest of the row one column too far right, so the row's last character is left behind when it scrolls away. The
  frame backend reorders the updates so the hidden cell goes first and the emoji, with a move before and one after,
  last; both kinds of terminal then show the buffer. `output/tests.rs` has a terminal that honours U+FE0F
  (`Term::honouring_vs16`). A character that terminals draw wide without U+FE0F (a plain U+261D in some of them) is
  not covered: it is one cell here, and a wider terminal would shift its row the same way.
- **Animation.** `App::tick` is a clock that moves at most once per 50 ms. The header gradient (`header_phase`) steps
  once per 4 ticks and stands still while the terminal is unfocused or the person is away (`App::animate`); spinners
  step every 2 ticks and keep running. Measure with `cargo test --bin vtteams output_cost -- --ignored --nocapture`
  (compares against the old separate-writes path kept in `output/tests.rs` as `OldPath`).
- **Slow frames.** The loop logs `slow frame: N ms (render, diff, graphics, one write of N bytes)` for a frame over 25
  ms: `render` is our work, `diff` is ratatui's, and `write` is the one write, which is where a slow terminal or link
  shows, so read the split before assuming drawing is slow. A steady frame costs about 0.5-1 ms in debug and 0.3-0.6 ms
  in release with 300 chats, 240 channels and a 200-message conversation
  (`cargo test --bin vtteams frame_cost_by_part -- --ignored --nocapture`, synthetic catalogue in
  `src/ui/frame_cost.rs`); every message laid out again (a width change) costs about 80 ms in debug, and fitting block
  art for a large picture about 240 ms in debug (26 ms in release) on the UI thread. `transcript::laid_out()`
  (test-only) counts messages laid out and a frame in which nothing changed must lay out none; `ImageStore::evict` must
  not bump `version` when it drops nothing.
- **`--record-shapes DIR`** (or `VTTEAMS_RECORD_SHAPES`) writes one masked JSON file per API exchange: operation,
  method, host, masked path, query keys, status and the structure of request and response (letters and digits become
  `a`/`A`/`9`, secret-looking keys redacted, HTML reduced to element and attribute names by `record::mask_html`). Files
  are created new, never written through a link. Use it to check the unverified assumptions below.
- **`vtteams record-web`** (`teams::record_web_traffic`, `teams/webrecord.rs`) records the Teams web app itself, to learn
  a feature before building it. It launches the private profile visible (`Browser::launch`), connects to the browser's
  own DevTools endpoint (`Cdp::send_raw`/`next_message`, which send without waiting and read events), and auto-attaches
  with flattened sessions to every page, frame and worker, each paused (`waitForDebuggerOnStart`) until
  `Network.enable` is on, then resumed; `setDiscoverTargets` catches service workers no auto-attach reaches, and a target
  reached twice is detached. `Recording` is pure (DevTools messages in, commands out), so its tests feed it messages.
  Only `XHR`, `Fetch` and `Other` over https, not telemetry, are kept; JSON response bodies up to 2 MB are read with
  `Network.getResponseBody`; everything is masked before `ShapeRecorder::write`. A bearer's `aud`/`scp` are read from its
  claims (`auth::jwt_claims`); its signature never is. Bounds: 5,000 exchanges, 2,000 open requests, two hours.
- **`--log-headers <names>`** (or `VTTEAMS_LOG_HEADERS`) adds one `info` line per response with the selected
  **response** headers (`headerlog::HeaderLog`: comma list, `*` globs, `!name` excludes); it never reads request
  headers. A name that suggests a credential (`headerlog::WITHHELD`) is logged as `<withheld>` however it was selected;
  values are cleaned and masked. Extend `WITHHELD` and its tests when a credential-bearing name turns up.
- **Rosters for titles are read off the list's path when attached.** `chats()` returns at once with what it has: an
  untitled group whose roster is not known yet has no members and reads "(untitled chat)". The rosters (`fetch_rosters`:
  the first alone, then `MEMBER_LOOKUPS_AT_ONCE` (2) with `MEMBER_BATCH_GAP` (250 ms) between the groups, at most
  `MEMBER_LOOKUPS_PER_READ` a job; a 429 pauses, a failure is
  remembered in `failed_members`) are read on the `teams-names` thread (`start_roster_job`, the same one-at-a-time flag
  as the name lookup; `Running` frees it even after a panic), then the names of everyone the list holds. When rosters
  were read it queues `PushHint::Titles`, once after the rosters and once more when the thread is free, so the app
  reads the list again (not within `HINT_FLOOR_CHATS` of the last read) and that read starts the next job. A backend that is not attached reads them in the call and
  queues no hint. The app keeps a group's known members until the real list has a roster for it (`ChatList::receive`),
  so the start-up cache's titles are not downgraded. A roster seeded from the cache gives ids without names, and a name
  is learned only from someone's message or the bulk lookup, so a group whose newest message was your own had nobody
  named for the first few seconds; `receive` therefore gives a member with no name the name the previous list (the cache
  on a first read) held for that id, in any chat, and a name the service does give replaces it.
- **A roster is used until it is a day old.** `store_roster` keeps at most `MAX_ROSTER` (500) people and at most
  `MAX_CHATS` (500) chats, stamps each answer (`roster_read_at`, taken after
  `members`), and `roster_wanted` is what the list read and `members()` ask: no roster, or one read `roster_max_age()`
  (24 h) ago, is read; one with no stamp (given with the list) never is. The old roster shows until the new one is in,
  and `members()` keeps it if the read fails. A new session is seeded from the cache with the previous session's
  stamps, so a start reads only the rosters that have aged out or are new; before that every start read each unnamed
  group again, the burst that got a 429. A chat dropped because the roster map is full is read again the next time it
  is opened (`roster_read_at` goes with it). `PushHint::Titles` follows only a roster that came out different
  (`store_roster` says so), so a re-read that changed nothing does not cost a list read. Names are not seeded into the
  backend: the list read looks every id up in bulk (50 a request) anyway, and the titles meanwhile come from the cache's
  names through `receive`.
- **People the directory no longer lists.** `fetchShortProfile` answers 200 and leaves some ids out (see the protocol
  doc): an id asked about in an answer that listed anyone is put in `TeamsBackend::unlisted` (taken out again when an
  answer lists it; an empty answer says nothing; the signed-in person never), and `TeamsBackend::member` gives it as
  `Member::not_in_directory`. The chat list's lookups (`resolve_names(.., named_too: true)`: the list, rosters,
  favourites) ask about every member once per session even when a name is known from messages, since a departed person's
  name usually is; the reactor-name lookups ask only about unknown names. When the set changes the helper thread queues
  `PushHint::Titles` (`marks_changed_since`), so the app reads the list again and redraws. Such a person has no
  availability: `App::partner_of` skips them, so it is neither asked for nor shown. `Chat::title_parts` says which
  pieces of a title are such names; the chat list, the chat header (a 1:1 also says "no longer in the directory") and
  the sender line of their messages draw them with `ui::unlisted_style` (dim, italic, not bold). The set is part of
  `TranscriptKey` and of the cached member (`not_in_directory`, absent in older caches). Whether everyone left out is a
  deleted account is not verified.
- **Name lookups** (`resolve_names`) keep at most `MAX_REMEMBERED_PEOPLE` (4096) people across the name map and the
  looked-up set together. Past that, the least recently stored person is dropped from both, so a forgotten name is
  asked about again instead of staying blank. The name map is locked before the looked-up set, including while deciding
  who still needs a lookup. They split a batch that fails with a 5xx in halves for a bounded time (`SPLIT_BUDGET`),
  write an id off only if some other lookup in the call was answered, and never hold up the chat list
  (`TeamsBackend::attach` runs them on one `teams-names` thread). **Reads are repeated, writes never:**
  `http::call_json` (GET) and `fetch_image` resend up to `RECONNECTS` times on `connection_dropped` (not a refusal, DNS
  failure or timeout), logged at info as the only trace.

## Conventions in detail

The rules are in `AGENTS.md`; these are the details behind them.

- **On the first evidence of a problem, try to fix it or tell the person; backing off is the last step.** A failure that
  degrades quietly and retries on a timer leaves a dead sign-in hammering the token endpoint and the person to find out
  by chance. Built so far: a read on a closed connection is sent again at once; name lookups send one request first; a
  refused scope asks the main scope, renews on the spot when it is dead, asks again, and only on failure marks the
  sign-in lost. Pauses (`REFUSAL_PAUSE`, `RENEWAL_PAUSE`) come after, never instead. When adding a failure path ask:
  what is the first thing that could repair this, and who is told if it cannot be repaired?
- **Remote content is hostile input.** All free text from the network passes `teams_client::clean` at the library
  boundary and `html_to_plain`/`convert::tidy`; do not render remote text without that. `clean` drops C0/C1 controls
  other than newline and tab, bidi overrides, tag characters, and the line and paragraph separators U+2028 and U+2029
  (they are not controls, and they are dropped rather than turned into extra newlines). `render::visible_destination`
  still escapes any that reach a drawn span. A form, and assistant transcript text, map them to newlines before
  `clean`, so those line breaks stay. `inline_style::strip` removes
  the private-use marker range from HTML, text, subjects, code and anything copied or quoted, including attachment and
  card names (`convert::escape_name`, which also swaps literal brackets for look-alikes so a name cannot read as a
  second link). Remote text never reaches an escape sequence, with one exception: a link's address inside an OSC 8
  hyperlink, and only one that passes `hyperlink::target` (see Links).
- **Hostile HTML cannot overflow the stack.** htmd/html5ever recurse per nesting level and an overflow cannot be caught
  (the Windows main thread has 1 MiB). Three layers: `nests_too_deeply`, `has_more_elements_than` (`MAX_HTML_ELEMENTS`;
  the first alone is fooled by comments and stray end tags) and the conversion running on its own large-stack thread
  (`CONVERT_STACK`) with the panic contained. A refused message is shown as plain text. Rendering is cut at
  `MAX_RENDERED_CHARS`.
- **Shutdown.** `Workers` joins its threads on `Drop`, bounded by `SHUTDOWN_BUDGET` (a worker mid-call, such as an
  interactive sign-in, may not return for minutes), and `main` ends with `std::process::exit`: returning normally would
  make the runtime (on Windows `ExitProcess`) wait for stragglers and can hang or give an unrelated exit code. Before
  exit, the app requests termination of owned sign-in browsers; an in-flight process creation or rejected kill can still
  leave a browser running.
- **To add a setting:** a `KEYS` row, a field in `Document`, a case in `resolve`, and the flag in `Args::flags`; it then
  shows in the starter file and `vtteams config` by itself, and a test resolving every setting fails on a forgotten
  case. `--demo`, `--dump` and helpers are flag-only; `--record-shapes`, `--log-headers` and `--config` also read a
  variable but are not settings rows. A flag's value is never another option (`--browser --teams` is an error).
- **AltGr** is reported by Windows as Ctrl+Alt: `input::types_text` and `ctrl_shortcut` read Ctrl+Alt as text and Ctrl
  alone as a shortcut. The editor's send shortcut is the same (`Editor::handle_key`: Ctrl+S without Alt). Pasted text
  goes to the open popup (ignored), else the command panel, the chat filter, then the editor.
- **Windows.** The ACP child is started with a console of its own and no window (`agent/guard.rs`, `CREATE_NO_WINDOW`):
  sharing ours let Claude Code's own name, `claude`, become the console's title and so the Windows Terminal tab's, and
  would let anything it starts change our console modes or receive our Ctrl-C. No `unsafe` anywhere, so no
  `SetConsoleMode`: a paste arrives as key events (`paste::Coalescer`; delete `paste.rs` if crossterm ever delivers
  `Event::Paste` there) and terminal replies as key events with the ESC lost (`probe::bytes_from_keys` puts it back; it
  and its helpers are compiled for Windows and for tests only, so a Linux build has no unused code). Mouse capture is
  on, so terminal text selection needs Shift. The wheel (and a trackpad's two-finger slide) moves the view, never the
  selection: `wheel_list` scrolls the chat or teams list and `View.list_wheeled`/`team_wheeled` stop `ui::prepare`
  pulling it back to the selection until the selection moves; `wheel_transcript` scrolls the conversation, follows again
  at the bottom and loads older messages at the top.
- **The assistant logs lifecycle, never content** (`assistant:` lines: start, initialize, sessions, turns with their
  stop reason and duration, permission asks, MCP tool calls and their outcome, exit with the size of what the child
  wrote to stderr). The agent's own strings never appear: the program is its file name, a tool is logged only if it is
  one of ours, and a session update only by a name the protocol defines (`update_name`). Arguments, the working
  directory, prompts, replies, permission titles and stderr text stay out. A turn's `tool_call` updates are not drawn,
  so their debug line is the only trace of them. How a reply arrived is logged as numbers: at `debug`, one line per kind
  at the end of a turn (`StreamStats`: chunk count, bytes, when the first and last came, the longest wait between two),
  at `trace` a line per chunk with its size and time; no text.
## Not verified against a live service or real terminal

- A real Microsoft Graph session: that the default public client id is accepted for `Chat.ReadWrite`, the `/me/chats`
  query and its shape, the message HTML dialect (`<at>`, hosted-content images), the `<codeblock>` form and a switch to
  the editor card, and whether the SharePoint path needs more scopes than sign-in asks for.
- A genuine 24-hour sign-in expiry end to end (silent renewal, then `F6`), and that a later run renews from the
  persisted session.
- Marking a chat read (the `consumptionhorizon` PUT), sending a reaction (`emotions`; Graph's `setReaction`), and
  mention markup in a **sent** message (reading one is verified).
- Resolving a SharePoint/OneDrive attachment through a Graph sign-in and for another tenant's file (the Teams web path
  for one's own tenant is observed), and image fetch with `Authorization: skype_token` on `*.asm.skype.com` (the
  `asyncgw` host is observed).
- Sending a pasted picture: a live send is accepted without `properties.blurHash`, but how other
  clients show a picture without it, the media service's own size limit, and which of the client headers it requires
  are not known.
- Sending a file: nothing has been sent live yet. Whether the SharePoint token is issued for the OneDrive host, whether
  Graph's `/me/drive/root` names the site on every tenant, and whether the grant and the `properties.files` entry are
  accepted as built (`version: 2`, the `Attached` preview, `write`, `requireSignIn: true` with `sendInvitation: false`,
  `SpecificPeople`, the `null` share with no grant)
  all follow the captured requests but are unconfirmed.
- Presence (shape, scope) and your own status (`forceavailability`, `endpoints`, `reportmyactivity`; visible to others,
  so compare with the real client's requests first). Push-based presence is not tried.
- Message search: the URL and scope spelling a tenant accepts, whether the Substrate token carries the search scope, 1:1
  and meeting chats, `Total`, page limit, indexing delay, rate limits, escapes, paging a team-wide search, over seven
  channels.
- `:new` (people-search shape, whether a computed 1:1 id is created on first send, the `threads` fallback body) and
  Graph's `/users?$search` + `POST /chats`.
- Teams and channels: the `channelType` mapping and what `isFavorite` on a channel means, whether `isFavorite` on a team
  means "not hidden", `unread = !isMessageRead` against the official client, marking a channel read, the push frame for
  a channel reply, how the real client draws a channel mention, mentions in edits, `@channel`/`@team`, and whether a
  reply's answer id equals its stored id.
- Drift logging on a real session (baseline noise) and that the service heartbeats an idle push connection often enough
  for `SILENCE_LIMIT`.
- Terminals: the standard keymap (Shift/Ctrl-Enter, Ctrl-V, Alt/Ctrl+arrows, Ctrl-Backspace), the Kitty keyboard
  protocol, the bell, the title restore (expected in xterm, VTE, kitty, WezTerm, iTerm2, foot; unknown for Windows
  Terminal and tmux), OSC 52 in remote setups (tmux `set-clipboard`, SSH end to end), arboard's Wayland feature, and the
  interactive event loop and panic-hook restore (rendering is tested through `TestBackend`).
- Graphics on real terminals: Kitty and iTerm2 output, mode 2026 with graphics, the Unix raw reply read, a cut Sixel
  stream in Windows Terminal, Kitty crop keys, text replacing an image slice (assumed for Windows Terminal, foot, xterm,
  iTerm2) and Kitty honouring `z=-1`, scrolling speed, and the assumed Windows Terminal cell size.
- macOS and Linux credential stores and `cfg(unix)` paths (CI is the first check, never manual runs), and dark mode of
  code cards sent to Teams.

## Known limitations

- Commercial cloud only (the `authz` host is hard-coded). The chat list is capped (Graph 100; Teams 300 by default, at
  most 500 because the service refuses 1000; favourites come on top).
- Not implemented: delete (messages and posts), editing through Graph, channels through Graph, group-chat creation,
  sending pictures and files through Graph or in channel posts (the Teams web backend sends both in chat messages),
  files over 100 MB (one request each, read whole into memory), search across all chats, desktop notifications, avatars, an assistant conversation in the chat list, setting
  your own status message, work location. Graph cannot mark chats read, search within a chat or quote a reply.
- Channels: no `@channel`/`@team` mentions, attachments or editing a reply; a person who has not posted in the loaded
  messages cannot be mention-completed there.
- Safari and Firefox cannot do the Teams web sign-in. A headless Linux with no Secret Service must use
  `credentials = file` (a passphrase unlock is planned, not built).
- Known and accepted: `sign_in_lost()` can stay true while a spaces-scope refusal entry exists, so each poll retries a
  token (bounded by back-off); Graph resolves a link to another tenant's SharePoint file with the reader's token before
  the tenant comparison; DNS resolution in the push dial has no timeout.
- Known and accepted, graphics: a pre-1.22 Windows Terminal that does not answer is trusted by `WT_SESSION` and would
  print garbage (use `images = "blocks"`); a terminal reply arriving after the start-up wait would be typed into the
  editor; a cell size from a reply or `cell_pixels` is not refreshed after a font-size change; selecting a message with
  a graphics picture does not tint its rows; the
  Windows console code page can garble multibyte overlay labels.
