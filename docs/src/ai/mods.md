---
title: Agent Mods - Graft
description: Add small pieces of UI around an agent conversation that the agent fills from your connectors.
---

# Mods {#mods}

Mods put small pieces of UI around an agent conversation: a band above the message box, or a panel beside the conversation. The agent fills them. A mod is a JSON file that tells the agent what to show and when, so the agent can pull the data from any connector it has, such as Notion, GitHub or Linear.

For example, an issue-tracker mod can tell the agent: when a message links an issue, fetch it and show its title, status and owner in a band above the message box.

Graft doesn't ship any mods. Ask the agent to make one for you, or write the file yourself.

## How it works {#how-it-works}

1. When a conversation starts, Graft gives the agent an MCP server named `graft_mods`. It runs the Graft binary in its `--mods-mcp` mode.
2. That server sends the agent the instructions from every mod that's turned on, and offers two tools: `set_mod_slot` to fill a slot, and `save_mod` to create or change a mod.
3. When a mod's instructions apply, the agent calls `set_mod_slot` with the mod's id, a slot (`band` or `panel`) and the content to show.
4. Graft draws the content from that tool call. It belongs to that conversation only, and it comes back when you reopen the conversation, as long as the agent replays its history.

Each call replaces what that mod showed in that slot. A call with `content: null` clears the slot.

Mods work with external agents that support stdio MCP servers, such as Claude Code. They don't work in remote projects yet, because the agent there can't start your local Graft binary.

## Turning mods on and off {#turning-mods-on-and-off}

Click the blocks icon at the bottom left of the message box to open the **Mods** menu. It lists every installed mod.

- Clear a mod's check mark to hide it. Graft stops drawing it right away, and new conversations don't get its instructions.
- **Open Mods Folder** opens the folder where your own mods live.
- **Reload Mods** reads that folder again. Graft also reloads on its own whenever a file in the folder changes. Conversations that are already open keep the instructions they started with.

## Asking the agent for a mod {#asking-the-agent}

Describe what you want to see and where it comes from. For example:

> Make me a Graft mod: when I link an issue from our tracker, show its status, owner and spec in the band.

The agent knows the mod format from the `save_mod` tool. It writes the instructions, and Graft checks and saves the mod to your mods folder, then loads it. If a mod with that id already exists, the agent has to ask you before replacing it.

The mod takes effect in conversations you start after it's saved, not in the one where you asked for it. To change a mod later, ask the agent in any conversation.

## Writing a mod {#writing-a-mod}

A mod is a `*.json` file in your mods folder:

- Linux: `$XDG_CONFIG_HOME/graft/mods/` (usually `~/.config/graft/mods/`)
- macOS: `~/.config/graft/mods/`
- Windows: `%APPDATA%\Graft\mods\`

```json
{
  "id": "release-checklist",
  "name": "Release Checklist",
  "description": "Tracks the release checklist while you work on a release branch.",
  "version": "0.1.0",
  "author": "You",
  "slots": ["panel"],
  "instructions": "When the current branch starts with release/, read RELEASING.md and show its checklist in the panel: a progress item for how many steps are done, a group of fields for each check, and a button that asks you to do the next step. Update the panel whenever you finish a step."
}
```

| Field          | Required | Description                                                                                                                    |
| -------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `id`           | Yes      | Lowercase letters, digits, `-` and `_`. Each mod needs its own id; Graft skips a file that reuses one and logs an error.       |
| `name`         | Yes      | Shown in the **Mods** menu, in the panel's header, and when you hover a band.                                                                       |
| `description`  | No       | What the mod is for.                                                                                                           |
| `version`      | No       | Free-form.                                                                                                                     |
| `author`       | No       | Free-form.                                                                                                                     |
| `slots`        | Yes      | The slots the mod may fill: `band`, `panel` or both. The server rejects calls for other slots.                                 |
| `instructions` | Yes      | Tells the agent when to fill the slots, where the data comes from and how to lay it out. Write it as you'd brief a colleague. |

Good instructions name the trigger ("when a message links …"), the data source ("fetch it with the Notion tools"), the exact items to show, which tone each value gets, and when to update or clear the slot.


## Slot content {#slot-content}

The content of a slot has a heading and a list of items:

```json
{
  "title": "PRJ-482 Retry failed exports",
  "url": "https://example.com/issues/PRJ-482",
  "icon": "debug",
  "items": [
    { "type": "pill", "label": "In Progress", "tone": "warning" },
    { "type": "field", "label": "Owner", "value": "Ana Ribeiro" },
    { "type": "field", "label": "Spec", "value": "Export retries", "url": "https://example.com/specs/export-retries" }
  ]
}
```

- `title`: optional heading. With a `url`, clicking it opens the link.
- `icon`: optional Graft icon name in snake_case, such as `debug`, `check`, `book`, `sparkle` or `warning`.
- `items`: the components below, in order. A slot holds at most 40 items, counting the items inside groups.

| Type       | Fields                                    | Notes                                                                                                                                         |
| ---------- | ----------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| `text`     | `text`, `tone`                            | Plain text.                                                                                                                                   |
| `field`    | `label`, `value`, `tone`, `url`           | Shown as `Label: value`. With a `url`, the value is a link.                                                                                   |
| `pill`     | `label`, `tone`                           | A short colored status label.                                                                                                                 |
| `link`     | `label`, `url`                            | Opens the URL in your browser.                                                                                                                |
| `button`   | `label`, `prompt`                         | Sends `prompt` as your next message. If you're writing a message, the prompt is added to it instead and nothing is sent.                     |
| `progress` | `value`, `label`                          | `value` goes from 0 to 1. Without a label, Graft shows the percentage.                                                                        |
| `divider`  |                                           | A vertical line in the band, a horizontal one in the panel.                                                                                   |
| `group`    | `title`, `items`                          | Keeps items together: inline in the band, stacked under the title in the panel. Groups can't contain groups.                                  |

`tone` is one of `neutral` (the default), `muted`, `accent`, `success`, `warning` and `error`.

Links only accept `http` and `https` URLs. Text is limited to 400 characters per value and button prompts to 4,000. The server rejects content that breaks these rules and tells the agent why, so the agent can fix it and try again.

## Slots {#slots}

- **Band**: a strip above the message box. Hover it to see which mod it belongs to. Use it for a few facts that matter on every turn, such as the ticket you're working on and its status. Bands from several mods stack.
- **Panel**: a column beside the conversation, 280 pixels wide. Use it for longer content such as checklists. It appears once the conversation has messages, and panels from several mods stack.

## Previewing components {#previewing-components}

The **Mod Slot** entry in the component preview (`workspace: open component preview` in the command palette, in the Agent group) shows the band and the panel with sample content: an issue, a code review and a release checklist. The samples come from `mock_issue`, `mock_code_review` and `mock_release_checklist` in the `agent_mods` crate. Use them as a starting point for your own layouts.

## Extending Graft's mod support {#extending}

The pieces live in the `agent_mods` crate:

- `SlotItem` and `Tone` define the components, and `SlotContent::validate` sets the rules. To add a component, add a variant with doc comments (they become the tool schema the agent reads), validate it, and draw it in `SlotView::render_item`.
- `SlotName` lists the slots. To add one, add a variant and draw it from `ThreadView` in `agent_ui`'s `conversation_view/mod_slots.rs`.
- `mcp_server.rs` is the stdio MCP server with the `set_mod_slot` and `save_mod` tools. Its general instructions describe the slots and components to the agent, so update them when you add either. `ModManifest`'s doc comments become the `save_mod` schema, so they're what the agent knows about the mod format.
