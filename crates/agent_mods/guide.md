# Graft mods: guide for agents

Graft is the editor the user is chatting with you in. Mods let you put live UI around the
conversation. You fill it with tools from the `graft_mods` MCP server; Graft draws it from your
tool calls, so it belongs to this conversation and comes back when the user reopens it.

## Where things show

- **band**: a slim strip above the message box. Use it for the few facts that matter on every
  turn: the ticket you're on and its status, a build state, a count. Keep it to one line. Big
  components (tabs, lists, tables, checklists, cards) turn into compact dropdowns here.
- **panel**: the side panel on the right of the conversation. The user can collapse it, and when
  several mods use it they pick one from its header. Use it for anything bigger: lists of work,
  dashboards, cards that track work in progress, checklists.

A mod may only use the slots its manifest lists. The installed mods and their instructions are in
the server instructions; follow each mod's instructions.

## Tools

- `set_mod_slot`: replaces everything a mod shows in one slot. Pass `content: null` to clear it.
- `update_mod_cards`: adds, changes or removes single cards in a `cards` block. Use it for work
  that runs a while, and from subagents.
- `save_mod`: creates or changes a mod (see "Writing a mod").
- `mod_guide`: this guide.

Graft checks everything you send. If a call fails, its error says what to fix; fix it and call
again. Don't narrate these calls to the user.

## Content

A slot's content has an optional header and a list of items:

```json
{
  "mod_id": "my-mod",
  "slot": "band",
  "content": {
    "title": "PRJ-482 Retry failed exports",
    "subtitle": "Sprint 14",
    "url": "https://example.com/issues/PRJ-482",
    "icon": "debug",
    "actions": [{"label": "Refresh", "icon": "rotate_cw", "style": "subtle", "prompt": "Refresh PRJ-482."}],
    "items": [
      {"type": "pill", "label": "In Progress", "tone": "warning"},
      {"type": "field", "label": "Owner", "value": "Ana Ribeiro"},
      {"type": "field", "label": "Spec", "value": "Export retries", "url": "https://example.com/specs/1"}
    ]
  }
}
```

- `title` heads the slot; with a `url` it's a link. `subtitle` sits next to it.
- `icon`: a Graft icon name in snake_case. Common ones: `debug`, `check`, `book`, `sparkle`,
  `warning`, `list_todo`, `git_branch`, `blocks`, `bell`, `chat`, `clock`, `code`, `file_code`,
  `folder`, `flame`, `person`, `star`, `terminal`, `rotate_cw`, `magnifying_glass`. An unknown name
  is an error.
- `actions`: buttons for the whole slot, at the end of the band or in the panel's header.
- Tones, used by most items: `neutral` (default), `muted`, `accent`, `success`, `warning`,
  `error`. Use them consistently: success for done or passing, warning for in progress or at
  risk, error for failed or blocked, accent for active or new, muted for unimportant.

Limits: 400 nodes per slot (items, rows, cards, tabs and menu entries all count), 4 levels of
nesting, 300 characters per label, 4000 per text or card body, 8000 per prompt. Links must be
http or https.

## Components

Every item has a `type`.

### Basic

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "items": [
      {"type": "heading", "text": "Today"},
      {"type": "text", "text": "Two reviews are waiting on you.", "tone": "muted"},
      {"type": "text", "text": "cargo test -p agent_mods", "style": "mono"},
      {"type": "field", "label": "Owner", "value": "Ana", "icon": "person"},
      {"type": "pill", "label": "Blocked", "tone": "error", "icon": "warning"},
      {"type": "stat", "label": "Open", "value": "12", "tone": "accent", "detail": "+3 this week"},
      {"type": "link", "label": "Board", "url": "https://example.com/board"},
      {"type": "button", "label": "Plan my day", "style": "primary", "prompt": "Plan my day from my open items."},
      {"type": "progress", "value": 0.4, "label": "2 of 5"},
      {"type": "divider"}
    ]
  }
}
```

- `text` styles: `normal`, `bold`, `italic`, `small`, `mono`. Line breaks are kept.
- `stat` shows a big number in the panel and `label value` in the band. Put a few in a row group.
- `button` is an action (below).

### Actions

Buttons, slot actions, card actions and list row actions share one shape:

```json
{"label": "Approve", "prompt": "Approve PRJ-482.", "icon": "check", "style": "primary", "tooltip": "Marks it approved"}
```

Give exactly one of `prompt` or `url`. A prompt is sent as the user's next message, so it comes
back to you as a request; write it as the user would ("Retry the review of R-45."). If the user is
typing, the prompt is added to their draft instead. Styles: `default`, `primary` (the main
action), `subtle` (borderless), `danger` (destructive).

Placeholders that Graft fills in when the user clicks:

- on a card's action: `{{card.id}}`, `{{card.title}}`, `{{card.status}}`, `{{card.url}}`
- on a list row's `prompt` or its actions: `{{row.id}}`, `{{row.title}}`, `{{row.url}}`
- on a cards block's actions: `{{cards}}` (a line per card: `- title (id): status`),
  `{{selected}}` (the same for the ticked cards, or every card when none is ticked),
  `{{selected_ids}}` (comma-separated), `{{count}}`, `{{selected_count}}`

### Group

Keeps items together. `layout` is `column` (default) or `row` (the band always uses a row). With
`collapsible`, the user can fold it; `collapsed` sets the starting state. Give it an `id` so the
folded state survives your updates.

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "items": [
      {"type": "group", "layout": "row", "items": [
        {"type": "stat", "label": "Done", "value": "4", "tone": "success"},
        {"type": "stat", "label": "Failing", "value": "1", "tone": "error"}
      ]},
      {"type": "group", "id": "details", "title": "Details", "collapsible": true, "collapsed": true, "items": [
        {"type": "field", "label": "Branch", "value": "main", "icon": "git_branch"}
      ]}
    ]
  }
}
```

