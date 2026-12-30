# Graft mods: guide for agents

Graft is the editor the user is chatting with you in. Mods let you put live UI around the
conversation. You fill it with tools from the `graft_mods` MCP server; Graft draws it from your
tool calls, so it belongs to this conversation and comes back when the user reopens it.

## Where things show

Both slots are containers: what goes in them, and how it's laid out, is up to you.

- **band**: a strip above the message box. Use it for the few facts that matter on every turn:
  the ticket you're on and its status, a build state, a count. Keep it short. Big ready-made
  components (tabs, lists, tables, checklists, cards) turn into compact dropdowns here; boxes keep
  the layout you give them.
- **panel**: the side panel beside the conversation. The user can resize it, move it to the other
  side and collapse it, and when several mods use it they pick one from its header. Use it for
  anything bigger: boards, lists of work, dashboards, cards that track work in progress.

A mod may only use the slots its manifest lists. The server instructions list the installed mods
with the first paragraph of each one's instructions; call `mod_instructions` for a mod's full
instructions before you act for it, and follow them.

## Tools

- `set_mod_slot`: replaces everything a mod shows in one slot. Pass `content: null` to clear it.
- `update_mod_cards`: adds, changes or removes single cards in a `cards` block. Use it for work
  that runs a while, and from subagents.
- `save_mod`: creates or changes a mod (see "Writing a mod").
- `mod_guide`: this guide.

A mod's buttons can also run its **commands**: programs, usually scripts saved next to the mod,
that work without you. Prefer them for anything a button does often, such as refreshing data.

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
- `plain: true` drops Graft's frame (the band's border, background and padding, and the panel's
  padding), so your own boxes decide the whole look.
- Tones, used by most items: `neutral` (default), `muted`, `accent`, `success`, `warning`,
  `error`. Use them consistently: success for done or passing, warning for in progress or at
  risk, error for failed or blocked, accent for active or new, muted for unimportant.

Limits: 800 nodes per slot (items, rows, cards, tabs and menu entries all count), 8 levels of
nesting (boxes, groups, tabs, cards and rows each add one), 300 characters per label, 4000 per
text or card body, 8000 per prompt. Links must be http or https.

## Layout: box, text, icon, spacer

Every item has a `type`. Four of them are layout primitives that let you build any arrangement;
the rest (below) are ready-made components you can mix in anywhere, including inside boxes.

- `box`: lays out its `items` in a `direction` (`column`, the default, or `row`), with a `gap`
  and `padding` from `none`, `xs` (2 px), `sm` (4 px, the default gap), `md` (8), `lg` (12) or
  `xl` (16). `align` places items across the direction (`start`, `center`, `end`, `stretch`;
  rows default to `center`, columns to `stretch`) and `justify` along it (`start`, `center`,
  `end`, `between`). `wrap` lets a row flow onto more lines, `grow` takes the space left in the
  parent, and `width` is `"full"` or a number of pixels. `border` is `true` or a tone or color,
  `background` is `surface`, `elevated`, `editor`, a tone or a color, and `rounded` rounds the
  corners. An `action` (the same shape as a button) makes the whole box clickable, with a hover
  highlight; `tooltip` shows on hover. Give boxes that the user clicks an `id`.
- `text`: `size` (`xs`, `sm` default, `md`, `lg`, `xl`), `weight` (`normal`, `medium`,
  `semibold`, `bold`), `italic`, `mono`, `truncate` (one line, ending in "…"), and a `tone` or a
  `color` (a named or hex color, as for pills). The older `style` presets still work.
- `icon`: a Graft icon `name`, with `size` and a `tone` or `color`.
- `spacer`: grows to push the items after it to the far end of a row or column.

A `style` object on a `box`, `stat`, list row or card paints the whole element:

- `background`: a color, or `gradient`: `{"from": "red", "to": "transparent", "angle": 90}`. The
  angle is in degrees: 90 (the default) runs left to right, 180 top to bottom.
- `strength`: how strongly tones and named or hex colors fill it, from 0 to 1. The default is a
  faint 0.14. Keep it under about 0.4 behind text, or the text gets hard to read.
- `accent`: a solid bar along the left edge. `border`: `true` or a color.
- `corners` and `padding`: the same sizes as a box's `padding`.
- `shadow`: `true` for a soft shadow. `glow`: a soft light of a color, for the one or two things
  that need the user.

