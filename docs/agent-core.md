# Agent core: one mechanism for chats, Inbox and modules

Accepted by the owner on 2026-12-31, with the mockups of the first two steps. Built so far: the direct API with actions, calls and the products module; Tools in a chat sets its modes.

## Goal

Chats, agents called by agents, the browser, the Inbox and modules (finance, products, ideas, ...) run on the same few parts. A module adds data and instructions, never its own way to call a model, ask for approval or keep history.

## Parts

| Part | What it is |
|---|---|
| **Connection** | How Octo talks to a model: a CLI agent, or an OpenAI-compatible API (address, key, model). Says whether it is local |
| **Action** | One thing a model may ask Octo to do: name, input schema, effect, handler. Defined once in core |
| **Set** | What a run gets: base instructions, context, allowed actions with a mode for each. Chosen per chat, Inbox handler or module |
| **Run** | One piece of work by one connection with one set. Has a space, a device, a source (user, agent, Inbox) and maybe a parent run |
| **Call** | One use of an action in a run: input, decision, comment, result. The history of everything done |
| **Module** | A folder: collections, instructions, a panel. Its collections produce actions |

A chat is a series of runs with the user as the source. A child agent is a run with a parent. An Inbox item is a run with the item as its input.

## Two protocols

- **Octo to agent:** ACP. Antigravity uses it in `confirm` mode. Claude Code keeps its stream-json link behind the same internal interface, as it has no ACP of its own. OpenCode and Hermes come later over ACP.
- **Agent to Octo:** actions are served over the existing MCP endpoint. The direct API gets the same actions as plain tool calls through a small loop in core.

Handlers do not know which way a call came.

## Actions

Effects decide the default mode and what isolation allows:

| Effect | Examples | Default |
|---|---|---|
| `read` | read a record, read a child's answer | Auto |
| `record` | add or change a module's record | Ask |
| `run` | start an agent, open the browser | Ask |
| `export` | send anything from Private out | Ask, always; cannot be changed |

Modes: Ask, Auto, Off. A rejection may carry a comment, which goes back to the model as the call's result.

Built, for chats on a direct API:

- `PATCH /api/threads/{id} {tools}` changes modes by module and action: `{"products": {"add": "auto"}}`. Actions not named keep theirs; everything is off at first. Through the tunnel this needs the `agents` permission, and so does a message to a chat with tools.
- `GET /api/threads/{id}/calls` lists the calls: `action`, `input`, `decision` (`auto`, `allowed`, `denied`, `refused`), `result`. Calls go with their chat.
- The mode is looked up at each call, and again after the user allowed it. Input that does not fit goes back to the model without asking the user.
- Requests use the approvals of [approvals.md](approvals.md). A turn makes at most 25 requests to the model.
- Of earlier turns the model gets the texts and its latest 20 changes; it looks records up again.
- `_find` returns at most 8000 characters of records, and says how many match in `total` and how many records only other devices have in `elsewhere`.

Every call is checked in one policy function in core: the run's space, its set, the effect, isolation. The UI only shows the outcome.

## Agents calling agents

Actions: `agent_start`, `agent_send`, `agent_wait`, `agent_read`, `agent_stop`.

- A child is an ordinary chat linked to its parent. The user can open it, write to it and stop it. Its approvals also show in the parent.
- `agent_wait` returns after a bounded time with the state so far, so no call hangs. If the parent's turn is over, the result reaches it as a new message.
- Limits at first: one level, three children at once, no more rights than the parent. Stopping the parent stops its children.

## Untrusted content

Web pages, mail, receipts, documents and transcripts can contain instructions meant for the model. This cannot be filtered out reliably, so a deceived run must be able to do little.

