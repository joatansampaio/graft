---
title: Agent Mods - Graft
description: Put live UI around an agent conversation that the agent fills from your tools, including a side panel with cards that subagents update.
---

# Mods {#mods}

Mods put live UI around an agent conversation, and the agent fills it. There are two places for it:

- **The band**, a slim strip above the message box, for the few facts that matter on every turn.
- **The side panel**, a collapsible column on the right of the conversation, for lists, tabs, dashboards and cards that track work in progress.

A mod is a JSON file that tells the agent what to show and when, so the agent can pull the data from any tool it has, such as Notion, GitHub or Linear. The UI is interactive: dropdowns, tabs and folding groups respond instantly, and buttons, menu entries and list rows can send prompts back to the agent.

Graft doesn't ship any mods. Ask the agent to make one for you, or write the file yourself.

## Asking the agent for a mod {#asking-the-agent}

Describe what you want to see and where the data comes from. For example:

> Make me a Graft mod: a side panel with my open issues and the reviews waiting on me, in two tabs, and a band with the issue I link in my message.

> Make me a Graft mod for reviews: when I ask you to review several changes, give each one a card in the side panel, have a subagent review each change and update its card as it goes, and add "Approve selected" and "Summarize" buttons for all cards.

The agent reads the full component reference from the `mod_guide` tool, writes the instructions, and saves the mod with the `save_mod` tool. Graft checks it, saves it to your mods folder and loads it right away. If a mod with that id already exists, the agent has to ask you before replacing it.

The mod applies to conversations you start after it's saved, not to the one where you asked for it. To change a mod later, ask the agent in any conversation.

## How it works {#how-it-works}

1. When a conversation starts, Graft gives the agent an MCP server named `graft_mods`. It runs the Graft binary in its `--mods-mcp` mode.
2. That server sends the agent the instructions from every mod that's turned on, and offers four tools:
   - `set_mod_slot` fills a slot, or clears it.
   - `update_mod_cards` adds, changes or removes single cards.
   - `mod_guide` returns the full component reference for agents.
   - `save_mod` creates or changes a mod.
3. Graft draws each slot from those tool calls, including calls made by the agent's subagents. The content belongs to that conversation only, and it comes back when you reopen the conversation, as long as the agent replays its history.

Mods work with external agents that support stdio MCP servers, such as Claude Code. They don't work in remote projects yet, because the agent there can't start your local Graft binary.

## The side panel {#side-panel}