Colors are the ones a box's `background` takes: `surface`, `elevated`, `editor`, a tone, or a named
or hex color. Example:
`{"type": "box", "style": {"gradient": {"from": "orange", "to": "transparent"}, "accent": "orange", "corners": "md", "padding": "md"}, "items": […]}`.
To separate plain rows, set `"dividers": true` on the list; for styled rows, set its `gap` (a size
such as `sm`) instead. A card whose style has an `accent` loses the colored strip at its top.

Cards and list rows take `items` too, drawn inside them, so a card's or row's body can be any
layout; actions in those items can use the card's or row's placeholders.

A review lane, built from primitives:

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "plain": true,
    "items": [
      {"type": "box", "padding": "md", "gap": "md", "items": [
        {"type": "box", "direction": "row", "gap": "sm", "items": [
          {"type": "icon", "name": "sparkle", "tone": "accent"},
          {"type": "text", "text": "Run: commissions", "weight": "semibold", "size": "md"},
          {"type": "spacer"},
          {"type": "pill", "label": "Fixing", "tone": "accent"}
        ]},
        {"type": "box", "id": "kr-715", "direction": "row", "padding": "sm", "gap": "md",
         "border": true, "rounded": true, "background": "editor",
         "action": {"label": "Open KR-715", "url": "https://example.com/reviews/715"},
         "items": [
          {"type": "text", "text": "KR-715", "mono": true},
          {"type": "box", "grow": true, "gap": "none", "items": [
            {"type": "text", "text": "MyCommissionPlans.vue, TmlyApi.ts", "truncate": true},
            {"type": "text", "text": "2 of 4 fixed", "size": "xs", "tone": "muted"}
          ]},
          {"type": "pill", "label": "fixing", "tone": "accent"}
        ]},
        {"type": "box", "direction": "row", "justify": "end", "gap": "sm", "items": [
          {"type": "button", "label": "View diff", "diff": true},
          {"type": "button", "label": "Commit and push", "style": "primary",
           "prompt": "Commit and push the run.", "confirm": "Commit and push the run?"}
        ]}
      ]}
    ]
  }
}
```

## Components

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

- `text` presets: `normal`, `bold`, `italic`, `small`, `mono` (see "Layout" for full styling).
  Line breaks are kept.
- `stat` shows a big number in the panel and `label value` in the band. Put a few in a row group.
  With an `action` (the same shape as a button) the user can click it in the panel, for example to
  run a command that filters the slot to what it counts; mark the active one with a `style`.
- `progress` can take a `tone`, or a `color` as a pill does.
- A `pill` (and a card's `status`) can take a `color` instead of a tone: `gray`, `brown`, `red`,
  `orange`, `yellow`, `green`, `teal`, `blue`, `indigo`, `purple`, `pink`, or a hex color such as
  `#8b5a2b`.
- A pill with a `menu` opens it when clicked: the same entries as a Menu (below), so each can send
  a prompt or run a command. On a list row its entries can use `{{row.*}}`, on a card
  `{{card.*}}`. Use it for things like changing a status:
  `{"label": "To Do", "tone": "accent", "menu": [{"label": "Active", "command": "set-status", "input": "{{row.id}}|Active"}]}`.
- `button` is an action (below).

### Actions

Buttons, slot actions, card actions and list row actions share one shape:

```json
{"label": "Approve", "prompt": "Approve PRJ-482.", "icon": "check", "style": "primary", "tooltip": "Marks it approved"}
```

Give exactly one of `prompt`, `url` or `command`. A `command` runs one of the mod's own commands
directly, without a message to you (see "Commands"); `input` passes text to it and can use the
same placeholders as prompts:

```json
{"label": "Resolve", "command": "resolve", "input": "{{card.id}}", "icon": "check"}
```

A prompt is sent as the user's next message, so it comes
back to you as a request; write it as the user would ("Retry the review of R-45."). If you're
busy, it waits in the queue for your turn to end. If the user is typing, the prompt is added to
their draft instead. Styles: `default`, `primary` (the main
action), `subtle` (borderless), `danger` (destructive).

Placeholders that Graft fills in when the user clicks:

