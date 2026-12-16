<p align="center">
  <img src="crates/zed/resources/app-icon.png" alt="Graft icon" width="128">
</p>

# Graft

*By a few developers from Fargo*

Graft is a code editor grafted onto [Zed](https://github.com/zed-industries/zed). It keeps Zed's speed and editing, regularly merges in Zed's latest work, and adds what we want from an editor: AI agents you bring yourself, live UI around agent conversations, a SQL Server client, and no account or telemetry.

## Features

### No account, no telemetry

- No sign-in anywhere: the title bar, the collaboration panel and the global sign-in action are gone.
- Zed's hosted AI and its built-in agent are removed. You use your own agents and models.
- Crash reports, usage metrics, auto-update and edit predictions are off by default.

### Agents

- **Bring your own agent.** Run Claude, Codex, Cursor or any other agent that speaks the Agent Client Protocol. Status bar buttons start a new thread with each installed agent.
- **Mods.** Put live UI around a conversation that the agent fills from your tools: a band above the message box and a side panel with lists, tabs, dashboards and cards that subagents update as they work. Buttons, menus and list rows send prompts back to the agent. Ask an agent to make a mod for you; see [Mods](docs/src/ai/mods.md).
- **Clickable choices.** Agents offer choices as buttons, with a field for a typed answer.
- **Tidier threads.** Runs of tool calls fold into one line, like "Ran 6 commands, read 2 files", that opens on click.
- **Images.** Images that agents produce or mention show in the conversation at full width and open in the image viewer.
- **Pages.** HTML files that agents mention get an "Open in Browser" button, and, with the optional browser helper built, an "Open in Tab" button that shows the page inside Graft.

### SQL Server

- A **SQL Server panel** keeps connections in nested folders, with drag and drop, and passwords saved in the system keychain.
- Sign in with a SQL login, or with **Microsoft Entra ID and MFA** for Azure SQL. One browser sign-in serves every database of the account.
- Run the selection or the whole file with `ctrl-enter` or the play button. Results open in a grid below the editor. Server errors point at the right lines.
- **Completions** for tables, views, columns, schemas and aliases load as soon as a query editor connects.
- JSON cells open formatted in a dialog, or in a new tab.
- A built-in SQL language with syntax highlighting.

### Git and the workspace

- **Single file diff:** limit the Uncommitted Changes diff to the file picked in the Git panel.
- A warning when a commit title runs past its maximum length.
- Colors for the project and branch names in the title bar (`title_bar.project_name_color`, `title_bar.branch_name_color`).
- A size setting for status bar icons (`status_bar.icon_size`).
- Resizable table columns.

## Building and installing

Graft builds like Zed. See [Building for Linux](docs/src/development/linux.md) for the system libraries it needs.

To build and install on Linux:

```sh
script/install-linux
```

This installs Graft to `~/.local/graft.app`, the `graft` command to `~/.local/bin/graft`, and a "Graft" entry in your app launcher. Graft keeps its own settings in `~/.config/graft`, apart from Zed's, so it can sit alongside an installed Zed.

For a debug build while working on Graft:

```sh
cargo run
```

## Keeping up with Zed

Graft regularly merges Zed's main branch. After a merge, `script/graft-check` checks that Graft is still Graft: its name, its privacy defaults and its own features. Run `script/graft-check --tests` to also run the tests for Graft's features.

## License

GPL-3.0-or-later, with Apache-2.0 components where marked. See [LICENSE-GPL](./LICENSE-GPL) and [LICENSE-APACHE](./LICENSE-APACHE).