The side panel appears on the right of the conversation once a mod puts something in it, or as soon as the conversation opens if a mod has [startup content](#startup-content) for it.

- **Collapse it** with the button at the right of its header. It shrinks to a strip of icons, one per mod; click an icon to open that mod's page, or the top button to expand the panel again.
- **Switch between mods** from the header. With up to three mods, each has a button; with more, the header shows a dropdown.
- Each mod gets one page. Its title, actions and content come from the mod.
- **Zoom it on its own**: click in the panel, then use {#kb zed::IncreaseBufferFontSize}, {#kb zed::DecreaseBufferFontSize} and {#kb zed::ResetBufferFontSize}. Zooming the conversation doesn't change the panel's size, and Graft keeps the panel's size across restarts.

The panel remembers which mod you picked, what you folded, which tabs you chose and which cards you ticked for the conversation while Graft is running. Agent updates keep those choices as long as the mod keeps its ids stable.

## Cards and subagents {#cards}

Cards are for pieces of work: one per review, per failing test, per migration step. Each card shows a status, progress, a few lines about what's happening, fields and its own buttons. While a card is busy, its progress bar and status are animated. The cards block on top shows how many are done, an overall progress bar, and buttons that apply to every card.

A mod can also paint boxes, stats, list rows and cards with its own colors: backgrounds, gradients, borders, an accent bar on the left edge, shadows and a glow. Stats can be clickable, for example to filter a list to the items they count.

A button or menu entry can ask for text before it runs, such as an optional note. A small box opens where you clicked: press Enter to submit it, Shift+Enter for a new line, or Escape to close it.

When a block is selectable, tick cards to choose which ones the block's buttons apply to. With nothing ticked, they apply to all cards. A button like "Approve selected" sends the agent a prompt listing the chosen cards.

Cards update in place. The agent creates them, then starts a subagent per card and tells each one which card it owns. Each subagent calls `update_mod_cards` as it works, so you watch every card move while the main agent continues.

## Turning mods on and off {#turning-mods-on-and-off}

Click the blocks icon at the bottom left of the message box to open the **Mods** menu. It lists every installed mod and the slots it uses.

- Clear a mod's check mark to hide it. Graft stops drawing it right away, and new conversations don't get its instructions.
- **Open Mods Folder** opens the folder where mods live.
- **Reload Mods** reads that folder again. Graft also reloads on its own whenever a file in the folder changes. Conversations that are already open keep the instructions they started with.

## Writing a mod {#writing-a-mod}

A mod is a `*.json` file in your mods folder:

- Linux: `$XDG_CONFIG_HOME/graft/mods/` (usually `~/.config/graft/mods/`)
- macOS: `~/.config/graft/mods/`
- Windows: `%APPDATA%\Graft\mods\`

```json
{
  "id": "review-board",
  "name": "Review Board",
  "description": "Tracks code reviews done by subagents as cards in the side panel.",
  "icon": "sparkle",
  "slots": ["panel", "band"],
  "instructions": "When I ask you to review several changes, create one card per change in the panel's `reviews` cards block (selectable, with 'Approve selected' and 'Summarize' actions), then start a subagent per card and have each update its own card with update_mod_cards. Show a band with a cards summary while reviews run, and clear it when they're done."
}
```

| Field          | Required | Description                                                                                                                               |
| -------------- | -------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `id`           | Yes      | Lowercase letters, digits, `-` and `_`. Each mod needs its own id; Graft skips a file that reuses one and logs an error.                  |
| `name`         | Yes      | Shown in the **Mods** menu, in the side panel's picker, and when you hover a band.                                                        |
| `description`  | No       | What the mod is for.                                                                                                                      |
| `icon`         | No       | The mod's icon in the side panel's picker: a Graft icon name in snake_case, such as `sparkle`, `list_todo` or `debug`.                     |
| `version`      | No       | Free-form.                                                                                                                                |
| `author`       | No       | Free-form.                                                                                                                                |
| `slots`        | Yes      | The slots the mod may fill: `band`, `panel` or both. The server rejects calls for other slots.                                            |
| `instructions` | Yes      | Tells the agent when to fill the slots, where the data comes from, which components to show, and when to update or clear them. Start with one paragraph that says when to use the mod: agents see only that paragraph until they ask for the rest. |
| `startup`      | No       | Content shown in every conversation as soon as it opens, before the agent does anything: `{"band": …, "panel": …, "command": …}`. See [Startup content](#startup-content). |
| `commands`     | No       | Programs the mod's buttons run directly, without the agent. See [Commands](#commands).                                                   |

Good instructions name the trigger ("when a message links …"), the data source with exact tool and property names, the components to show with their tones, ids and buttons, when to update cards (and whether subagents should), and when to clear the slot.

### Startup content {#startup-content}

By default a mod shows nothing until the agent fills a slot, which happens after you send a message. To have a mod always there, give it `startup` content: Graft shows it in every conversation the moment it opens, including new ones, and the side panel opens with it.

```json
{
  "id": "my-work",
  "name": "My Work",
  "icon": "list_todo",
  "slots": ["panel"],
  "instructions": "When I ask to show my work, replace the panel with my open issues as a list.",
  "startup": {
    "panel": {
      "title": "My work",
      "actions": [{ "label": "Load", "prompt": "Show my work", "icon": "rotate_cw", "style": "primary" }],
      "items": [{ "type": "text", "text": "Load your open issues and reviews.", "tone": "muted" }]
    }
  }
}
```

Startup content stays until the agent replaces it, updates its cards or clears the slot. To fill it with live data as soon as a conversation opens, add `"command"` to `startup` with the name of one of the mod's [commands](#commands). Graft never sends the agent a prompt on its own.

### Commands {#commands}

A button that sends a prompt starts an agent turn. For anything a button can do on its own, such as reloading data from an API, changing a record or running a script, give the mod `commands`, and point buttons and menu entries at them with `"command"` instead of `"prompt"`. Graft runs them directly, without the agent.

```json
{
  "id": "build-status",
  "name": "Build Status",
  "slots": ["panel"],
  "instructions": "The panel fills itself. When I ask about a failing build, read the panel and investigate.",
  "commands": {
    "refresh": { "run": ["python3", "build-status/refresh.py"], "running_label": "Loading builds…" },
    "rerun": { "run": ["python3", "build-status/rerun.py"] }
  },
  "startup": {
    "command": "refresh",
    "panel": {
      "title": "Builds",
      "actions": [{ "label": "Refresh", "command": "refresh", "icon": "rotate_cw" }],
      "items": [{ "type": "text", "text": "Loading…", "tone": "muted" }]
    }
  }
}
```

| Field             | Description                                                                                                                         |
| ----------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `run`             | The program and its arguments. It runs in the mods folder, so keep a mod's scripts in a folder next to it. A leading `~/` is your home folder. |
| `slot`            | The slot its output changes. Defaults to the slot of the clicked button, or the mod's only slot.                                    |
| `running_label`   | Shown at the top of the slot while the command runs.                                                                                |
| `timeout_seconds` | 1 to 600; the default is 60. Graft stops the command after that.                                                                    |
| `refresh_seconds` | 15 to 86400. Graft runs the command again this long after each run, with the same input, while the conversation is on screen.      |
| `watch`           | Up to 8 files or folders, relative to the mods folder or starting with `~/`. Graft runs the command again when one of them changes, so a slot that shows a script's state redraws itself. The command must not write to what it watches. |

A button can pass text to its command with `"input"`, which takes the same placeholders as prompts, for example `{"label": "Resolve", "command": "resolve", "input": "{{card.id}}"}`. The command gets these environment variables: `GRAFT_MOD_ID`, `GRAFT_SLOT`, `GRAFT_INPUT`, `GRAFT_PROJECT_DIR` and `GRAFT_CONTENT` (the slot's current content as JSON).

The command prints nothing, or one JSON object with any of:

- `content`: new content for the slot, in the same format the agent uses. `"clear": true` clears it instead.
- `cards`: `{"cards_id": …, "upsert": […], "remove": […]}` to change cards in place.
- `message`: a short note shown at the top of the slot.
- `url`: a link to open in your browser.
- `prompt`: a message to send to the agent, for work only the agent can do.
- `refresh_seconds`: run the slot's refreshing command again after this many seconds (15 to 86400) instead of its usual interval, for the next run only. A refresh can print it while something settles, such as a push in progress, and leave it out afterwards to go back to the usual pace.

Graft cuts display text that is longer than its limit, such as a long row subtitle, and adds an ellipsis, so one long field doesn't hide the whole slot. Ids, prompts and URLs that are too long still fail.

If the command fails, its error output shows at the top of the slot. A command's change stays until the agent changes that slot again.

Commands run as you, with your permissions, like any script you run yourself. Only install mods whose commands you trust, and keep API tokens out of mod files, for example in an environment variable or a file the script reads. The agent can write a mod's scripts for you; ask for "commands" when you describe the mod.

## Components {#components}

Slot content has an optional header (`title`, `subtitle`, `url`, `icon`, and `actions` shown at the end of the band or in the panel's header) and a list of items:

| Type        | What it shows                                                                                                                                                |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `text`      | Plain text in a `tone` and a `style`: `normal`, `bold`, `italic`, `small` or `mono`.                                                                          |
| `heading`   | A section heading.                                                                                                                                           |
| `field`     | `Label: value`, optionally a link, with an icon.                                                                                                              |
| `pill`      | A short colored status label.                                                                                                                                |
| `stat`      | A number with a label, large in the panel. Put a few in a row group for a dashboard.                                                                          |
| `link`      | Opens a URL in your browser.                                                                                                                                 |
| `button`    | Sends a prompt as your next message, opens a URL, or runs one of the mod's [commands](#commands). Styles: `default`, `primary`, `subtle`, `danger`.                                                       |
| `progress`  | A progress bar from 0 to 1.                                                                                                                                  |
| `divider`   | A separator.                                                                                                                                                 |
| `group`     | Items in a `column` or a `row`, optionally titled and foldable.                                                                                              |
| `tabs`      | Tabs you switch between instantly. Each tab has a label, an optional icon and badge, and its own items.                                                       |
| `menu`      | A button that opens a dropdown of entries, headers and separators. Each entry opens a URL, sends a prompt or runs a command, with optional detail text on the right.          |
| `list`      | Rows with a title, subtitle, icon and pills. Clicking a row opens a URL, sends a prompt, or opens the row's own `menu` (such as Open in browser, Work on this, Resolve). Rows can also have their own buttons. In the band, a list is a dropdown. |
| `table`     | Columns and rows of text. In the band, a dropdown.                                                                                                            |
| `checklist` | Done and open items with a count. In the band, a dropdown with the count.                                                                                    |
| `cards`     | Cards for pieces of work, with per-card and overall buttons. In the band, a dropdown with the done count.                                                     |

`tone` is one of `neutral` (the default), `muted`, `accent`, `success`, `warning` and `error`.

Prompts on buttons can use placeholders that Graft fills in when you click: `{{card.title}}`, `{{card.id}}`, `{{card.status}}` and `{{card.url}}` on a card's buttons; `{{row.id}}`, `{{row.title}}` and `{{row.url}}` on a list row; `{{cards}}`, `{{selected}}`, `{{selected_ids}}`, `{{count}}` and `{{selected_count}}` on a cards block's buttons.

Links only accept `http` and `https` URLs. A slot holds at most 400 items, rows, cards and entries, nested at most four levels deep. The server rejects content that breaks the rules and tells the agent why, so the agent can fix it and try again.

The complete reference with a JSON example for every component is the guide that agents read through the `mod_guide` tool. Its source is `crates/agent_mods/guide.md`.

## Previewing components {#previewing-components}

The **Mod Slot** entry in the component preview (`workspace: open component preview` in the command palette, in the Agent group) shows the band and the side panel with sample content: an issue, a code review, tabs with lists and a menu, a review board with cards, and a release checklist. The samples come from the `mock_*` functions in the `agent_mods` crate's `slot_view.rs`.

## Extending Graft's mod support {#extending}

The pieces live in the `agent_mods` crate:

- `content.rs` defines the components and their rules. Their doc comments become the tool schemas agents read. To add a component, add a variant, validate it in `Validator`, draw it in `SlotView` for both the band and the panel, and document it in `guide.md` with an example (a test checks every example in the guide).
- `slot_view.rs` draws slots and keeps what you select in a `ModUiState`. Clicks come out as `ModEvent`s.
- `mcp_server.rs` is the stdio MCP server with the four tools.
- In `agent_ui`, `conversation_view/mod_slots.rs` reads the tool calls of the conversation and its subagents, and draws the band, the side panel and the Mods menu.