- on a card's action: `{{card.id}}`, `{{card.title}}`, `{{card.status}}`, `{{card.url}}`
- on a list row's `prompt` or its actions: `{{row.id}}`, `{{row.title}}`, `{{row.url}}`
- on a cards block's actions: `{{cards}}` (a line per card: `- title (id): status`),
  `{{selected}}` (the same for the ticked cards, or every card when none is ticked),
  `{{selected_ids}}` (comma-separated), `{{count}}`, `{{selected_count}}`
- on a selectable list's actions: the same as a cards block, with `{{rows}}` instead of
  `{{cards}}`; a row's id is its `id`, or its title when it has none
- anywhere in the slot: `{{input.<id>}}`, what the user typed in that input or picked in that
  select (see "Forms")
- with an `ask`: `{{answer}}`, what the user typed in its floating box

#### Asking for text first

An action or menu entry with `ask` opens a small floating text box where the user clicked, and runs
once they submit it. Enter submits, Shift+Enter adds a line and Escape closes it. What they typed
replaces `{{answer}}` in the `prompt` or `input`, and is empty when they typed nothing, so an
optional note doesn't cost an extra step; set `required` when the action needs it. Use it for a
note or a name that goes with one action, and an `input` for text that stays on screen. It can't be
combined with `confirm`.

```json
{"label": "Work on this", "command": "work-on", "input": "{{row.id}}|{{answer}}",
 "ask": {"label": "Extra context (optional)", "placeholder": "Anything to know first?", "submit": "Start"}}
```

#### Opening code, the diff, and confirming first

Instead of a prompt, an action (or menu entry) can open a file with `open` (`path` relative to the
project's folder or absolute, `line` from 1), or the project's uncommitted changes with
`diff: true`; both work without a message to you. A question's `location` adds a "Show code"
button. Give actions that are hard to undo a `confirm` question (and optionally
`confirm_detail`): Graft asks in a dialog, with the action's label as the confirm button, before
it runs.

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "title": "Ready to commit",
    "items": [
      {"type": "question", "id": "kr714-2", "title": "KR-714 #2", "text": "Keep the fallback sort?",
       "options": [{"label": "Keep", "recommended": true}, {"label": "Remove"}],
       "location": {"path": "src/Commissions/MyCommissionPlans.vue", "line": 88}},
      {"type": "group", "layout": "row", "items": [
        {"type": "button", "label": "Commit and push", "style": "primary",
         "prompt": "Commit the three work items and push.",
         "confirm": "Commit 3 work items and push to origin/main?",
         "confirm_detail": "430 tests and 6 e2e specs pass."},
        {"type": "button", "label": "View diff", "icon": "file_code", "diff": true}
      ]}
    ]
  }
}
```

#### Runs: prompts for another conversation

To keep one coordinating conversation per piece of work, give a prompt action a `run`: an id for
the work, such as `kr-{{selected_ids}}`. The first click starts a new conversation with the prompt
(titled after the run) and links it to the run; later clicks send their prompt to that same
conversation, queued if it's busy, from whichever conversation the user is in. A `run` without a
`prompt` just opens the run's conversation. `new_conversation: true` always starts a fresh one.
Menu entries take the same fields. Tell the coordinating agent its run id in the prompt, so it
can use it on its own buttons.

```json
{"label": "Address selected", "style": "primary", "run": "kr-{{selected_ids}}",
 "prompt": "You coordinate run kr-{{selected_ids}}. Address these reviews:\n{{selected}}"}
```

### Steps

The stages of a process, with the current one highlighted. States: `pending` (default),
`current`, `done`, `error`, `skipped`; `detail` shows on hover. In the band it's a dropdown
labelled with the current step.

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "items": [
      {"type": "steps", "steps": [
        {"label": "Pick", "state": "done"},
        {"label": "Analyze", "state": "done"},
        {"label": "Decide", "state": "current", "detail": "1 question"},
        {"label": "Fix"},
        {"label": "Commit"},
        {"label": "Re-review"}
      ]}
    ]
  }
}
```

### Needing the user

When a slot needs the user, set the content's `attention` to a few words (`Ready to commit`).
Unanswered questions count on their own. Graft then badges the mod in the side panel, switches
the panel to it, and sends a system notification when Graft isn't focused. Use it only for things
the user has to do, never for progress, and clear it once they've acted, so a badge always means
"something needs you".

### Group

