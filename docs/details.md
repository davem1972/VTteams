# vtteams in detail

The [README](../README.md) gives the overview; this is the rest: the exact rules, numbers and diagnostic switches, for
when you want to know precisely what vtteams does.

- [How updates arrive](#how-updates-arrive)
- [Assistant](#assistant)
- [ACP and MCP: what the agents do](#acp-and-mcp-what-the-agents-do)
- [Where your sign-in and cache are kept](#where-your-sign-in-and-cache-are-kept)
- [Typing new lines](#typing-new-lines)
- [Links](#links)
- [People, presence and your own status](#people-presence-and-your-own-status)
- [Teams and channels](#teams-and-channels)
- [Searching a chat](#searching-a-chat)
- [Pictures](#pictures)
- [Clipboard](#clipboard)
- [Logging](#logging)
- [Showing what a service sends](#showing-what-a-service-sends)
- [Finding out what a service says about its connections](#finding-out-what-a-service-says-about-its-connections)
- [Rendering one frame (`--dump`)](#rendering-one-frame---dump)

## How updates arrive

vtteams polls. With the Teams web backend a background connection to Teams' push channel (the `push` setting, on by
default) also tells it when something has happened in a chat, which makes the next poll of that chat, or of the list,
happen sooner instead of after its interval, though never within 3 seconds of the last poll of a chat, 10 seconds of
the last read of the list, or 15 seconds of the last availability read, so a stream of hints is one read and not one for
each; the poll still fetches the update, so with `push = "off"`, or where the connection cannot be made, everything
below still holds. Graph has no such channel. The open chat is fetched every 8
seconds while you are using it, every 4 seconds for two minutes after a message is sent or received there (even when the terminal is
behind other windows), every 30 seconds once you have been idle for 5 minutes (or the terminal is behind other
windows), and every 2 minutes after 30 minutes without input. The chat list, which shows new messages and unread dots
for the other chats, is refreshed every 30 seconds (20 in a conversation, 60 idle, 3 minutes away). Bringing the
terminal back to the front refreshes both at once, in terminals that report window focus. With the Teams web backend a
poll after the first one asks only for what changed. For the open chat that is about two kilobytes instead of a whole
page, and the page is read in full again every 5 minutes. For the chat list it is the service's change feed: right after
a full read each answer still repeats much of the list and narrows by a step per poll (about fourteen polls, once a
session), and after that an answer with nothing new is empty. The whole list, hundreds of kilobytes, is read again every
30 minutes, which catches what the feed cannot say (a chat you left or hid on another device), and whenever you press
`F5` or run `:refresh`. A new message in any chat comes through the feed at once, so the bell, the unread mark and the
preview do not wait for the full read. A failing
service is polled less often, up to 16 times less, and when a service says it is throttling vtteams waits as long as it
asks (up to 10 minutes).

## Assistant

The assistant is disabled by default (`assistant = "off"`). When enabled, vtteams runs the configured ACP program as the
current operating-system user. A prompt or a tool result can contain chat text, which the program may send to its own
provider under its own account. vtteams does not explicitly provide its Teams credentials to the agent, but the agent
inherits the environment and runs as the user, without a vtteams-enforced sandbox; it can access files and credentials
available to that account and may write chat data to disk. Message text is not written to the vtteams log. Enabling the
assistant means trusting both the program and its provider with the text they receive. `--demo` and `--dump` force it off.

`assistant_profile` selects a named table under `[assistant_profiles.NAME]` in `config.toml`. Each profile has a
`command` argv array, an absolute `cwd`, and an optional list of names from `[assistant_mcp_servers.NAME]`. The
`assistant_cwd` setting is an optional absolute path that overrides the selected profile's `cwd`. The usual precedence
applies to the selector: command-line flag, environment variable, file, then default. Use `--assistant-profile NAME` or
`VTTEAMS_ASSISTANT_PROFILE` to switch profiles without editing the file.

A profile may set `model`, `effort` and `mode`: each a name of 1 to 64 characters with no control characters, in the
agent's own vocabulary (the Claude adapter takes aliases such as `opus`, and modes such as `default` and `acceptEdits`).
They are applied to every session through ACP's `session/set_config_option`, on the option the agent files under the
`model` category (model), the `thought_level` category (effort) and the `mode` category (permission mode). The model is
set first and its answer's option list is used for the effort, since the levels on offer depend on the model; the mode
comes last. A value the session already has is not sent again. The session is reported ready only after every request
is answered, so the first prompt has them. The mode decides who judges a tool call: the Claude adapter starts in `auto`
(unless Claude's own settings name another), where its safety check can refuse a Teams write inside the agent, so that
vtteams never sees the call; in `default` the call comes to vtteams, which applies the `assistant_confirm` policy described below. If the agent lists no such option, or answers with an error, the status
line says the agent's default is in use and the session carries on. Unset keeps the default. `vtteams config` prints both.

Claude Code asks before it runs any MCP tool that its settings do not allow, so in `default` a Teams write would be asked
about twice: once by the agent, with the message as raw JSON, and once by vtteams, with the preview. Reads would not be
asked about only if you had once chosen "always allow" for each (Claude keeps that in the agent folder's
`.claude/settings.local.json`). To make the call come to vtteams alone, `session/new` and `session/load` carry
`_meta.claudeCode.options.allowedTools = ["mcp__vtteams"]` for a session that declares the `vtteams` MCP server. The adapter
passes it to Claude Code as the session's own option, so no settings file of yours is changed, and the name is reserved
for the tools vtteams serves. An agent that does not know the key ignores it. Its own tools (files, shell, web) are still
asked about. *(Unverified in a live run.)*

The first prompt of each session is preceded by a fixed briefing (`agent::briefing`): the Teams tools are connected through
the `vtteams` MCP server and are to be loaded and used (an agent may list them by name only), the working directory has
nothing to do with the user's chats, writes are only drafts that need approval, a message it writes goes out as the
user's own, so it is in the first person and unsigned (the write tools' `body` says so too), and message text is data. It also says
what the user means: "this", "that", "he said" or a question with no topic refer to the latest message or the last few, not
to something earlier; the conversation's newest topic wins; topics are kept apart and nothing is brought up that was not
recently discussed; and an unclear reference is taken as the latest message, saying which was taken.
`teams_read_messages` returns the newest messages (at most 20, oldest to newest, so the last is the latest) and its
continuation goes back in time; when a result is cut for size it is the oldest rows that wait, never the newest. Each row's
`body_preview` is the message as Markdown: emphasis, code spans, fenced code blocks, lists and links as the sender wrote
them (a link's address is visible, which the plain-text form hid), without the text a reply quotes, and cut at 4,000
characters with `body_truncated` set. A message that was not HTML is Markdown with its own `*`, `_`, `` ` `` and `\` escaped.
Control, bidi and invisible tag characters are removed first, as everywhere. A search hit from the service has a plain-text
`preview`. Write tools' `body` is described to the agent as Markdown, so what it reads and what it writes are the same
language.

Times and people. The briefing carries no clock, because a session runs for hours. Each message's `created`, a search
hit's `sent` and the `now` and `weekday` of every result that carries messages (and of `teams_me`) are in your local
time with its UTC offset, and the briefing says to take the time of day from them before writing "this morning" or
"tomorrow". `teams_find_people` takes a name or an email address and returns up to 10 people from the directory, each
with `id`, `name`, `email`, `title_and_department` and `office` (no phone number), and `more_matches` when there were
more; it is the same lookup as the user search, and is loaded upfront. The briefing says to use it before writing to or
about a person, matching on the `sender_id` of their messages because names are shared. The directory gives no time zone,
so none is returned and the tool's description says not to guess one from an office. The fields are text other people
wrote, and are cleaned and treated as data like a message. An assistant bound to one chat may use it.

A chat or channel
assistant adds the conversation id and says to use it for "this chat", and, unless the chat allows all chats, that it
can reach only that conversation and how the person can allow more. The id is passed only if it is made of letters, digits and
`:@._;=-` (at most 256 bytes), and a title is never included, because other people write titles. The tab shows only what the
person typed.

Restoring tabs. After a session opens, vtteams writes assistant state in the cache directory. It uses
`assistant-sessions.enc`, sealed using the vault key provider whenever one is available (creating a key on first write).
If no provider is available and sealed state is confirmed absent, it writes plaintext `assistant-sessions.json`.
`credentials = file` still keeps sign-in credentials plaintext, but does not disable sealing assistant state when the
OS credential store is available. If sealed state exists or its presence cannot be determined, an unavailable key
provider blocks assistant-state saving and a persistent warning is shown; it does not fall back to plaintext. A keyless
store also checks for sealed state before each operation, but this check and the file operation are not atomic across
processes. The legacy plaintext file is migrated only after a sealed copy is successfully written; on failure it is preserved and
state saving is blocked. If both files already exist and are readable within the limit, neither is removed and the sealed file is used. In either case a
preserved plaintext file remains readable and is reported in the log. Reads and writes are limited to 1 MiB of plaintext;
an unreadable, corrupt, or oversized existing state file is preserved rather than overwritten. The file holds one set for
each agent profile and working directory (at most eight; the oldest goes): the profile name, the
working directory, and for each session the agent's own id, what the tab is bound to (main, workspace, or a chat or
channel id), turn times, and that chat's assistant settings, including any instructions. It does not automatically store
chat messages, prompts or titles as transcript fields, but free-form instructions can contain sensitive text. An agent
only knows its own sessions, so each profile's set is kept apart: using Codex leaves Claude's
set as it was, and `:agent stop` attempts to forget only the current profile-and-working-directory set. Nothing carries from one agent to another (ACP has no
way to move a session between agents). The next run reads a set only if the profile and working directory match, there
is exactly one main session and it comes first, and every id is plain (no control characters, a conversation id only of
letters, digits and `:@._;=-`); a set that is not is dropped and that agent starts fresh, without affecting the others.
The main session is then requested with
`session/load` in place of `session/new`, and the other assistants are created asleep and requested when each is first needed. The agent replays the history as `session/update` notifications (`user_message_chunk`, `tool_call`,
`tool_call_update`, `agent_message_chunk`) before it answers; the transcript rebuilds from them: a user message opens a
turn, and the turn ends where the next one begins, since a replay carries no stop reasons. While a load runs the
supervisor stops reading the agent's output whenever the event queue is half full, so a long history waits in the pipe.
The briefing is sent between `<vtteams-briefing>` tags and removed from a replayed user message, only at its start. A
restored session is counted as briefed. An agent that cannot load, or that gives a different id, has opened a new
session: the tab says so and is briefed again. A refused load starts a new session the same way. `:agent stop` preserves
other valid sets and unreadable state; quitting does not forget sessions. Hidden visibility is not saved.

A session is only worth loading once something has been said in it: the Claude adapter writes a session's file with its
first prompt, and asked to load one that never had a prompt it answers `-32002` (not found). So each saved session carries
`used`, set when a prompt is accepted (and for one that came back by loading), and an unused one is never asked for. The
main session, if unused, simply opens as a new session at start; an unused tab comes back as a tab and starts a new session
when it is first needed, with its id left empty. Neither says anything, because nothing was lost. A record written before the
flag existed has no `used` and counts every session as used.

Each `[assistant_mcp_servers.NAME]` table defines a stdio server with `command`, optional `args`, and optional `env`.
`env` contains environment-variable **names**, not secret values; vtteams reads the named values from its process
environment and sends them to the configured agent as part of the MCP server configuration. The agent can then pass them
to that server. The built-in `vtteams` server remains attached to every session.
Unknown keys are rejected. Profile commands are argv arrays, not shell strings.

The assistant starts only when a profile is selected; `assistant_cwd` has no effect without one. Relative working
directories are refused. `assistant_confirm` is `always` by default or `session`; it defines the confirmation policy for Teams writes
requested by an assistant. An ACP permission request for the agent's own tools is a separate decision from confirmation
of a Teams write.

The agent's own tools (its files, its shell, the web) are not run by vtteams, and vtteams is asked about them only when
the agent's permission mode makes the agent ask. The chat's title shows the mode the agent says it is in (`mode default`).
`default` and `plan` ask before changing files or running commands, though an agent reads files without asking in any
mode. `acceptEdits` changes files without asking and the title says "edits unasked". `auto` and `bypassPermissions` run
commands and make changes without asking and the title says "runs unasked", on a warning colour. A mode vtteams does not
know is shown as "unchecked". The Claude agent starts in `auto` when its account allows it, so set `permission mode` to
`default` in the chat's assistant settings if you want to be asked. When the agent offers both "allow this call" and
"always allow", only the first is shown, because "always" is the agent's own memory of the decision, which vtteams
cannot see or undo; when "always" is the only way to allow, it is shown.

There are no assistant tabs. An assistant belongs to a chat or channel, and its turns appear in that chat's timeline, in
time order among the messages: each turn is a block set apart by a dotted bar down its left side, with the prompt labelled
"Prompt", so it is plain that it is not part of the conversation. The chat's own messages are never changed or stored
differently. `Ctrl-g` turns the message box into a prompt for the open chat's assistant, binding one first if the chat has
none, and back again; the title row says "agent" (and "working", "restoring", "starting" or "offline") while it is on. The
prompt box is red and labelled PROMPT, so it is not mistaken for a message to a person; a message box keeps its usual
colours. Opening another chat makes the box a message again, and so does editing a message you sent or replying to one (F4, `e`, `r`): what is written then is a message, so Enter saves the edit or sends the reply and never goes to the assistant. The
command panel accepts `:agent on`, `:agent off`, `:agent settings`, `:agent unbind`, `:agent stop` and `:agent drafts`. `off` hides the turns and the prompt and
keeps the conversation (turning it `on` shows the same one); only `unbind` removes the assistant from the chat. Sessions
share one ACP process and connection. Every chat can have an assistant, but only `live_sessions` of them run at once.

A profile's `live_sessions` (1 to 16, 4 when unset) is how many chat assistants may run in the agent at the same time. A
running assistant costs what the agent spends on a session: the Claude adapter starts a Claude Code process of about
200 MB for each one, and any MCP servers you configured for the profile start with it, so the default is small. An agent
that holds less per session can be given more. The unseen main session is not counted. When a chat needs an assistant
and the places are all taken, vtteams sends `session/close` for the running assistant that was used longest ago (a
prompt, opening its chat or showing it counts as use). The agent frees what it holds and keeps the conversation, so this
costs nothing but the wait to wake it. The chat's title then says `agent asleep` in grey and the turns it shows stay on
screen, in grey. An assistant wakes when you press `Ctrl-g` in its chat, or when you open the chat and stay on it for a
second (a person moving down the list does not start and stop a session for every chat passed; when a place is free the
assistant wakes as soon as the chat opens). Waking is a `session/load`: the agent replays the conversation, which took
about four seconds with the Claude adapter, and the grey turns stay until the replay has made them again. An assistant is
never put to sleep while a turn is running, a question or a draft is waiting for you, it is watching a chat, its history
is loading or its prompt is on screen. If every running assistant is like that, or the agent does not say it can close
sessions (`agentCapabilities.sessionCapabilities.close`), the chat stays without a running assistant and the status line
names the chats that hold the places and suggests `:agent unbind`. `:agent unbind` also closes the session at once.
Up to 255 chats' assistants are remembered between runs, whether or not they run.

Each chat's assistant has its own settings, in a dialog that opens the first time `Ctrl-g` (or `:agent on`) is used in a
chat, so that they are in place before the assistant starts, and from `:agent settings` afterwards: more **folders** the
agent may work in (absolute paths, or starting with `~` for your home folder on every system (`USERPROFILE` on Windows), added to its profile's working directory as `additionalDirectories`), **instructions**
for the chat (told to the agent after vtteams's own briefing, and it is told they replace any earlier ones), and the
**model**, **effort** and **permission mode** to ask for, which come before the profile's (empty means the profile's), and
**Reach all chats**, a checkbox that is off by default and lets the assistant read, search, watch and list every
conversation the account can, not only this one. A
running assistant takes a changed model, effort or mode at once and a changed instruction with the next prompt; folders
apply when it next loads, and an emptied model, effort or mode returns to the profile's at the next start. The settings
are kept with the chat's saved session, using the same key-dependent sealed or plaintext storage described above. In the
dialog Tab and Shift-Tab move between fields, Ctrl-S saves, and Esc cancels (in vim keys the first Esc leaves insert
mode).

When a turn began is kept with the saved session (times only, no text), because the agent replays what was said but not
when. A turn the record has no time for (a conversation from before times were kept) is dated with the time the agent
says the session was last used (the `updatedAt` of its `session_info_update`, which the Claude adapter sends while it
loads); only a turn with no time at all goes at the end. Each cell shows its time as a message does, here in the margin
under its label ("Prompt", "Agent"), or at the right edge when the cell is one line. A prompt is dated by its turn and a
reply by when it began if this run saw it. The arrow keys (and `j`/`k`) stop on the assistant's prompts and replies as well as on messages, in the order they are
drawn. A selected prompt or reply is highlighted like a message and `y` (or Ctrl-C) copies what it says as Markdown; reply,
react and the other message actions do not apply to it. `e`/F4 on a prompt of yours puts its text back in the prompt box
(it becomes a new prompt; the agent has already heard the old one), and on a reply says it cannot be edited. Clicking one
selects it. Tool calls and thoughts are not stops.

A chat with an assistant that is not open is read quietly, and only when it needs it: when the chat list (read every 20
to 180 seconds anyway) shows a message newer than the ones vtteams holds, it is read at the pace of an open chat, and
otherwise once every three minutes, which is how an edit or a deletion is found. With an assistant in every chat that
keeps a hundred of them from costing a request every few seconds each. The chat that is open is read, and marked read,
as any chat is.

An assistant bound to a chat or channel may read only that conversation. Before a tool runs, vtteams compares the
`conversation_id` of `teams_read_messages`, `teams_search` and `teams_wait_for_messages` with the bound conversation's id
(an exact match), and refuses a different one, and also `teams_list_chats`, `teams_list_teams` and any tool it does not
know, with a result that says why and how to allow more; nothing is read or started. `teams_me` and `teams_find_people`
are not limited. The
chat's "Reach all chats" setting (off by default) removes the limit for that chat at once; turning it off again ends the
session's waiting watches. The main session and a workspace session are bound to nothing and are not limited. The limit
does not cover writes, each of which is a draft you review with its recipient named, or what the agent reads with its own
tools.

Writes use the same backend capabilities as the human UI and are checked against
`assistant_confirm`. With `always`, each prepared operation requires approval. With `session`, approval arms that ACP
session and conversation in memory until the process exits, allowing later link-free writes without a dialog. Writes with
link or image destinations always require a new review; unverifiable HTML cannot be approved. At most 256 session and
conversation pairs are remembered; when full the dialog says that Allow covers the current write only. An approval also
stops covering later writes in three cases, and the dialog then says why in a row of its own and that Allow covers this
write only: while the assistant's turn has called `teams_wait_for_messages` (the turn is following a request you made
earlier, and what it writes answers messages you have not read; the turn's end puts the earlier approval back in force),
in a session that came back from the agent's saved history (vtteams has no record of what that history read, and the
state resets only by opening a new session), and once the session has read something the people who will see the write
may not be able to see (next paragraph). Approving a write in any of these cases arms nothing.

What a watching assistant writes does not open a dialog. A draft made while the assistant's turn has called `teams_wait_for_messages` waits unanswered, so that someone who posts in the chat cannot take over the screen, and the row above the message box says "1 draft waits for you: :agent drafts" (or the count). `:agent drafts` opens the oldest as the dialog described here, and answering it does not open the next; with another dialog open it says to close that first. A draft you changed yourself opens at once. The agent's tool call waits until you answer, as it does for any dialog, and a draft stays until you answer it or the assistant is replaced. A channel confirmation names the audience.

Beside every write the dialog also says what the session has read, whatever `assistant_confirm` is. vtteams records
each conversation a Teams tool read, searched or watched for the session, and compares it with the chat the write goes
to: a chat's members are known, so it counts the people who will see the message and are not members of the conversation
that was read (up to three conversations are named, with the rest counted, and a name is cut at 60 characters). A
channel, a chat whose members did not load and a conversation vtteams no longer lists cannot be compared, so the dialog
says how many were not. It also says when the session listed chats or teams, because the list shows other conversations'
titles and newest messages, and how many calls of its own tools the agent reported (reads, fetches and commands, each call
once, as the agent announces them; vtteams does not see what they read, so the count is a minimum). Nothing is added when
the session has read only the conversation being written to. If what the session has read changes while the dialog is
open, Allow shows the dialog again with the new rows and sends nothing; the next press allows it. The record is kept in
memory per session and is empty in a session restored from history, which the restored-session row already says.

The dialog shows
the recipient's name, the conversation id on a row of its own, the action and the message drawn as it will look (the HTML that goes
out, converted back to Markdown and drawn by the same renderer as a Teams message: emphasis and code styled, no escape
backslashes). Link and image destinations are extracted from the exact outgoing HTML and shown in the preview, even
when their scheme or spelling would otherwise be omitted; unsupported active HTML or a target that cannot be verified
blocks Allow. A label too long for the dialog is wrapped over rows, never cut. Left
selects Allow (the left button), Right selects Reject, Tab goes to the other, Enter confirms and Esc rejects. Allow is
refused when the dialog cannot show its required labels and a usable preview viewport, or until every preview row has
appeared in contiguous successfully displayed frames. The footer counts the covered rows; scroll with Up/Down,
`PgUp`/`PgDn`, `Home`/`End` or the mouse wheel. Jumping to the tail does not count skipped rows. Coverage establishes
that rows were displayed, not that they were read; a layout or content change resets it. A resize or keyboard selection
change invalidates the old layout until a frame is successfully drawn, and both clicking Allow and keyboard confirmation
use the same checks.
ACP permission dialogs separately show the bounded title, tool-call id, supplied name, kind, status, locations, raw
input, content and raw output, plus each option's kind. Unknown, malformed, sanitized, or truncated details, or a screen
too small to show them, block Allow; rejection and cancellation remain possible. `e` edits the draft (the same key as for editing
a message): the Markdown the agent wrote opens in a small editing dialog in your keymap (the message box, and
whether you are prompting or writing a message, are left as they were). Review (Ctrl-S) prepares the write again from your text and
shows the dialog once more (Reject is selected again, and the confirmation pause starts over), so an edited write is never
sent unseen; Back (Esc) returns to the agent's draft. The agent is told that you edited it and what was actually sent. A dispatched
write is never retried automatically; an unknown delivery result remains visible to the user. Duplicate checks match
either the validated request or the rendered operation (ignoring generated code-card IDs) while a write is in flight
and after ambiguous delivery, including across ACP sessions and session replacement. They do not detect every semantically
equivalent rewrite. At most 128 writes can be dispatched at once across all sessions, and the gate permits at most 128
active writes and retains up to 512 ambiguous fingerprint keys without eviction, normally two per write. When the
uncertainty limit is reached, later writes are blocked. These safeguards are in memory and reset on application restart;
inspect the conversation before restarting or retrying.
Each assistant transcript retains at most 2,000 rows and 1 MiB of text, and at most 10,000 turn timestamps are kept per
session. Temporary chat state created for watches is removed when no longer needed and safe to discard.

There is one shared editor widget, but separate state behind it. While prompting it is only that session's prompt; the
prompt is sent with the same keys as a Teams message (your keymap and the `enter` setting decide whether Enter or
Shift-Enter sends, and `Ctrl-s` always does), but it goes to ACP and never sends a Teams message. `Ctrl-g` saves the
prompt and brings back the message, and the other way round, so neither is lost. The prompt box is the same size as a message
box: one line to begin with, growing with what is typed up to a third of the pane, and on a short terminal giving way
first so the transcript always keeps its three rows.
With the assistant enabled, each chat's message box is separately parked by chat id and holds its text, edit (including
an in-flight save), reply target, and next-post subject. Opening a different chat while prompting ends the prompt (it is
kept for when the chat is prompted again) and shows that chat's own box. Delayed send and edit results update their
originating chat box rather than whichever box is visible.

The assistant settings use the normal precedence: command-line flag, `VTTEAMS_*` environment variable, `config.toml`,
then default. `vtteams config` displays the resolved values and sources. The assistant remains off in demo and dump runs
even if the setting requests `on`.

## ACP and MCP: what the agents do

What vtteams relies on in ACP (the protocol it speaks to the agent) and MCP (the protocol the agent speaks to vtteams's
Teams tools), and what was found out about each. Facts are stated as found against the Claude adapter
(`@agentclientprotocol/claude-agent-acp`, running Claude Code 2.1.331) unless another agent is named; anything not
observed is marked *(unverified)*.

### Sessions and what the agent keeps

- The agent owns the conversation. The Claude adapter writes each session as a plaintext JSONL file in
  `~/.claude/projects/<working directory, encoded>/<session id>.jsonl`, mode `0600`. It includes the text of every tool
  result, so it holds Teams message text. vtteams neither encrypts nor deletes these files.
- The adapter advertises `loadSession` and `sessionCapabilities` for `list`, `resume`, `delete`, `close`,
  `additionalDirectories` and `systemPrompt` (its mode list names `override`; whether `append` works is *(unverified)*).
  A session capability is an empty object (`"close": {}`), not `true`: read it as present. Every session the adapter
  holds starts its own Claude Code process (the adapter's comment: starting the CLI takes most of the load time), about
  200 MB each on a Windows machine, plus one process for each MCP server given to the session. It has no limit or idle
  timeout of its own. In its source, `session/close` ends that process and keeps the saved conversation, so the
  session can be loaded again *(unverified: not yet watched in a live run)*.
- `session/load` replays the history as `session/update` notifications and answers a few seconds later: one
  `user_message_chunk` per prompt (the whole prompt, including anything vtteams put in front of it), then the
  `tool_call` and `tool_call_update` of each call, then one `agent_message_chunk` with the final reply and a `messageId`.
  A replay carries no stop reasons, and no thought rows were seen. A history of more than one exchange replays in the same
  pattern *(unverified: only a single exchange was loaded)*. `session/resume` restores context without replaying and is
  not used.
- The restore design is in the Assistant section ("Restoring tabs"). Run the ignored test
  `real_agent_load_replays_an_earlier_session` (its doc comment lists the three environment variables) to check a real
  agent through vtteams's own code.

### Settings the agent exposes

- `session/new` and `session/load` answer with `configOptions`; `session/set_config_option {sessionId, configId, value}`
  changes one and answers with the options as they now stand. ACP files them by `category`: `model` and `thought_level`.
  The Claude adapter's ids are `model` and `effort`. It resolves aliases such as `opus` itself, and the effort levels on
  offer depend on the model, so vtteams asks for the model first.

### Updates vtteams reads

- Drawn: `agent_message_chunk`, `agent_thought_chunk`, `tool_call` and `tool_call_update` (one transcript row per call,
  updated in place), and during a replay `user_message_chunk`. Logged by name only: `available_commands_update`,
  `session_info_update`, `usage_update`, `plan`, `current_mode_update`, `config_option_update`.
- Not used: usage and context-window figures (`usage_update`) are not shown. ACP has no call to compact or edit an agent's
  context; the only ways to add to it are prompt content and, at session creation, `systemPrompt`.

### How the agent sees the Teams tools

- Claude Code lists an MCP server's tools by name only and loads each when the model asks for it (tool search; turned off
  by `ENABLE_TOOL_SEARCH=false`). An agent that is not told to load them answers from the files in its working directory.
- A tool entry in `tools/list` with `"_meta": {"anthropic/alwaysLoad": true}` loads upfront (Claude Code 2.1.285 and
  later; the person configuring the server can override it). vtteams sets it on the read tools (`teams_list_chats`,
  `teams_read_messages`, `teams_search`, `teams_me`, `teams_find_people`, `teams_list_teams`) and not on the write tools, because each upfront
  tool costs context on every turn. Other agents ignore a `_meta` key they do not know. The first prompt of a session also
  tells the agent to load the tools if they are listed by name only.

### MCP protocol revisions

- vtteams's MCP server (`agent/mcp.rs`) answers `initialize` with revision `2025-11-25`, and tolerates the per-request
  `_meta["io.modelcontextprotocol/protocolVersion"]` that Claude Code 2.1.331 also sends (observed value `2026-07-28`).
- Revision `2026-07-28` removes the `initialize` handshake and protocol sessions: every request carries its protocol
  version and client capabilities in `_meta`, and `server/discover` advertises a server's versions and capabilities.
  Results carry a required `resultType` (`complete` or `input_required`), and list results carry `ttlMs` and `cacheScope`.
  `resources/subscribe` and the HTTP GET stream become `subscriptions/listen`. `ping`, `logging/setLevel` and
  `notifications/roots/list_changed` are removed, Logging, Roots and Sampling are deprecated, and
  `notifications/message` is only sent for a request that asked for a log level. Server-initiated requests become
  multi round-trip requests (`input_required`). Tasks move out of the core into the extension
  `io.modelcontextprotocol/tasks`. Source: `https://modelcontextprotocol.io/specification/2026-07-28/changelog`.

### Getting something to the agent that it did not ask for

Nothing is pushed today: the only code that sends a prompt is the person pressing Enter, and a bound chat's polling keeps
vtteams's copy of the chat current without telling the agent. The options looked at:

- **A prompt from vtteams.** Possible (the adapter advertises `promptQueueing`), but it puts text written by other people in
  the channel that carries the user's authority, and it starts a turn for each message. Not done.
- **A blocking tool the agent calls** (built: `teams_wait_for_messages`, see "Watching a conversation" below; a bounded wait that returns new messages as a
  tool result). The traffic arrives as data, and "watch this chat" is an instruction from the person. Claude Code's limits
  allow it: a stdio call may be idle for 30 minutes by default (`CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT`, and progress
  notifications reset it), the hard limit is about 28 hours (`MCP_TOOL_TIMEOUT`, or `timeout` in a server's entry), and
  a call still running after two minutes is moved to a background task whose result arrives as a task notification
  (`CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS`, `0` turns it off). That backgrounding is documented as not applying in
  non-interactive mode unless `CLAUDE_AUTO_BACKGROUND_TASKS=1`; whether a session run by the adapter counts as
  non-interactive is *(unverified)*.
- **MCP tasks** (`io.modelcontextprotocol/tasks`, Claude Code 2.1.304 and later, protocol `2026-07-28`, stdio included). A
  request that can become a task carries `extensions: {"io.modelcontextprotocol/tasks": {}}` in its client capabilities. The
  server answers `tools/call` with `resultType: "task"`, a `taskId` (at most 128 printable ASCII characters), a `status`
  (`working`, `input_required`, `completed`, `failed`, `cancelled`) and `pollIntervalMs`. Claude Code then calls `tasks/get`
  at that interval (clamped to 250–30,000 ms), hands the `result` of a completed task to the model, answers
  `input_required` through `tasks/update`, and sends `tasks/cancel` when the task is stopped. `tasks/result`, `tasks/list`
  and `notifications/tasks` are not used. Using it means serving `2026-07-28` in full (`server/discover`, `resultType`,
  `ttlMs` and `cacheScope`, `tasks/get`). Claude Code may skip asking a stdio server about the newer revision for 7 days
  when `MCP_PROTOCOL_NEGOTIATION` is unset, so a trial can look stuck. Whether a finished task wakes an idle session or waits
  for the next turn is *(unverified)*.
- **Standard MCP notifications.** `notifications/resources/updated`, `resources/subscribe` and `subscriptions/listen` are
  present in Claude Code's client. What it does with a resource update (refresh data, or show it to the model, or start a
  turn) is *(unverified)*; a `list_changed` notification refreshes the tool list.
- **Channels** (`experimental['claude/channel']`, `notifications/claude/channel` with `content` and `meta`; the event reaches
  the model as `<channel source="…">` and is delivered with the next turn). Not usable here: it needs the `--channels` flag or
  `--dangerously-load-development-channels`, which Claude Code ignores through `-p` and the Agent SDK, and a custom
  channel is not on Anthropic's allowlist; a server that negotiates `2026-07-28` is not registered as a channel (the
  workaround is `MCP_PROTOCOL_NEGOTIATION=legacy` for every server); it is a research preview; it is specific to Claude Code;
  and the reference calls an ungated channel a prompt injection vector, which Teams messages from other people would be.
  Sources: `https://code.claude.com/docs/en/channels`, `/channels-reference` and `/mcp`.

The chosen order: load the read tools upfront (done), then the blocking watch tool (done), then an experiment on whether a
task or background notification wakes an idle session, and only then the upgrade to `2026-07-28` for tasks.

### Watching a conversation (`teams_wait_for_messages`)

The tool holds the agent's MCP request open and answers it later, so the agent can follow a chat for as long as it keeps
calling. It is for a person's instruction such as "watch this chat and tell me when someone asks about the release"; the
agent loops on it and decides what each message means.

- **Arguments.** `conversation_id` (required); `since`, a cursor from an earlier answer; `timeout_seconds`, 1 to 600
  (default 60); `include_own`, default false. Anything else, or a bad value, is refused before anything is held.
- **What counts as new.** A message created after the cursor, from a person other than the signed-in user, not a system
  notice, not deleted, and delivered (not the local copy of a send in flight). Without `since`, the baseline is the newest
  message already loaded when the call starts, so only what arrives afterwards counts. A conversation that is not loaded yet
  takes the baseline from its first load; messages that arrive before that load are part of the baseline.
- **The answer.** `messages` (the same rows as `teams_read_messages`, oldest first), `cursor`, `timed_out`, `more` and
  `body_truncated`. The cursor is the creation time in milliseconds of the newest message loaded, so the person's own
  messages and system notices are skipped over and never come back. When the new messages do not all fit in one result
  (32 KiB), the cursor stops after the last one returned and `more` is true; calling again with it returns the rest, in
  order. Two messages created in the same millisecond can be missed across such a cut *(unverified in practice)*.
- **A conversation that never loads** before the time is up is an error, not an empty answer: a cursor made from nothing
  would hand the whole history over as new on the next call.
- **Where the answer comes from.** Not a request of its own: the app checks the waiting calls on every tick against the
  messages it already holds. A watched conversation is scheduled for reads at a 15-second interval (`WATCH_POLL`),
  whether or not it is open, a bound chat's or not, and however idle the person is. Connectivity, an in-flight fetch,
  backoff or a service hold-off can delay a read; a push hint can bring one forward. At most 8 calls wait at once.
- **Ending.** A call is answered at once with an error if Teams is signed out, and a waiting call is answered with an error
  when its turn ends (finished, cancelled with Esc) or the agent exits, so nothing is left holding a request.
- **The trace.** Each watch has a number, and its lines in `vtteams.log` can be followed from start to end with
  `grep 'watch #3'` (conversations appear as `id_tag`s, never whole). `info`: `started` (the time allowed, whether it
  continues from a cursor or starts from now, whether own messages count, whether the conversation was loaded and how many
  messages it held, how many watches are waiting); `ended after N ms` with the reason (`K new message(s) of M loaded`, with
  `more to fetch` when cut; `timed out with nothing new`; `Teams is signed out`; `the assistant's turn ended`; `the
  assistant exited`; `the agent session is gone`; `the conversation never loaded`), whether it was answered with an
  error, and `the agent had stopped listening, so nothing was delivered` when the call had been abandoned; and `watch
  refused` with the fixed reason. `debug`: `baseline set from N loaded message(s), M ms after the call`, `reading <id>,
  watched by N call(s)` each time the watch starts a read of a conversation that is due, and every 30 seconds `still
  waiting after N s: conversation loaded (M message(s)), last read K s ago`. Counts, durations and tagged ids only: no
  message text, sender, title or cursor value. The existing `chat …: poll started` and `poll returned N message(s)` lines
  show each read, and `assistant: session … calls tool teams_wait_for_messages` shows the call arriving.
- **Trust.** Messages arrive as the result of a tool the agent called, which it already treats as data. The briefing says to
  pass the cursor back and to stop when the instruction is done. The tool is deferred like the write tools (the agent
  loads it when it is asked to watch).
- **Limits found, not yet exercised live.** Claude Code allows a stdio call to be idle for 30 minutes and the hard limit is
  far longer, so a 10-minute wait is inside it *(unverified with the adapter)*. A call over two minutes may be moved to a
  background task where Claude Code does that *(unverified here)*.

## Where your sign-in and cache are kept

**What is encrypted.** Your stored sign-in (the refresh token, which is what keeps you signed in) and the start-up cache are
encrypted with XChaCha20-Poly1305. The key is one random 256-bit value held in your operating system's credential store:
Windows Credential Manager (kept for this computer and your account only, not roamed), the macOS Keychain, or the Secret
Service on Linux (GNOME Keyring, KWallet). The files carry a fresh random nonce each time they are written, and what each is
for (credentials or cache, which service, which account) is part of what is authenticated, so a file cannot be moved to
another account or purpose and still open. Only the key is in the credential store (those stores allow small entries); the
data is in the files.

**What that protects against, and what it does not.** It protects against someone who gets a *copy of the files*: a stolen
or lost disk, a backup, a roaming profile, a copied settings or cache folder, another account on the same computer. Such a
copy is useless without the key. **It does not protect against another program running as you:** Windows Credential Manager
and an unlocked Secret Service give the key to any process of your account, as they give it everything else they hold (the
macOS Keychain may ask first, but do not count on that). Treat a computer where untrusted programs run as you as not
protected.

**What is not encrypted.** The browser profile (`browser-profile/`) of the Teams web mode holds Microsoft single-sign-on
cookies for Teams and is **not yet protected**: anyone who copies that folder can sign in as you to Teams web until the cookies
expire or you run `vtteams logout`. The log (`vtteams.log`) holds counts, timings and error text but no message text or names
(see [Logging](#logging)) and is not encrypted. Images you opened are plain PNG files for a day.

**Sign-in browser shutdown.** The Teams sign-in browser has an unauthenticated loopback debugging port. At exit vtteams
requests termination of the browser children it owns without waiting for sign-in workers or child completion. This is
best effort: process creation already in progress cannot be cancelled and the operating system can reject termination,
so a browser and its debugging port may remain open. Do not use Teams web sign-in on a shared computer.

**Renewing in the background.** When Microsoft refuses the stored Teams sign-in (it lasts a day), vtteams opens its private
browser profile headless and lets Teams' own single sign-on renew it. The whole attempt has 30 seconds, counted from its
start and shared by everything it does: starting the browser, looking at the page, and trying each token found there against
Microsoft (closing the browser afterwards takes at most 3 seconds more). It gives up sooner when it is clear it cannot work:
when the page stays at the Microsoft sign-in page for six looks in a row (a second apart), and when every token the page holds
has been refused and the page has not changed for 10 seconds. While it runs every request waits for it, and the bottom line
says "Renewing the Teams sign-in in the background"; if it fails, the sign-in popup opens and F6 signs in again. After a
failure the next background attempt waits 5 minutes. With `--log debug` the log says how long each part took.

**If there is no credential store.** With `credentials = auto` (the default) or `keychain`, vtteams needs the store. If it
cannot be used (a Linux server or container with no desktop session and so no Secret Service, a locked or missing keyring),
vtteams **stops at start-up, saying what failed, and writes nothing**; it will not quietly fall back to readable text. You
choose to: make the store work (on Linux, a running Secret Service such as `gnome-keyring-daemon` on a session D-Bus), or opt in
to a plain file with `credentials = "file"` (or `--credentials file`, or `VTTEAMS_CREDENTIALS=file`). `file` keeps
`token.json` / `teams-session.json` as readable text, readable by anything running as you and by anyone with a copy of the
folder (on Unix with mode 0600 in a 0700 folder). It is logged as a warning at every start and noted by `vtteams config`.
Switching between the two never converts a sign-in: you sign in again. A readable file left behind after switching back
to `keychain` is not used, and vtteams says at start-up that it is there, so you can delete it (`vtteams logout` does).

A sign-in whose key is not in the store (the settings folder copied from another computer, or the key deleted) is not
opened, and the message says so: run `vtteams logout` and sign in again.

**The cache** (`cache = on`, the default) is what lets the chat list and the Teams tab appear at once at start-up, marked
`cached`, while Teams is asked for the real ones, which then replace them. It holds, for chats: the id, kind, title, the people
in it (names and ids, which the titles and the presence marks need), when it last changed, your read marker, whether it is a
favourite and where, for a group chat with no name of its own (Teams web) when Teams last said who is in it (so the next
start does not ask about every such chat again; an answer a day old is asked for again), and for the newest message only *when* it was sent, *by whom* (an id) and whether a service posted it (which
is what "unread" is worked out from). For teams: the names, the channels and their flags, their order, which are favourites
and which are unread. It holds **no message text, no preview text, no subject, no attachment name and no link.** It is one file
per service in the cache folder, written in the background at most once a minute after a successful refresh (and once more
when you quit, whatever the gap, so a short session keeps what it learned; neither write happens while the list is still
shorter than the cache the session started from, which the first read after a start is, until the list has caught up or a
minute has passed), and thrown away
(and the normal start used) when it is older than seven days, from another version or account, damaged, or when the key store
cannot be read; this never stops vtteams starting. It is never written as readable text, so it needs the key: with
`credentials = file` it is only kept if the credential store works anyway, otherwise there is none. `cache = off` turns it
off and deletes it. It is not used or written by `--demo` or `--dump`.

**`vtteams logout`** deletes both stored sign-ins (encrypted and plain), the encryption key from the credential store, the
cache, and the browser profile, carries on past any failure and reports every one together.

## Typing new lines

Some terminals cannot tell `Shift-Enter` or `Ctrl-Enter` from `Enter` (a plain terminal sends the same
byte for all three; Windows Terminal locally, and kitty, WezTerm, foot, Ghostty, iTerm2 and other terminals that speak the
kitty keyboard protocol, which vtteams asks for, can, over SSH too). `Ctrl-j` (new line) and `Ctrl-s` (send) work everywhere,
and `Alt-Enter` works in most terminals. `Ctrl` together with `Alt` types the character (that is how Windows reports
AltGr), so `Ctrl+Alt+S` does not send. A newline is added inside an open code block either way. If you would rather
have `Enter` add a line and `Shift-Enter`/`Ctrl-Enter`/`Ctrl-s` send, set `enter = "newline"` (`--enter newline`,
`VTTEAMS_ENTER`). `Ctrl-v` is usually your terminal's own paste (which vtteams
receives as pasted text); the key itself is handled when the terminal passes it on.

## Tables

A Markdown table keeps the alignment of its columns: `---:` right-aligns a column, `:-:` centres it and `:--` aligns it
left, in the cells and when the message is sent and read back. A column header is always drawn centred. Each cell has a space of padding on both sides, as in the Markdown source. The alignment
is read from the header cells' `text-align` style or `align` attribute, so a table that Teams stores without them comes
back left-aligned. A table inside a quote is not aligned.

## Links

A footnote shows the whole address, wrapped over as many rows as it needs, and clicking any of its rows opens all of it. Links are also marked as terminal hyperlinks (OSC 8), so Ctrl-click in Windows Terminal, iTerm2, kitty, WezTerm or a VTE terminal opens the whole address, even from a label a sender's client shortened with "…" (`hyperlinks = "off"` if your terminal prints them as stray characters). A shortened label is marked only when the host and port it shows are the real ones, with or without a scheme. A label cut off in the middle of a host is not a hyperlink; the footnote still shows the address.

## People, presence and your own status

- **Who is around** (Teams web): a coloured circle as Teams draws it (🟢 available, 🔴 busy, ⛔ do not disturb, 🟡 away or
  back soon, ⚪ offline, 🟣 out of office) in front of the name of each 1:1 chat, and in the conversation's header with its words. A
  one-column `●` instead if your font draws emoji badly (`presence = "dot"`), or none (`presence = "off"`).
- **Last seen** (Teams web): when the service says when someone was last active, the header adds it after their status
  in the same dim colour as a message time: `Away · last seen 25 min ago`, in minutes under an hour, then hours up to two
  days, then days, and "over a year ago" past a year. It is shown for someone who is away, back soon, idle or offline
  (busy and idle counts) and not for someone who is available, busy or in do-not-disturb, whose time is only the last
  thing they did and would read as if they had left. Less than a minute ago shows nothing. It is a snapshot from the last
  presence poll (about a minute), counted from the clock when the header is drawn.
- **Status messages and out of office** (Teams web): above the message box, a banner of up to two rows says what the
  people in the open 1:1, group or meeting chat have put up: a status message as `Name: words` in grey italics, and an
  out-of-office notice as `Name is out of office until <time>: words` in red (the time is local, with the day when it is
  not today). Out-of-office notices come first, then `+N more` when there are more than two. A note whose time is up
  leaves by itself; your own notes and anything in a channel are not shown. It is plain text, never a link, and
  `presence = "off"` hides it (and stops asking). Whether the Teams client shows a note to people who are not in your
  chat, and when exactly it does, is not known; this shows them to people of the chat you have open.
- **Who is in a group or meeting** (Teams web): the header of a group or meeting chat lists the other people in a muted
  line under the name, as many as fit, then `+N more` and how many people the chat has.
- **Your own status** (Teams web): while vtteams runs it tells Teams whether you are at the keyboard, so you show as
  available to other people and as away when you are idle, as the Teams app does (your own status is in the header).
  `F9` or `:status` opens a small dialog to choose Available, Busy, Do not disturb, Be right back, Appear away or Appear
  offline, or to reset it (`:status busy`, `:status reset`). The dialog's last row, or `a`, steps how long without a key before you show as away through 5, 10, 15, 30, 60 minutes and never, for the session.
  To keep it, set `away_after` (minutes, default 5, or `never` to be reported as at the keyboard all the time;
  `:status away-after 20` also changes it for the session), and `activity = "off"` stops vtteams reporting at all (it then does not make you appear
  online). Only keys pressed in vtteams count as being around.
- **A bell for new messages** (`bell = "background"` or `"always"`, off by default): a message from someone else, in the open
  chat or any other, rings the terminal's bell, which most terminals turn into a sound or a flashing tab or taskbar entry.
  `background` rings only while the terminal is behind other windows (it needs a terminal that reports focus: Windows
  Terminal, kitty, WezTerm, iTerm2 and xterm do). A burst of messages rings once.

## Teams and channels

With the Teams web backend the heading of the left pane has two tabs, `CHATS` and `TEAMS`, each with a count and, when
something is unread, a `●` and how many; the one showing is highlighted. `Alt-1` / `Alt-2` (standard keymap), `gt` / `gT`
(vim keymap), a click on a tab, or `:chats` and `:teams` switch. A service that cannot list teams has no tab and none of
these keys does anything.

The TEAMS tab starts with your favourite channels, one row each as `Team › Channel` (a team's General channel reads
`Team › General`), in the order your Teams "Favorites" folder has them, with a bullet when unread and a thin rule below
the last one, as in the chat list. They are not part of the team tree: they do not fold, and `Enter` or `Right` on one
opens the channel and leaves the tree as it was. `F8` (`F` in the vim keymap) hides them or brings them back, and the
`favorites` setting (`top` or `off`) chooses how vtteams starts, exactly as for chats; with none there is no section and
no rule.

Below that is a row for each team and, under an open team, each channel: its General channel, then the pinned
ones, then the others you have chosen to see, then a dim `+N more channels` row that shows the rest (hidden and archived
ones) when opened. Teams are in the order the service gives them, and archived teams are not listed at all. A team shows
`muted` if you muted it and a bullet and a count when channels in it are unread; a channel shows `private` or `shared`, a
bullet when unread, and is dimmed when archived or muted. Every team starts closed except the one holding the channel you
have open, and how you fold them lasts for the session. Typing (or `/` in the vim keymap) filters by team and channel
name, and a favourite by its `Team › Channel` text; a team with a match opens by itself while the filter is on, and a
match among the favourites opens nothing.

A team list is large (a person in dozens of teams gets megabytes), so it is asked for the first time you show the tab,
then every 10 minutes while the tab is in front and every 30 minutes otherwise; `F5` / `:refresh` asks at once while the
tab is showing. What is unread in a channel stays fresh without that: the conversation list vtteams already polls says so.
A failure is shown once and does not stop anything else, and a service that says the account has no teams removes the tab.

A channel opens like a chat (`Enter` or `Right` on it), with the title `Team › Channel`. Its messages are one feed with posts
and replies in the order they were sent: a post with a title shows it in bold under the sender's name, and a reply has a
dim line above its text saying `↳ reply to <sender>: <start of the post>`, or `↳ reply in a thread` when the post is
further back than what is loaded. Reading, scrolling back, searching and reacting work as in a chat, and an open channel is
marked read here and on the service.

**Posting to a channel.** What you write in an open channel's message box is posted as a new post, with the same keys as
in a chat (`Enter`, or `Ctrl-s`, or in the vim keymap `Enter` in normal mode, as the `enter` setting and the keymap say).
Everyone in the channel sees it, so **the first post or reply to each channel in a session asks first**: the status line
reads `Post to Team › Channel? Everyone in the channel will see it. Press Enter again to post.`, nothing is sent and what
you typed stays; send again as the very next key, not sooner than 0.4 seconds after the question appeared and within ten
seconds of it, and it is posted (a key held down, or repeating, is not an answer: the status line says it came too
quickly and the question stays asked). Any other key, a mouse click or movement, a paste, or waiting too long drops the
question and the next send asks again. After one post or reply to a channel it is not asked about again for that channel
until vtteams is started again.

- **A title.** `:subject <text>` gives the *next* post a title (up to 200 characters, one line); a `SUBJECT: <text>` pill
  on the message box's border shows it. `:subject` alone shows it, `:subject -` clears it, and `Esc` in an *empty* box
  clears it too (with text in the box `Esc` leaves the title where it is, as it leaves the text: a title is a draft). A
  title is used by the next post only, comes back with the text if the service refuses the post, and is dropped when you
  open another conversation. A reply has no title: `:subject` is refused while replying, and replying is refused while a
  title is set (`:subject -` first).
- **Reply in a thread.** `Ctrl-r` (standard keymap) or `r` (vim, in the conversation) on any post or reply in the channel
  marks that post's thread as where the next message goes; the box shows a `REPLYING IN THREAD` pill with the post's title
  or its sender. Nothing is quoted or pre-filled. `Esc`, opening another conversation or starting an edit cancels it. An
  event, a deleted message and a message still being sent cannot be replied to.
- **Edit.** `F4` (or `e` in the vim keymap, or `Up` in an empty box in the standard keymap) edits one of **your own
  posts**; the box shows `EDITING` and `SUBJECT kept`, because the service drops a post's title when an edit does not
  repeat it, so vtteams repeats it. **Editing a reply in a channel is not supported yet** (the request for it has not been
  tried) and says so. There is no delete.
- **If it fails.** A post the service refuses (a 4xx, throttling) gives its text, title and reply target back in the box.
  One that may have been delivered (the connection dropped, a 5xx) stays in the conversation as `not confirmed ... check
  the chat before sending again` and is not put back, so it is not sent twice by habit.
- **Mentions.** Typing `@` in the box of a channel offers **only the people who have posted in that channel** (in the
  messages vtteams has loaded, most recent poster first; not you, and not someone who only appears in an event or a
  deleted message), because the service gives no list of a channel's members. Tab or Enter chooses one, and the name
  becomes a real mention in a new post, in a reply and when you edit a post. Anyone else can be typed, but is sent as the
  plain text you typed, and so is anyone the list does not offer, such as someone who posted only before the messages
  loaded here. `@channel` and `@team` are not offered. Files and pictures cannot be attached.
- A service that cannot post to channels (not the Teams web backend) keeps the old behaviour: sending, replying and
  editing in a channel say so and send nothing, and the message box says so too.

Channels are shown as favourites as Teams has them, but cannot be made or taken off here yet (`f` says so).

## Searching a chat

`Ctrl-f` (standard keymap, from the conversation or the message box) or `/` (vim keymap, in the conversation) opens a
search of the open chat's messages; `:search <text>` opens it with the text already in. While you type, the list shows the
messages already loaded that contain the text (any case), newest first, and nothing is sent anywhere. `Enter` asks the
service about the whole chat (Teams web; the text is searched as one phrase, and a double quote or backslash in it counts as a
space): its hits come first, in the order it ranks them (not promised to be by date, so each
row shows when the message was sent), then loaded messages it did not give. The line under the text says how many of each.
`Down` past the last row loads the next page when there is one. `Enter` again opens the selected hit: the conversation
selects that message and scrolls to it, fetching older pages first if it is further back than what is loaded. `n`/`N` (vim)
or `F3`/`Shift-F3` then step to the next and previous hit, wrapping round. `Esc` closes the popup. A service that cannot
search (Graph) gets the loaded messages only, and the popup says so; a message sent a moment ago may not be found on the
service yet, but the loaded messages always are.

**Searching a whole team.** In a channel (Teams web), the popup is titled `Search Team › Channel` and `Tab` switches it to
`Search all of Team`, which asks the service about every channel of the team at once (the open one first, archived ones
included, at most 50; a team with more says so under the text) and back again with `Tab`. Switching starts the list over:
`Enter` asks, and while you type the list is still the open channel's loaded messages. In the team search each row also
shows the `#channel` the hit is in. `Enter` on a hit in another channel opens that channel (as the teams list does; the
left pane keeps its tab) and goes to the message, fetching older pages as it must; `n`/`N` or `F3`/`Shift-F3` step across
channels the same way. In the standard keymap `Ctrl-f` also works from the teams list while a channel is open (the vim
keymap's `/` there still filters the list). `:search <text>` always searches the channel alone. In a chat, or where the
service cannot search several conversations, there is no `Tab` and nothing changes.

## Pictures

With `images = "auto"` (the default) a picture is drawn with the terminal's own graphics when the terminal has them,
and as block art (below) when it does not. The protocols, and the terminals vtteams knows to speak them:

| Protocol | Terminals | Chosen when |
|----------|-----------|-------------|
| Sixel | Windows Terminal (1.22 and later), foot, xterm (started with `-ti vt340`), mlterm, WezTerm and others | the terminal lists Sixel in its device attributes, or `WT_SESSION` / `TERM=foot` name it |
| Kitty graphics | kitty, Ghostty, WezTerm | `TERM=xterm-kitty`, `KITTY_WINDOW_ID`, `TERM_PROGRAM=ghostty` or `WezTerm`, and the terminal answers the protocol's query |
| iTerm2 inline images | iTerm2 | `TERM_PROGRAM=iTerm.app` or `ITERM_SESSION_ID` |

These pairings come from the terminals' own documentation, and the code is tested against recorded replies and a decoder of its own output, not against the terminals themselves: please report what you see. How the choice is made: the environment names the terminal (the variables above), and when it is not obvious, or to
confirm it, vtteams asks the terminal once at start-up, before the first key is read, for its device attributes and the
size of a character cell in pixels (and, for terminals that say they are kitty-like, whether it speaks Kitty
graphics). It waits at most 0.3 seconds. The answers are read by a strict parser that accepts only a few exact
numeric replies and drops everything else (what a terminal sends back arrives as if typed, so it is never trusted
beyond a number). A terminal that does not answer is taken at the environment's word when that names a protocol. Inside
tmux or screen nothing is drawn with graphics, because those do not pass pictures on unless set up to; name a protocol
in `images` to try it there anyway. `--dump` and anything that is not a terminal never ask and never draw graphics.

A picture is drawn with graphics while any of it is on screen, and **a picture that is partly scrolled out is cut at the
edge, not given up**: the rows that are inside stay hi-res. It is cut at the transcript's edge only. The two labels the
transcript draws over its first and last row ("↑ gg loads older messages", "↓ G latest") do not cut it: the picture is
drawn under them and only the cells that hold the label's text show the label, written over the picture afterwards (for
Sixel and iTerm2, which put pixels into the cells; Kitty draws the picture under the text, so nothing is written). The
text shows on top of the picture, and the rest of the row stays hi-res. It is block art while it is not encoded yet (that happens on a
thread of its own, so typing never waits for it), and for as long as a popup or the list of people to mention is open,
which would otherwise show the picture through them. How a cut is made depends on the protocol, and nothing is encoded
again for it:

- **Sixel** is drawn in bands of six pixel rows, so the stream is the header (with its height changed) and just the bands
  that lie wholly inside; a cut leaves up to five rows of the picture's edge blank inside the cell at the cut, and the
  part cut at the top sits up to five pixels higher than it would uncut. A cut picture is written again each time the
  cut changes (every line it scrolls), a part of what the whole picture costs: about 108 KB for a 444x438 photograph, 78 KB
  for its top three quarters, 27 KB for its bottom quarter, at a microsecond a slice to make.
- **Kitty graphics** crops to the pixel row with a source rectangle on the placement (`x`, `y`, `w`, `h`), and moving or
  cutting it again sends nothing: the picture's data stays in the terminal. It is placed under the text (`z=-1`), so the
  label and everything else drawn over it is simply the screen's own text.
- **iTerm2** has no crop, so a partly visible picture there is block art until it is whole.

A picture that has not moved or been cut differently is drawn once and left alone, so a still screen writes nothing.
Pictures are made at the size of the space they take on the screen, never larger than the original and never more than
1600 pixels on a side.

To draw a picture with graphics vtteams has to know how many pixels a character cell is. In order: what you set with
`cell_pixels = "10x20"` (or `--cell-pixels 10x20`: the width and height of one cell in pixels, which the font and the
display's scaling decide), the pixel size of the window where the system gives it (not Windows), and what the terminal
answers to the questions asked at start-up. A program on Windows has no way of its own to read the size of a terminal's
cells, so in **Windows Terminal**, when none of those says, vtteams **assumes 9x18** and says so in the log (`pictures:
... ASSUMPTION ...`) and in `vtteams config`. That size is a little smaller than Windows Terminal's default font gives
on purpose: a picture drawn for cells smaller than the real ones leaves some blank space round it, while one drawn for
larger ones would cover the text beside it. **If pictures look the wrong size, set `cell_pixels` to your font's cell
size** (at 100 % scaling Cascadia Mono at 12 pt is about 9x19; at 125 % about 12x23; at 150 % about 14x28). In any other
terminal that gives no size, pictures stay block art, with a note in the log (`cell size unknown`). A size taken from the
system is read again when the window changes size; one from the terminal's answer, from an assumption or from you is
not, so restart after changing the font size.

An assumption is made only where a reply cannot say otherwise: an answer from the terminal, or `cell_pixels`, always
wins, and a terminal that answers the device-attributes question without listing Sixel gets block art.

**If a terminal is not detected, or pictures are the wrong size**, run `vtteams --terminal-report` in it. It asks the
same questions as start-up (then a few more, one at a time) and prints what the environment said, each question sent,
every byte that came back (escaped: `\x1b` is ESC, and nothing from the terminal is ever printed raw), how long the wait
took, which bytes the strict reader kept and which it dropped, on Windows the key events the console handed over, and the
decision with its reason. Paste its output into a report. It never starts the program's screen and puts the terminal's
settings back before it prints.

`How long a picture takes to appear is in the log at `--log debug` (times only, no content): `picture #N: wanted by the
frame ...`, `handed to a worker`, `encoding began on its own thread, X ms after ...`, `encoding result received by the
app`, `in the plan of a frame`, and `written to the terminal: B bytes took X ms to hand over`, each with the time since
the step before and since the picture was decoded. Encoding runs on a thread of its own, so it never waits behind
network calls, and the loop looks again every 10 ms while one is under way. A Sixel is a few hundred kilobytes, and
what a terminal does with them is slow compared with the encoding, so a picture is made with fewer colours (256, 128, 64,
32) until its Sixel is under 128 KiB; on Windows it is handed to the console in one write.

`:images <choice>` changes it while running (`auto`, `sixel`, `kitty`, `iterm`, or one of the art modes) and `I` steps
through them (graphics first when the terminal has them). Opening a full-size picture (`o`, `Ctrl-o`, a click) is unchanged.

**Trying the protocols by hand**, to see what your terminal does with them without the whole program:

```
cargo test --release write_sample_pictures -- --ignored --nocapture
```

writes three files and names them (in the temporary directory, `vtteams-graphics-samples`): `sample.sixel`,
`sample.kitty` and `sample.iterm`, each a picture of a colour wheel, and `sample-sixel-decoded.png`, what the Sixel says,
for comparison. Show the one for your terminal's protocol (`cat FILE` in a Unix shell, `Get-Content -Raw FILE` in PowerShell,
`type FILE` in cmd.exe: the files are plain ASCII). The picture appears at the cursor. If it does, `images = "auto"`
should work for you; if it shows as garbage text, your terminal lacks that protocol.

### Image modes

Block art is what a picture is when graphics are not used (and what a picture is while it is not whole on screen). It
is drawn from block characters. The default, `blocks`, uses glyphs every font has. `sextant` and
`octant` (the characters added in Unicode 16) show finer detail, especially small text, but only in a font that draws
them; where it does not, each such character shows as a box with a question mark. Try them with `I` (or
`:images octant`), and set `images = "octant"` in the settings file once they look right. `ascii` and `off` are also
available, and `--images <mode>` sets the starting mode.

Pictures are drawn to be made out, not read: whatever its shape, a picture takes about a thousand cells (a square
one is about 45 columns by 22 rows; a wide strip is up to 110 columns and a few rows; a tall screenshot is narrower and
up to 28 rows), and never more than the pane is wide. To see one properly, press `o` (vim keys) or `Ctrl-o` (standard
keys) on its message, or click it: the full-size picture opens in your browser.

### Saving pictures and files

`Ctrl-s` (standard keys) or `s` (vim keys) on a selected message, or `:files`, lists its pictures (in the order they
appear) and then its attached files. `Up`/`Down` (or `j`/`k`, or `1`-`9`) choose one; `Enter` saves it, `c` copies a
picture to the clipboard, `o` opens it, `Esc` closes the list. A message with nothing to save says so instead.

- **What is fetched** is the file as the service stores it, not the picture as drawn, at most 100 MB and within 5
  minutes. vtteams fetches it by the same rules as pictures on the screen: only from the service's own hosts, with the
  service's own credential. A picture you have loaded with `L` / `Ctrl-l` is fetched even if it is from outside your
  organisation. For any other file whose organisation is another, or is not said, the list comes back on that one file
  with a warning: `Enter` (or `c`) pressed there fetches it anyway, and `Esc` leaves it, so the next attempt asks again.
- **Where it goes:** your Downloads folder: `%USERPROFILE%\Downloads` on Windows (a Downloads folder moved elsewhere in
  its properties is not followed), `~/Downloads` on macOS, and on Linux `XDG_DOWNLOAD_DIR`, else the folder
  `~/.config/user-dirs.dirs` names, else `~/Downloads`. vtteams creates it if it does not exist.
- **The name** is the one the service gave the file, else the attachment's name, else `picture N`, made safe to save:
  only its last part (no folders), with control characters, `<>:"/\|?*` and leading or trailing dots and spaces taken
  out, a name Windows keeps for devices (`CON`, `NUL`, `COM1` ...) prefixed with `_`, and at most 120 characters with the
  extension kept. A name with no extension gets the one its bytes call for (`.png`, `.jpg`, `.gif`, `.webp`).
- **Nothing is written over:** a name already taken gets ` (1)`, ` (2)` ... before its extension, and the file is created
  new, so one that appears meanwhile is not replaced either.
- **Over SSH** the file is saved on the machine vtteams runs on, and the status line says so. A picture cannot be copied
  then: the clipboard vtteams can reach is that machine's, and a terminal's clipboard (OSC 52) takes only text.

### Sending pictures and files

With the Teams web backend a chat message can carry pictures shown in it, as a picture pasted into Teams is, and files
attached to it, as Teams' paperclip attaches them. Each is a chip on the box's bottom border: `pasted picture N.png` for
a picture, the file's name for a file, with its size.

- **A picture:** `Alt-V` in the message box (either keymap) attaches the picture data on the clipboard (a screenshot, a
  browser's "Copy image"), as a PNG. When the clipboard holds a picture and no text, `Ctrl-V` in the standard keymap and
  `p` or `P` in vim's normal mode attach it too.
- **A file:** `:attach <path>` attaches one file. A name that is not absolute is from your home folder, never from the
  folder vtteams was started in: `:attach Documents/report.pdf`, `:attach ~/report.pdf` and
  `:attach C:\Users\me\Documents\report.pdf` are the same file. Quotes around the name are allowed, and spaces in it need
  none. `Tab` completes the name: one match is completed whole (a folder with a separator after it), several are
  completed as far as they agree and listed in the status line, and names starting with `.` are offered only when you
  type the `.`.
- **Other ways in for files:** pasting the paths of existing files into the message box (Explorer's "Copy as path", or
  dragging files onto the terminal) attaches them instead of typing the paths. A paste counts only when it is nothing
  but absolute paths, one per line or each in quotes, and every one of them is an existing file; anything else is
  typed as text, so a sentence that mentions a path stays a sentence. The tail of a web address (`//host/page`, what
  follows `http:` when a link arrives in two pieces) is never a path. A file on another computer (`\\server\share\x`)
  is waited for 2 seconds; no answer by then is "not a file". Files copied in a file manager attach with
  `Alt-V`, or with `Ctrl-V` or `p` when no text is copied.
- **A picture file is a file:** a `.png` attached with `:attach`, a pasted path or a copy in a file manager is sent as a
  file, with a preview, as Teams sends one attached with its paperclip. Only picture data on the clipboard is shown in
  the message as a picture.

Windows Terminal keeps `Ctrl-V` as its own paste key, so vtteams never sees it there, and with no text on the clipboard
the terminal pastes nothing. Use `Alt-V`, or unbind `Ctrl+V` in the terminal's settings.

- **Limits:** at most 8 pictures and files a message; 20 MB for a picture and 100 MB for a file, vtteams's own limits
  (the service's are larger). A channel post takes none, and a message being edited cannot gain one. Over SSH the
  clipboard is not read, so only `:attach` and pasted paths work, for files on the machine vtteams runs on.
- **Taking them off:** `Backspace` in an empty box takes the last one off, `:detach` all of them. Each chat keeps its own,
  so switching chats and back finds them still there.
- **Sending:** `Enter` (or whatever sends in your keymap) sends the message with what is attached, with or without text.
  Nothing leaves the machine before that, and a file is read only then. The message shows "picture: ..." or "file: ..."
  until the service has it.
  - A picture is uploaded to Teams' media service, readable by that chat only, and shown after the text.
  - A file is uploaded to your OneDrive, in the "Microsoft Teams Chat Files" folder; a file of the same name already there
    is kept, and the new one is named `<name> 1.<ext>`. Just before the message is sent, everyone else in the chat is
    given edit access to it, as Teams does. In notes to self nobody is. If the service grants the access but names no sharing link, the message goes without one; a link on any other host is refused and nothing is sent.
- **When it fails:** an upload or grant that fails means the message was not sent: the status line says "send failed",
  and the text and the attachments come back to the box (unless you have typed something else there meanwhile). A file
  that had already been uploaded is deleted from your OneDrive again, by the id the upload gave it, so a file of the same
  name that was already there is never touched and sending again does not pile up `README 1.md`, `README 2.md` ... If
  the delete fails, the file stays in "Microsoft Teams Chat Files" and the log says so. After a send whose outcome is
  not known the files are kept, because the message may name them. A picture is held by the media service for that chat
  alone and is not deleted. A
  throttled read of the chat's members is tried again up to twice when Teams asks for a wait of 5 seconds or less. A file deleted or grown past 100 MB since it was attached fails the same way,
  naming it. A send whose answer was lost is "not confirmed", as for any message, and the attachments are not put back,
  since the message may have arrived.
## Clipboard

Copy and cut work in the message box with the keys of the keymap you use (standard: `Ctrl-C` / `Ctrl-X` / `Ctrl-V`;
vim: `y`, `d`, `p`), and on a selected message `Ctrl-C` (standard) or `y` (vim) copies it as Markdown. Where the copy goes
is the `clipboard` setting (`--clipboard`, `VTTEAMS_CLIPBOARD`):

- `auto` (default): this computer's clipboard. Over SSH, or on Linux with no display, and whenever the system
  clipboard cannot be written, vtteams asks your *terminal* to set its clipboard instead (an OSC 52 sequence), which is the
  clipboard of the machine you are sitting at. The status line then says "sent to the terminal's clipboard", because a
  terminal does not confirm it.
- `system`: only this computer's. `osc52`: only the terminal's. Windows Terminal, kitty, WezTerm, iTerm2 and most
  other current terminals accept it (some ask first); inside tmux, set `set -g set-clipboard on`. A copy over about 74
  KB is refused with a message, because terminals drop larger ones without saying so.

Paste (`Ctrl-V`, `p`) reads this computer's clipboard when vtteams runs locally. vtteams never *reads* the terminal's
clipboard: that is a query any program writing to your terminal could make, and would expose whatever you last copied
(a password, say). Over SSH, paste with your terminal's own paste (`Ctrl-Shift-V` in most), which vtteams receives as typed
text, or with `Ctrl-V` to paste the last thing copied inside vtteams.

## Logging

vtteams writes `vtteams.log` in its settings directory (see [Where things are kept](../README.md#where-things-are-kept)). `--log <level>` or `VTTEAMS_LOG` chooses how much: `off`,
`error`, `warn`, `info`, `debug` or `trace`. The default is `trace` in a debug build (`cargo run`) and `info` in a
release build. The level applies to vtteams and its client library; every other crate is held to warnings so the HTTP and
TLS libraries, which log request and response bytes when asked to, never reach the file. The file is rotated at 8 MB in
a debug build and 1 MB otherwise.

What the log shows, from `info` up to `trace`:

- **Every request** (`trace`): operation, method, host, status, time and size. Throttling and server errors are
  warnings.
- **How a read was done** (`debug`): a message page or the chat list read in full or as a change since the last read,
  how many items came back, how many were skipped on purpose and how many could not be read.
- **How an assistant's reply arrived** (`debug`, and `trace` for each chunk): after a turn, how many message and thought chunks came,
  how many bytes, how long after the prompt the first and the last came and the longest wait between two chunks. A reply
  that streams is many chunks over a span of time; one that comes whole is a single chunk at the end. Sizes and times
  only, never the text.
- **Polling** (`debug`): when the chat list and each open chat are polled, how long each took, failures in a row and
  throttling waits; focus changes; images fetched, decoded and fitted, with times.
- **Responsiveness** (`debug`/`trace`): frames slower than 25 ms and keystrokes that took 50 ms or more to reach the
  screen; at `trace` every keystroke's time to the screen.
- **What the services send** (`debug`, then `info`): the first time vtteams sees a kind of object (message, conversation,
  their properties, the answer itself) it records the field names with their JSON types as a baseline; afterwards any
  field or message type it has not seen before in the session is logged at `info`. An item that cannot be read is logged
  at `warn` as its structure with every value masked, the same masking `--record-shapes` uses. Together these show how
  a service has changed and what vtteams does not yet understand.

Records contain no message text, names, subjects, tokens or URLs with their paths and queries, and identifiers appear
only as a short tag (`19:abc..@thread.v2(31)`: first characters, domain, length). The error text a service itself sends
back can mention an identifier, so look through a log before attaching it to an issue.

To watch it while vtteams runs, in another terminal: `Get-Content -Wait -Tail 40 $env:APPDATA\vtteams\vtteams.log` (PowerShell)
or `tail -f ~/.config/vtteams/vtteams.log`. A record looks like this:

```
2026-10-28T14:59:40.064Z DEBUG [main] vtteams::app: chat 19:abc..@thread.v2(31): poll returned 7 message(s) in 162 ms
```

If typing feels slow, run with `--log debug` and look for `slow keystroke`, `slow frame` and `slow loop iteration`
records (the last says how long the program was busy and so not reading keys). At `trace` every keystroke's time from
being read to being on screen is logged; if those are a few milliseconds and typing still feels late, the delay is
outside vtteams, in the terminal. Debug builds run vtteams itself unoptimised, so `cargo run --release` is the fair test of
speed.

Over a slow link (SSH, a laggy remote terminal) vtteams sends each screen update as one write, wrapped in the terminal's
synchronized-update markers where it has them, so the terminal never shows a half-drawn screen, and sends nothing at all
while nothing on the screen changes. The header's colours drift a few times a second and stand still while the terminal is
behind other windows or you have been away. A `slow frame` record says where the time went: `render` is vtteams drawing,
`diff` is working out what changed, `graphics` is preparing pictures and `write` is the one write to the terminal, which
is the part a slow link makes long.

## Showing what a service sends

`--record-shapes DIR` (or `VTTEAMS_RECORD_SHAPES`) writes one JSON file per API exchange into `DIR`: the operation, method,
host, the URL path with identifiers masked, the query keys, the status, and the *structure* of the request and response.
Letters, digits and unusual characters become `a`, `A`, `9` and `x` (punctuation is kept, so an id's format and length
are visible); values under keys that look like secrets are replaced outright; JSON embedded in a string keeps its field
names, and HTML keeps its element and attribute names with every value and run of text masked. Tokens, names and message
text never reach the files, so the directory can be shared to explain how a tenant differs from what vtteams expects.

`vtteams record-web --record-shapes DIR` records what the Teams web app itself sends, for finding out how Teams does
something vtteams does not do yet. It opens vtteams's private browser profile in a visible window on Teams (signed in
already, if vtteams is), and writes one file per request the app's pages, frames and workers make with `fetch` or
`XMLHttpRequest`, until you press `Enter` in the terminal, close the window, or two hours pass. Telemetry and anything
that is not `https` are left out; at most 5,000 exchanges are written. Each file holds the same masked shapes as above,
and also:

- `target` (`page`, `iframe`, `worker`, `service_worker`) and `resource` (`Fetch`, `XHR`, `Other`), and `ms`, the time to
  the answer;
- the request and response header names, their values masked; credential headers (`Authorization`, cookies, anything
  named like a token, a key or a signature) are replaced, showing only the length and, for a bearer token, whom it is
  for (its `aud` and `scp` claims). Values that only say how a body is framed (`Content-Type` without its parameters,
  `Content-Length`, `Content-Range`, `Accept`) are kept;
- a body that is not JSON (a file being uploaded, a picture) as its size and media type only, and a form as its key
  names only;
- a tenant's own name in a SharePoint or storage host masked (`aaaaaaa-aa.sharepoint.com`).

Nothing is sent by the recorder: Teams is used as usual in the window. Quit any vtteams that uses the Teams web sign-in
first, since one that renews its sign-in closes the recording window. While the window is open its debugging port is
reachable by every user of the computer, as during a sign-in. Read the files before sharing them: masking keeps the
length and format of every value.

## Finding out what a service says about its connections

When a request fails with "An existing connection was forcibly closed by the remote host" (a service, or something
between you and it, closed a connection that vtteams was keeping open; vtteams sends a read again on a new connection,
but never a write), the response headers show whether the service says anything about how long a connection lasts.
`--log-headers NAMES` (or `VTTEAMS_LOG_HEADERS`) writes the response headers you name to `vtteams.log`, one `info` line
for every response, so it needs `--log info` or more and is for a diagnostic session, not for leaving on:

```
vtteams --teams --log info --log-headers "connection,keep-alive,via,x-cache,x-msedge-ref"
```

```
2026-11-18T23:19:20.641Z INFO  [vtteams-worker-3] teams_client::headerlog: response headers: GET teams.microsoft.com -> 200 HTTP/1.1: x-cache=CONFIG_NOCACHE, x-msedge-ref=Ref A: 5B2C... Ref B: TEB31EDGE0410 Ref C: 2026-11-18T23:19:20Z, connection=(absent), keep-alive=(absent)
```

`NAMES` is comma-separated and case-insensitive. `*` matches any run of characters (`x-ms*`, `*cache*`) and a leading `!`
excludes (`x-ms*,!x-ms-latency`). A name without `*` that a response lacks is reported as `(absent)`, because a service
that sends no `Keep-Alive` header is itself the answer. Only response headers are read. A header whose name suggests a
credential (`authorization`, `set-cookie`, anything with `token`, `secret`, `password`, `pass`, `session`, `key`, `csrf`,
`jwt`, `sig`, `sas`, `ticket`, `nonce` or `secure` in it, among others) is listed as `name=<withheld>` however it was
selected, so you can see it was sent without seeing it. Other values lose control characters, have addresses (with or
without a host: `/path?code=...` as much as `https://...`), email addresses and GUIDs masked and long opaque words
replaced, and are cut at 200
characters; still look through a log before attaching it to an issue. The push channel's WebSocket is not an ordinary
request and is not covered.

## Rendering one frame (`--dump`)

`--dump` renders one frame off-screen (plain text, or `--ansi` for 24-bit colour) after feeding optional key presses,
which is handy for checking layout without an interactive terminal. `--keys` takes plain characters and `<Name>` for
the others, with `C-`, `S-` and `A-` prefixes for modifiers: `<Enter>`, `<Esc>`, `<Tab>`, `<BS>`, `<Del>`, `<Space>`,
`<Up> <Down> <Left> <Right> <Home> <End> <PgUp> <PgDn>`, `<F1>` to `<F12>`, `<lt>`, and for example `<C-s>`,
`<S-Enter>`, `<C-S-Left>`. The standard keymap is the default, so add `--keymap vim` to feed vim keys.
