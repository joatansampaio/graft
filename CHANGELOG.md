# Changelog

What Graft adds on top of Zed, newest first. Zed's own changes are not listed, only the merges.

Add new work under "Unreleased" as it lands. Move it under a date heading when you push it.

## Unreleased

## 2026-12-31

### Changed

- The mouse wheel zooms in the image dialog. Hold Alt to move the image with it.

## 2026-12-30

### Added

- **Mod actions can ask for text.** A button or menu entry of a mod can open a small floating text box before it runs, for an optional note or a name.
- **Agents can watch videos on Windows.** The new `view_video` tool lets an agent look at a video file, such as a screen recording you share: it gets frames labeled with their times and can look closer at a short moment. Videos are decoded on your computer, not uploaded.

### Fixed

- Multi-line text boxes in mods show what you type.
- Agents and their subagents start faster. Graft's own tools now take about 3,500 tokens of every request instead of about 29,000: the mod slot tools only appear when a mod is turned on, and `save_mod` no longer carries every component's description. A local model's subagent test went from 84 to 37 seconds.

## 2026-12-29

### Fixed

- Live pages change their height smoothly. They no longer flash a scrollbar or a stretched picture, and they stay in place when you click in them.

## 2026-12-28

### Added

- **Steer Claude while it works.** Enter sends your message into the running turn, and Claude reads it at its next step without stopping. Ctrl-Alt-Enter queues the message until Claude finishes, as before.
- **Live pages in the conversation.** Agents can show charts, diagrams, animations and interactive pages in the chat, in your theme's colors. D3 and Chart.js come with Graft. The pages are shut off from the network and from your files.
- **Draw on images.** The image dialog has a square, a circle, an arrow, a highlight and text, with a choice of color and thickness. A hand moves what you drew, and undo takes it back. The copy button copies the image with the drawings.
- **Copy an image** from the image viewer and the image dialog.
- **Sessions without a project.** A button at the bottom of the sidebar starts one. The agent can suggest the project that fits, with a button that continues there.
- **Mod styles.** Boxes, stats, list rows and cards take gradients, borders, accent bars, shadows and a glow. Stats can be clicked.

### Changed

- Each command an agent runs shows as one line until you open it.

### Fixed

- New icons no longer go missing from release builds.

## 2026-12-18

### Added

- **Animated progress** on mod cards while their work is under way.

## 2026-12-17

### Added

- **Session notes:** a small notepad for each session that saves as you type.
- **Session folders** in the sidebar, with icons and highlight colors for folders and sessions.
- **Single file mode** in every diff view, not only in Uncommitted Changes.
- SQL Server connections can use a connection string, and the panel remembers which folders are open.
- The browser helper, which shows web pages inside Graft, builds and runs on Windows.

### Changed

- Mods redraw faster: a command can watch files and run again when they change.
- The agent panel's zoom is kept across restarts, and the mods side panel has its own zoom.
- An image shows once in a conversation, and a click opens it in a dialog with zoom and pan.

### Fixed

- A mod's refresh no longer stops a command that you started.
- On Windows, a second launch no longer waits forever for an instance that quit.

## 2026-12-16

### Added

- **Side questions:** ask about a conversation without interrupting the agent.
- **Subagents in the sidebar,** live under their session.
- Mod buttons can open a subagent's view, and mod commands can set when they run next.

### Changed

- Graft reloads the SQL Server connections file when it changes.

## 2026-12-15

### Added

- **SQL Server panel** with connections in nested folders, a query runner and a results grid.
- Sign-in to Azure SQL with Microsoft Entra ID and MFA.
- Completions for tables, views and columns, and a viewer for JSON cells.
- A built-in SQL language with syntax highlighting.
- Mods can lay out their own content with boxes, and selects can have actions.
- Table columns can be resized from the header's edge.

### Changed

- Graft builds on the stable channel by default.

## 2026-12-14

### Added

- **More for mods:** text boxes, selects, lists with checkboxes, questions, steps, card groups, pill colors and pill menus.
- Mod buttons can open files and the diff, and can ask you to confirm first.
- Mods can share content across a project, and send prompts to the conversation that does the work.
- The mods side panel can be resized and moved to the other side.
- Single file mode for the Uncommitted Changes diff.
- Merged Zed's `main`.

## 2026-12-13

### Added

- Mods can open on their own and run commands from their buttons.
- List rows in mods can open a menu.

## 2026-12-11

### Added

- **Mods:** live UI that agents fill around a conversation, in a band above the message box and in a side panel with cards, tabs, lists and tables.
- Agents offer choices as buttons.

### Changed

- Runs of tool calls fold into one line that opens on click.

### Fixed

- Saved conversations are no longer deleted as drafts while they load.
- Small images no longer grow to the panel's width.

## 2026-12-10

### Added

- **Images in the conversation,** for images that agents make or mention.
- **HTML pages** that agents mention open in your browser or in a Graft tab.
- Settings for the title bar's project and branch colors, and for the size of status bar icons.
- `script/graft-check`, which checks that Graft keeps its features after a merge.
- A `graft` build profile for faster local builds.
- Merged Zed's `main`.

## 2026-12-07

- **Graft starts,** based on Zed, with no account and no telemetry.
- Merged Zed's `main`.