A ready-made box: keeps items together under an optional title. `layout` is `column`
(default) or `row` (the band always uses a row). With `collapsible`, the user can fold it; `collapsed` sets the starting state. Give it an `id` so the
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

A button that opens a dropdown. Each entry opens a `url`, sends a `prompt`, or runs one of the
mod's commands with `command` (and optional `input`); `detail` shows on the right in the entry's
`tone`. `kind` can be `entry` (default), `header` or `separator`.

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

Rows with a title, subtitle, icon and pills. When clicked, a row opens its `url`, sends its
`prompt`, or, with a `menu`, opens a dropdown of entries (the same entries as a Menu, so each can
open a url, send a prompt or run a command). A row can also have small `actions` at the end. In
the band a list is a dropdown labelled with its `title`, where each row's menu lists under the
row. `empty_text` shows when there are no rows. Row prompts, menu entries and actions can use
`{{row.id}}`, `{{row.title}}` and `{{row.url}}`.

Prefer a `menu` when a row has several things to do; it keeps the row clean:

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
         "actions": [{"label": "Rerun", "style": "subtle", "prompt": "Rerun {{row.id}}."}]},
        {"id": "PRJ-482", "title": "PRJ-482", "subtitle": "Retry failed exports",
         "pills": [{"label": "In review", "tone": "warning"}],
         "menu": [
           {"label": "Open in browser", "icon": "arrow_up_right", "url": "https://example.com/issues/PRJ-482"},
           {"label": "Work on this", "icon": "sparkle", "prompt": "Let's work on {{row.id}}."},
           {"kind": "separator"},
           {"label": "Resolve", "icon": "check", "command": "resolve", "input": "{{row.id}}"}
         ]}
      ]}
    ]
  }
}
```

With `selectable`, each row gets a checkbox and the list's own `actions` work on the ticked rows.
Give the list an `id` so the ticks survive your updates. Use it for "pick some of these, then act
on them":

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "items": [
      {"type": "list", "id": "reviews", "title": "Unresolved reviews", "selectable": true,
       "actions": [
         {"label": "Address selected", "style": "primary",
          "prompt": "Address these reviews together:\n{{selected}}"}
       ],
       "rows": [
         {"id": "KR-715", "title": "KR-715", "subtitle": "NMO-2825 · 4 items", "pills": [{"label": "Medium", "tone": "error"}]},
         {"id": "KR-714", "title": "KR-714", "subtitle": "NMO-2826 · 2 items", "pills": [{"label": "Low", "tone": "muted"}]}
       ]}
    ]
  }
}
```

### Forms: input and select