### Tabs

The user switches tabs instantly, without a round trip to you. Put everything the user might want
to flip between in one call. `badge` is a short count. Give the tabs an `id` so the selected tab
survives your updates. Tabs can't contain tabs.

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "title": "My work",
    "icon": "list_todo",
    "items": [
      {"type": "tabs", "id": "work", "tabs": [
        {"label": "Issues", "badge": "2", "items": [
          {"type": "list", "rows": [
            {"id": "PRJ-482", "title": "PRJ-482 Retry failed exports", "pills": [{"label": "In Progress", "tone": "warning"}], "url": "https://example.com/issues/PRJ-482"},
            {"id": "PRJ-490", "title": "PRJ-490 Stale dropdown", "pills": [{"label": "To Do", "tone": "accent"}], "prompt": "Pick up {{row.id}} and plan the fix."}
          ]}
        ]},
        {"label": "Reviews", "badge": "1", "items": [
          {"type": "list", "rows": [
            {"id": "R-38", "title": "R-38 Export retries", "pills": [{"label": "Unresolved", "tone": "error"}], "url": "https://example.com/reviews/38"}
          ]}
        ]}
      ]}
    ]
  }
}
```

### Menu

A button that opens a dropdown. Entries open a `url` or send a `prompt`; `detail` shows on the
right in the entry's `tone`. `kind` can be `entry` (default), `header` or `separator`.

```json
{
  "mod_id": "my-mod",
  "slot": "band",
  "content": {
    "items": [
      {"type": "menu", "label": "My issues", "icon": "list_todo", "entries": [
        {"kind": "header", "label": "Assigned to me"},
        {"label": "PRJ-482 Retry failed exports", "detail": "In Progress", "tone": "warning", "url": "https://example.com/issues/PRJ-482"},
        {"label": "PRJ-490 Stale dropdown", "detail": "To Do", "tone": "accent", "prompt": "Pick up PRJ-490."},
        {"kind": "separator"},
        {"label": "Refresh", "prompt": "Refresh my issues."}
      ]}
    ]
  }
}
```

### List

Rows with a title, subtitle, icon and pills. A row opens its `url`, or sends its `prompt`, when
clicked, and can have small `actions` at the end. In the band a list is a dropdown labelled with
its `title`. `empty_text` shows when there are no rows.

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "items": [
      {"type": "list", "title": "Failing tests", "empty_text": "All green", "rows": [
        {"id": "import::retries", "title": "import::retries", "subtitle": "assertion failed at line 88", "icon": "warning",
         "pills": [{"label": "flaky", "tone": "muted"}],
         "prompt": "Investigate why {{row.id}} fails.",
         "actions": [{"label": "Rerun", "style": "subtle", "prompt": "Rerun {{row.id}}."}]}
      ]}
    ]
  }
}
```