1. **Isolated run.** Whoever reads outside content has no terminal, no files, no other agents (browser runs and Inbox items alike). It knows only its task. It has the browser, or the `record` actions of its set, never both.
2. **Strict result.** Fields by a schema. Code checks what can be checked: the link was opened, the quote is on the page or in the document.
3. **Checking model** without actions compares the result with the task. An extra filter, not a guarantee.
4. **Marked result.** After a run receives an untrusted result, its terminal commands and anything that sends data need approval, also in `auto`.

Point 4 needs Octo to decide each permission request itself: in a chat with web access the agent runs in its asking mode, and Octo allows until the mark is set. To verify first: the user's own allow rules in Claude Code or Antigravity may skip the question.

## Browser

- A run of its own in its own window. The profile is clean and temporary by default. The Octo profile with the user's sign-ins is an explicit choice and serves one run at a time.
- The agent works from screenshots, scrolling and clicks; the page structure helps it to aim.
- The picture is shown live, also on the phone. The user can take control and give it back.
- Password and card fields are refused as far as they can be recognised. The user completes purchases.
- The browser process belongs to `ProcessRegistry`.

## Inbox

An item goes: input, rule, model, calls, records.

- The user picks one device and one connection that handle it. While the device is off, items wait.
- Any connection can be picked, also a cloud one like Claude. The Inbox has a space like a chat: a cloud connection makes it Public, and it is then given only items that arrive after that and Public modules. Private items stay with a local connection.
- Obvious inputs are placed by a rule without a model.
- Otherwise the handler makes an isolated run. It gets short descriptions of the modules, chooses, and calls their actions. Where to save is a call like any other: it can be confirmed, rejected with a comment and run again.
- The item keeps its runs and calls, so its page shows what was understood and what was done.
- A call names its source (quote, page, timestamp).

## Modules

```
<module>/
  module.json    name, collection and its fields
  instructions.md
  panel/         optional
  records/       one file per record
```

- Core creates `<collection>_add`, `_find`, `_change` from the fields. A module without code works.
- Records are files in Public or Private and follow [the file rules](files.md) unchanged: versions, sync and deletion come from there. A search index is derived and can be rebuilt at any time.
- A module is a folder in the space the user picks: Private or Public works the same way, each space with a folder of its own. Nothing is moved between them. A folder in Private is open only to local connections.
- Code counts and draws; a model never computes totals.
- Panels read records and call actions through the same policy as models.

Checks of the design:

| Module | Fields | What it tests |
|---|---|---|
| Finance | date, amount, currency, shop, category, source | Private, exact numbers, a receipt with many lines |
| Products | name, amount, unit, state (to buy, at home) | Private; changing existing records; a browser search started from a record |
| Ideas | text, tags, source | Public, free text, no strict fields |

## Private

- Until CLI agents can be cut off from the network, Private uses only the direct API at a local address. A local model does not make a CLI agent local: it still has a terminal.
- `is_local` becomes a property of the connection.
- A Private run may start a cloud agent only through `export`: the user sees and approves the exact text each time. The child is Public, its answer returns into Private.
- Ollama and OpenRouter as separate providers go after the direct API works, so Private always has a provider.

## What changes in the code

- `mcp.rs` serves the actions of the run's set, not only `approve`.
- The endpoint exists for every run with actions, not only Claude in `confirm`. Its token leaves the command line, where local users can see it: harmless for `approve`, not for actions.
- The holder already passes MCP calls on; longer calls need checking there, and a call must not run twice when Octo is replaced.
- New tables: runs, calls. Threads get a parent and a set.
- Antigravity in `auto` moves to ACP, so that it gets the actions.

## Order

1. Actions, sets, runs, calls and the policy; the direct API with actions.
2. The Inbox with one module, products: small, and it tests changing existing records.
3. Claude and Antigravity start each other.
4. Browser.
5. Ollama and OpenRouter removed, once the direct API has replaced them.
6. More modules; OpenCode and Hermes over ACP.
7. CLI agents with a local model in Private.

## Open

- Whether a rejection comment can become a lasting rule of the set. At first it only runs the item again.