An `input` is a text box; a `select` lets the user pick options, as a row of toggle buttons
(`style: buttons`, the default) or a dropdown (`style: dropdown`), one at a time or several with
`multiple`. Buttons in the same slot read them with `{{input.<id>}}` (several picked values are
comma-separated). Ids must be unique among a slot's inputs and selects. An input's `value` is its
starting text, such as a proposed commit message; sending a different `value` later replaces what
the user typed, so leave it unchanged to keep their edits.

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "items": [
      {"type": "input", "id": "msg_2825", "label": "NMO-2825 commit message",
       "value": "kr: collapse single-bracket tiered rules"},
      {"type": "select", "id": "push", "label": "After committing",
       "options": [{"value": "push", "label": "Push"}, {"value": "keep", "label": "Keep local"}],
       "selected": ["push"]},
      {"type": "select", "id": "reviews", "label": "Reviews", "style": "dropdown", "multiple": true,
       "options": [{"label": "KR-713"}, {"label": "KR-714"}, {"label": "KR-715"}]},
      {"type": "button", "label": "Commit", "style": "primary",
       "prompt": "Commit NMO-2825 with the message \"{{input.msg_2825}}\", then {{input.push}}."}
    ]
  }
}
```

A select's `actions` act on what was picked: they sit at the end of its dropdown, after a line,
or after its toggle buttons, and read the picks with `{{input.<id>}}`. An action that uses that
placeholder stays disabled until something is picked. A `multiple` dropdown stays open while the
user ticks options, and closes when one of its actions runs. This makes a compact
"pick some, then act" control that fits in the band:

```json
{
  "mod_id": "my-mod",
  "slot": "band",
  "content": {
    "plain": true,
    "items": [
      {"type": "select", "id": "reviews", "label": "Karen", "style": "dropdown", "multiple": true,
       "options": [
         {"value": "KR-715", "label": "KR-715 · NMO-2825", "detail": "Medium"},
         {"value": "KR-714", "label": "KR-714 · NMO-2826", "detail": "Low"}
       ],
       "actions": [
         {"label": "Address selected", "icon": "sparkle", "style": "primary",
          "prompt": "Address these Karen reviews as one review run: {{input.reviews}}"},
         {"label": "Address all", "prompt": "Address all my unresolved Karen reviews as one review run."}
       ]}
    ]
  }
}
```

### Question

Ask the user something without stopping your work. A `question` shows the text, its `options` as
buttons (mark the one you recommend with `recommended` and put it first) and, unless
`allow_text` is false, a box for any other answer. When the user answers, Graft sends you a message
`Answer to question <id> (<title>): <answer>` (change it with `prompt`, using `{{answer}}`,
`{{question.id}}` and `{{question.title}}`). If you're busy, the message waits in the queue and
reaches you when your current turn ends, so keep working on what doesn't depend on it.

Use a new `id` for every question. Once you have the answer, set the question's `answer` (or
remove it) when you next update the slot. Collect questions from your subagents and ask them here
yourself; subagents shouldn't ask the user directly.

```json
{
  "mod_id": "my-mod",
  "slot": "panel",
  "content": {
    "title": "Needs you",
    "items": [
      {"type": "question", "id": "kr714-1", "title": "KR-714 #1 · My Commissions sort",
       "text": "The top table sorts by Commission; the reviewer reads the spec as GP. The admin's first level also sorts by Commission.",
       "options": [
         {"label": "Won't fix", "recommended": true, "detail": "Keeps both tables consistent"},
         {"label": "Fix: sort by GP"}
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
Set `"busy": true` on a card while work on it is under way, such as a subagent fixing it: Graft
animates its progress bar and puts a breathing dot beside its status, so the user sees that
something is happening. Set it back to `false` when the work stops or waits for the user.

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

Cards can carry a `group` (cards with the same group are drawn together under it, such as the
area or files they touch) and `pills` (small labels next to the title, such as
`shares Ledger.cs` or `same as KR-713 #2`), so overlaps are visible at a glance.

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
  Start with one short paragraph that says when to use the mod (its triggers and scope): agents
  see only that paragraph until they call `mod_instructions`.

### Scope: shared by the project

By default every conversation has its own slots. With `"scope": "project"`, a mod's slots are
shared by every conversation in the project and kept across restarts: a change from any
conversation (or its subagents) shows in all of them, even while that conversation isn't on
screen. Use it for a board that one coordinating conversation fills while the user works in
others. Answers to a shared slot's questions go to the conversation that last changed the slot.

```json
{
  "mod": {
    "id": "review-runs",
    "name": "Review Runs",
    "icon": "sparkle",
    "slots": ["panel"],
    "scope": "project",
    "instructions": "When you coordinate a review run, keep the panel's `lanes` cards block current: one card per review, its stage as the status. Ask the user only the questions you're unsure about, as question items."
  },
  "replace": false
}
```

### Startup content

A mod can show something the moment a conversation opens, before any agent acts, with
`startup`. Use it when the user wants the mod always there, for example a side panel that opens
with every conversation. It's static, so give it buttons that ask the agent for live data:

```json
{
  "mod": {
    "id": "my-work",
    "name": "My Work",
    "icon": "list_todo",
    "slots": ["panel"],
    "instructions": "When the user asks to show their work, replace the panel with their open issues from the tracker as a list.",
    "startup": {
      "panel": {
        "title": "My work",
        "actions": [{"label": "Load", "prompt": "Show my work", "icon": "rotate_cw", "style": "primary"}],
        "items": [
          {"type": "text", "text": "Load your open issues and reviews.", "tone": "muted"},
          {"type": "menu", "label": "Open", "icon": "link", "entries": [
            {"label": "Issue tracker", "url": "https://tracker.example.com/mine"},
            {"label": "Reviews", "url": "https://reviews.example.com/mine"}
          ]}
        ]
      }
    }
  },
  "replace": false
}
```

- `startup.band` and `startup.panel` take the same content as `set_mod_slot`, and only for slots
  the mod declares.
- It shows in every conversation until the agent replaces it with `set_mod_slot`, patches its
  cards with `update_mod_cards`, or clears the slot. Future agents see it in their instructions.
- For live data as soon as a conversation opens, add `startup.command` (see "Commands"). Graft
  never sends you a prompt on its own.

### Commands

A button that sends a prompt starts a turn for you, which is slow and fills the chat. For
anything a button can do on its own, such as reloading data from an API, changing a record or
running a script, give the mod `commands` and point buttons at them with `command`. Graft runs
them directly; you aren't involved.

```json
{
  "mod": {
    "id": "build-status",
    "name": "Build Status",
    "icon": "rotate_cw",
    "slots": ["panel"],
    "instructions": "The panel fills itself from the refresh command. When the user asks about a failing build, read the panel's content and investigate.",
    "commands": {
      "refresh": {"run": ["python3", "build-status/refresh.py"], "running_label": "Loading builds…", "timeout_seconds": 30},
      "rerun": {"run": ["python3", "build-status/rerun.py"]}
    },
    "startup": {
      "command": "refresh",
      "panel": {
        "title": "Builds",
        "actions": [{"label": "Refresh", "command": "refresh", "icon": "rotate_cw"}],
        "items": [{"type": "text", "text": "Loading…", "tone": "muted"}]
      }
    }
  },
  "replace": false
}
```

- `run`: the program and its arguments. It runs in the mods folder (given in the server
  instructions), so keep a mod's scripts in a folder named after it there and refer to them by
  relative path; a leading `~/` is the home folder. Write the scripts with your file tools before
  you call `save_mod`, and test them by running them.
- `slot`: the slot its output changes. Defaults to the slot of the clicked button, or the mod's
  only slot; required for `startup.command` when the mod has both slots.
- `refresh_seconds`: runs the command again that many seconds (15 to 86400) after each run,
  with the same input, while the conversation is on screen. Use it for data that changes on its
  own, such as a list of reviews.
- `watch`: files or folders (relative to the mods folder, or `~/`) whose changes run the command
  again with the input of its last run, while the conversation is on screen. Point it at the
  folder where the mod's scripts keep state, so the slot redraws itself a moment after a script
  changes it, and you never resend the slot yourself. The command must not write to what it
  watches.
- `running_label`: shown at the top of the slot while it runs. `timeout_seconds`: 1 to 600,
  default 60.
- `startup.command`: runs every time a conversation opens, so the slot shows live data without
  anyone asking. Keep it quick.

Graft passes the command `GRAFT_MOD_ID`, `GRAFT_SLOT`, `GRAFT_INPUT` (the button's `input`),
`GRAFT_PROJECT_DIR` (the project's folder), `GRAFT_SESSION_ID` (the agent's id for the
conversation, when it has one) and `GRAFT_CONTENT` (the slot's current content as JSON) as
environment variables. The command prints nothing, or one JSON object:

```json
{"content": {"title": "Builds", "items": [{"type": "pill", "label": "main: passing", "tone": "success"}]}, "message": "Updated just now"}
```

- `content`: replaces the slot (the same format as `set_mod_slot`), `clear: true` clears it.
- `cards`: `{"cards_id": …, "upsert": […], "remove": […]}` changes cards in place.
- `message`: a short note shown at the top of the slot.
- `url`: opened in the browser. `prompt`: sent to you as the user's next message, for work only
  you can do.
- Display text (titles, subtitles, labels, details, text and bodies) that is longer than its
  limit is cut with an ellipsis instead of failing the output; ids, prompts and URLs still must
  fit.
- `refresh_seconds`: runs the slot's refreshing command again after that many seconds (15 to
  86400) instead of its own `refresh_seconds`, for the next run only. Print it from a refresh
  while something settles, such as a commit and push in progress, to watch it closely, and leave
  it out once it has settled to go back to the usual pace.

A non-zero exit shows the command's error output in the slot. A command's change stays until you
change that slot again with `set_mod_slot` or `update_mod_cards`. Commands run with the user's
own permissions, so scripts need their own credentials, such as an API token the user keeps in an
environment variable or a file outside the mod; never write secrets into the mod or its scripts.
Buttons may only name commands the mod declares.

`save_mod` won't overwrite an existing mod unless you pass `replace: true`; ask the user first.
The mod applies to conversations started after it's saved, not this one; tell the user to start
a new conversation to try it.