### Table and checklist

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "items": [
      {"type": "table", "title": "Builds", "columns": ["Target", "Status", "Time"], "rows": [
        ["Linux", "Passed", "12m"],
        ["Windows", "Running", "8m"]
      ]},
      {"type": "checklist", "title": "Release", "items": [
        {"label": "Bump versions", "done": true},
        {"label": "Write the changelog", "detail": "Two PRs lack notes"}
      ]}
    ]
  }
}
```

Every table row needs one cell per column. Checklists are read-only; update them by sending the
slot again.

### Cards

Cards are for pieces of work: one card per review, per failing test, per migration step. Each card
has an `id`, a `title`, and optionally a `status` (a label and tone), `progress` (0 to 1), a `body`
with the latest news, `fields`, its own `actions`, a `subtitle`, an `icon` and a `url`. The block
has an `id` (used by `update_mod_cards`), a `title`, `actions` that apply to all cards, and
`selectable`, which lets the user tick cards so the block's actions apply to the ticked ones.
Graft shows how many cards are done (status tone `success`) and an overall progress bar: each card
counts with its `progress`, as finished when its status tone is `success`, or as not started.

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "title": "Reviews in progress",
    "icon": "sparkle",
    "items": [
      {"type": "cards", "id": "reviews", "title": "Reviews", "selectable": true,
       "actions": [
         {"label": "Approve selected", "style": "primary", "prompt": "Approve these reviews:\n{{selected}}"},
         {"label": "Summarize", "prompt": "Summarize the findings of all {{count}} reviews:\n{{cards}}"}
       ],
       "cards": [
         {"id": "r-38", "title": "R-38 Export retries", "url": "https://example.com/reviews/38",
          "status": {"label": "Queued", "tone": "muted"}, "progress": 0,
          "actions": [{"label": "Show findings", "prompt": "Show the findings for {{card.title}}."}]},
         {"id": "r-41", "title": "R-41 Import map cleanup",
          "status": {"label": "Queued", "tone": "muted"}, "progress": 0}
       ]}
    ]
  }
}
```

Then update cards one at a time as work moves. Fields you leave out keep their value; a card id
that doesn't exist yet adds a card (give it a `title`, or its id is used); `remove` drops cards by
id:

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "cards_id": "reviews",
  "upsert": [
    {"id": "r-38", "status": {"label": "Running", "tone": "accent"}, "progress": 0.4,
     "body": "Reading the retry loop.", "fields": [{"label": "Findings", "value": "1"}]}
  ],
  "remove": []
}
```

#### Cards and subagents

To fan work out, create the cards first with `set_mod_slot` (one per piece of work, status
Queued), then start a subagent per card. In each subagent's prompt, include the exact call it
should make, for example: "As you work, call the graft_mods update_mod_cards tool with mod_id
`my-mod`, slot `panel`, cards_id `reviews` and a single upsert for card id `r-38`: set status
Running (accent) when you start, update progress and a one-line body at each milestone, and
finish with status Done (success) or Blocked (error) and your findings in fields." Subagents
share your MCP servers, and Graft reads their calls too, so the user watches every card move
while you keep working. When they're done, update the cards yourself if a subagent couldn't.

Good card practice: keep `body` to one or two lines of the latest state; put counts in `fields`;
give failed cards a "Retry" action and finished ones a "Show findings" action; give the block
the actions the user will want on many cards at once.

## Updating and clearing

- `set_mod_slot` replaces the slot. Use it when the shape changes or for small slots.
- `update_mod_cards` changes cards in place. Use it for progress.
- Keep ids stable (tabs, groups, cards blocks, cards) so what the user selected, folded or ticked
  survives your updates.
- Clear a slot with `content: null` when it no longer applies.
- Update a slot after you change what it shows (a status you moved, a test you fixed), and when
  the user asks to refresh.

## Writing a mod

When the user asks for a mod, call `save_mod` with a manifest:

```json
{
  "mod": {
    "id": "review-board",
    "name": "Review Board",
    "description": "Tracks code reviews done by subagents as cards in the side panel.",
    "icon": "sparkle",
    "slots": ["panel", "band"],
    "instructions": "When the user asks to review several changes, create one card per change in the panel's `reviews` cards block (selectable, with 'Approve selected' and 'Summarize' actions), then start a subagent per card and have each update its own card with update_mod_cards. Show a band with a cards summary while reviews run, and clear it when they're done."
  },
  "replace": false
}
```

- `id`: lowercase letters, digits, `-` or `_`; it's also the file name.
- `icon`: shown in the side panel's picker.
- `slots`: `band`, `panel` or both.
- `instructions`: a brief to the agent in future conversations. Name the trigger, where the data
  comes from (which MCP tools or files, with exact names, ids and property names when you know
  them), exactly which components to show with which tones, ids and actions, when to update
  (and whether to hand cards to subagents), and when to clear. Look up real names before you
  write them (for example, fetch the database schema first) so future agents don't guess.

`save_mod` won't overwrite an existing mod unless you pass `replace: true`; ask the user first.
The mod applies to conversations started after it's saved, not this one; tell the user to start
a new conversation to try it.
