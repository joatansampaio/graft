use crate::{
    GUIDE_TOOL_NAME, INSTRUCTIONS_TOOL_NAME, InstalledMod, LIST_PROJECTS_TOOL_NAME,
    MCP_SERVER_NAME, ModManifest, PROJECTS_FILE_FLAG, SAVE_MOD_TOOL_NAME, SET_SLOT_TOOL_NAME,
    SHOW_VISUALIZATION_TOOL_NAME, SUGGEST_PROJECT_TOOL_NAME, SaveModInput, SetSlotInput,
    ShowVisualizationInput, SlotName, SuggestProjectInput, UPDATE_CARDS_TOOL_NAME,
    UpdateCardsInput, load_mods,
};
use anyhow::{Context as _, Result, bail};
use collections::HashSet;
use serde_json::{Value, json};
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};

/// Makes Graft's binary act as the stdio MCP server that agents call to fill mod slots.
pub const MCP_SERVER_FLAG: &str = "--mods-mcp";

const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

/// Agents cut a server's instructions short (Claude Code keeps about 2,000 characters), so the
/// server instructions name each mod with its first paragraph only, and `mod_instructions`
/// returns the rest.
const MOD_SUMMARY_CHARS: usize = 400;

/// The full reference that `mod_guide` returns: every component, with examples and patterns.
pub const MOD_GUIDE: &str = include_str!("../guide.md");

/// Runs the mods MCP server and exits when the process was started with [`MCP_SERVER_FLAG`].
/// Must run before Graft parses its own arguments.
pub fn run_mcp_server_if_invoked() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(MCP_SERVER_FLAG) {
        return;
    }
    let exit_code = match run(args.collect()) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{MCP_SERVER_NAME}: {error:#}");
            1
        }
    };
    std::process::exit(exit_code);
}

fn run(args: Vec<String>) -> Result<()> {
    let Arguments {
        mods_dir,
        hidden,
        projects_file,
    } = parse_args(args)?;
    let (mods, errors) = load_mods(&mods_dir);
    for error in errors {
        eprintln!("{MCP_SERVER_NAME}: {error}");
    }
    let mut server = Server::new(mods_dir, mods, hidden);
    server.projects_file = projects_file;

    let stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lines() {
        let line = line.context("reading from stdin")?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = server.handle_message(&line) {
            writeln!(stdout, "{response}").context("writing to stdout")?;
            stdout.flush().context("flushing stdout")?;
        }
    }
    Ok(())
}

struct Arguments {
    mods_dir: PathBuf,
    hidden: HashSet<String>,
    projects_file: Option<PathBuf>,
}

fn parse_args(args: Vec<String>) -> Result<Arguments> {
    let mut mods_dir = None;
    let mut projects_file = None;
    let mut hidden = HashSet::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mods-dir" => {
                mods_dir = Some(PathBuf::from(
                    args.next().context("--mods-dir needs a path")?,
                ));
            }
            "--hide" => {
                hidden.insert(args.next().context("--hide needs a mod id")?);
            }
            PROJECTS_FILE_FLAG => {
                projects_file = Some(PathBuf::from(
                    args.next().context("--projects-file needs a path")?,
                ));
            }
            other => bail!("unknown argument {other:?}"),
        }
    }
    Ok(Arguments {
        mods_dir: mods_dir.unwrap_or_else(crate::mods_dir),
        hidden,
        projects_file,
    })
}

struct Server {
    mods_dir: PathBuf,
    mods: Vec<InstalledMod>,
    hidden: HashSet<String>,
    /// Lists the user's projects. Only set in a session that has no project itself.
    projects_file: Option<PathBuf>,
}

impl Server {
    fn new(mods_dir: PathBuf, mods: Vec<InstalledMod>, hidden: HashSet<String>) -> Self {
        Self {
            mods_dir,
            mods,
            hidden,
            projects_file: None,
        }
    }

    fn tools(&self) -> Vec<Value> {
        let mut tools = Vec::new();
        // Their schemas describe every slot component and cost an agent about 17,000 tokens of
        // context per request, which only pays off when there is a mod to fill.
        if self.visible_mods().next().is_some() {
            tools.push(set_slot_tool());
            tools.push(update_cards_tool());
        }
        tools.extend([
            save_mod_tool(),
            guide_tool(),
            instructions_tool(),
            show_visualization_tool(),
        ]);
        #[cfg(windows)]
        tools.push(view_video_tool());
        if self.projects_file.is_some() {
            tools.push(list_projects_tool());
            tools.push(suggest_project_tool());
        }
        tools
    }

    fn visible_mods(&self) -> impl Iterator<Item = &InstalledMod> {
        self.mods
            .iter()
            .filter(|installed| !self.hidden.contains(&installed.manifest.id))
    }

    /// Returns the response to send, or `None` for notifications and stray responses.
    fn handle_message(&self, line: &str) -> Option<String> {
        let message = match serde_json::from_str::<Value>(line) {
            Ok(message) => message,
            Err(error) => {
                return Some(error_response(
                    Value::Null,
                    -32700,
                    &format!("parse error: {error}"),
                ));
            }
        };
        let id = message.get("id").cloned()?;
        let method = message.get("method").and_then(Value::as_str)?;
        let params = message.get("params").cloned().unwrap_or(Value::Null);

        let result = match method {
            "initialize" => self.initialize(&params),
            "ping" => json!({}),
            "tools/list" => json!({ "tools": self.tools() }),
            "tools/call" => self.call_tool(&params),
            "resources/list" => json!({ "resources": [] }),
            "prompts/list" => json!({ "prompts": [] }),
            other => {
                return Some(error_response(
                    id,
                    -32601,
                    &format!("method not found: {other}"),
                ));
            }
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
    }

    fn initialize(&self, params: &Value) -> Value {
        let protocol_version = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_PROTOCOL_VERSION);
        json!({
            "protocolVersion": protocol_version,
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": MCP_SERVER_NAME,
                "version": env!("CARGO_PKG_VERSION"),
            },
            "instructions": self.instructions(),
        })
    }

    fn instructions(&self) -> String {
        let mut instructions = String::new();
        if self.projects_file.is_some() {
            instructions.push_str(
                "The user started this session without a project: its folder is a scratch space \
                 that such sessions share. Answer general questions right here. When the request \
                 is about one of the user's projects, find it with list_projects, then call \
                 suggest_project, which gives the user a button to continue there. Don't change a \
                 project's files from here unless the user asks for that.\n\n",
            );
        }
        instructions.push_str(
            "Graft, the editor the user is chatting in, has mods: UI around this conversation \
             that you fill, in the `band` (a strip above the message box) and the `panel` (a \
             side panel). set_mod_slot replaces a slot's content; update_mod_cards changes \
             single cards, and subagents can call it too; mod_guide is the component reference, \
             to read before you build content; save_mod creates or changes a mod when the user \
             asks. Don't narrate these calls.\n\n",
        );
        instructions.push_str(&format!(
            "Installed mods, from {}. Each line says when to use the mod. Before you do anything \
             for a mod, call mod_instructions with its mod_id and follow what it returns.\n",
            self.mods_dir.display()
        ));
        let mut any = false;
        for installed in self.visible_mods() {
            any = true;
            let manifest = &installed.manifest;
            instructions.push_str(&format!(
                "- {} (mod_id `{}`, {}): {}\n",
                manifest.name,
                manifest.id,
                slot_list(manifest),
                mod_summary(manifest)
            ));
        }
        if !any {
            instructions.push_str("None are turned on.\n");
        }
        instructions
    }

    /// Everything an agent needs to work with one mod: its instructions, scope, commands and
    /// startup content.
    fn mod_instructions(&self, arguments: Value) -> Result<String> {
        let input = serde_json::from_value::<InstructionsInput>(arguments)
            .context("the arguments don't match the tool's input schema")?;
        let Some(installed) = self
            .visible_mods()
            .find(|installed| installed.manifest.id == input.mod_id)
        else {
            let ids = self
                .visible_mods()
                .map(|installed| format!("`{}`", installed.manifest.id))
                .collect::<Vec<_>>();
            bail!(
                "no mod with id {:?} is turned on; the mods are {}",
                input.mod_id,
                if ids.is_empty() {
                    "none".to_string()
                } else {
                    ids.join(", ")
                }
            );
        };
        let manifest = &installed.manifest;
        let mut text = format!(
            "# {} (mod_id `{}`, slots: {})\n",
            manifest.name,
            manifest.id,
            slot_list(manifest)
        );
        if manifest.scope == crate::ModScope::Project {
            text.push_str(
                "Every conversation in the project shares this mod: your changes show in all of \
                 them, and other conversations may change it too.\n",
            );
        }
        text.push_str(&format!("\n{}\n", manifest.instructions));
        if !manifest.commands.is_empty() {
            let names = manifest
                .commands
                .keys()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            text.push_str(&format!(
                "\nIts buttons can run these commands directly, with `command` instead of \
                 `prompt`: {names}.\n"
            ));
        }
        for slot in [SlotName::Band, SlotName::Panel] {
            if let Some(content) = manifest.startup.get(slot)
                && let Ok(json) = serde_json::to_string(content)
            {
                text.push_str(&format!(
                    "\nUntil you change it, the {} shows this startup content: {json}\n",
                    slot.label()
                ));
            }
        }
        Ok(text)
    }

    fn call_tool(&self, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
        // Unlike the other tools, it answers with images.
        #[cfg(windows)]
        if name == crate::video::VIEW_VIDEO_TOOL_NAME {
            return match crate::video::view_video(arguments) {
                Ok(content) => json!({ "content": content, "isError": false }),
                Err(error) => tool_result(true, &format!("{error:#}")),
            };
        }
        let result = match name {
            SET_SLOT_TOOL_NAME => self.check_set_slot(arguments),
            UPDATE_CARDS_TOOL_NAME => self.check_update_cards(arguments),
            SAVE_MOD_TOOL_NAME => self.save_mod(arguments),
            GUIDE_TOOL_NAME => Ok(MOD_GUIDE.to_string()),
            INSTRUCTIONS_TOOL_NAME => self.mod_instructions(arguments),
            SHOW_VISUALIZATION_TOOL_NAME => check_visualization(arguments),
            LIST_PROJECTS_TOOL_NAME if let Some(projects_file) = &self.projects_file => {
                crate::projectless::list_projects(projects_file)
            }
            SUGGEST_PROJECT_TOOL_NAME if self.projects_file.is_some() => {
                check_suggested_project(arguments)
            }
            _ => return tool_result(true, &format!("unknown tool {name:?}")),
        };
        match result {
            Ok(message) => tool_result(false, &message),
            Err(error) => tool_result(true, &format!("{error:#}")),
        }
    }

    fn save_mod(&self, arguments: Value) -> Result<String> {
        let input = serde_json::from_value::<SaveModInput>(arguments)
            .context("the arguments don't match the tool's input schema")?;
        let (manifest, path) = save_mod_file(&self.mods_dir, input)?;
        Ok(format!(
            "Saved the {} mod to {}. Graft loaded it, and new conversations get its \
             instructions; this one doesn't. Tell the user to start a new conversation to try it.",
            manifest.name,
            path.display()
        ))
    }

    fn usable_mod(&self, mod_id: &str, slot: SlotName) -> Result<&InstalledMod> {
        let Some(installed) = self
            .mods
            .iter()
            .find(|installed| installed.manifest.id == mod_id)
        else {
            bail!("no mod with id {mod_id:?} is installed");
        };
        if self.hidden.contains(mod_id) {
            bail!(
                "the user turned the {} mod off; leave it alone",
                installed.manifest.name
            );
        }
        if !installed.manifest.slots.contains(&slot) {
            bail!(
                "the {} mod doesn't use the {} slot",
                installed.manifest.name,
                slot.label()
            );
        }
        Ok(installed)
    }

    // Slots are drawn by Graft from these calls' input in the conversation, so the server only
    // has to make sure that input is something Graft will draw.
    fn check_set_slot(&self, arguments: Value) -> Result<String> {
        let mut arguments = arguments;
        crate::fit_text_limits(&mut arguments);
        let input = serde_json::from_value::<SetSlotInput>(arguments)
            .context("the arguments don't match the tool's input schema")?;
        let installed = self.usable_mod(&input.mod_id, input.slot)?;
        match &input.content {
            Some(content) => {
                installed
                    .manifest
                    .check_commands(&content.validated_commands()?)?;
                Ok(format!(
                    "Showing {} content in the {} slot.",
                    installed.manifest.name,
                    input.slot.label()
                ))
            }
            None => Ok(format!(
                "Cleared the {} slot of {}.",
                input.slot.label(),
                installed.manifest.name
            )),
        }
    }

    fn check_update_cards(&self, arguments: Value) -> Result<String> {
        let mut arguments = arguments;
        crate::fit_text_limits(&mut arguments);
        let input = serde_json::from_value::<UpdateCardsInput>(arguments)
            .context("the arguments don't match the tool's input schema")?;
        let installed = self.usable_mod(&input.mod_id, input.slot)?;
        input.validate()?;
        for patch in &input.upsert {
            installed
                .manifest
                .check_commands(&patch.validated_commands()?)?;
        }
        Ok(format!(
            "Updated {} card(s) and removed {} in {}'s {} slot.",
            input.upsert.len(),
            input.remove.len(),
            installed.manifest.name,
            input.slot.label()
        ))
    }
}

fn set_slot_tool() -> Value {
    tool_definition(
        SET_SLOT_TOOL_NAME,
        schemars::schema_for!(SetSlotInput),
        "Show content in one of Graft's mod slots.",
    )
}

fn update_cards_tool() -> Value {
    tool_definition(
        UPDATE_CARDS_TOOL_NAME,
        schemars::schema_for!(UpdateCardsInput),
        "Add, change or remove cards in a mod's cards block.",
    )
}

/// Takes no input; returns the guide.
#[derive(serde::Deserialize, schemars::JsonSchema)]
struct GuideInput {}

fn guide_tool() -> Value {
    let mut tool = tool_definition(GUIDE_TOOL_NAME, schemars::schema_for!(GuideInput), "");
    tool["description"] = json!(
        "The full reference for Graft mods: every component with JSON examples, prompt \
         placeholders, how cards and subagents work together, layout advice for the band and \
         the side panel, and how to write a mod. Read it before building rich content or a mod."
    );
    tool["annotations"]["readOnlyHint"] = json!(true);
    tool
}

/// One mod's full instructions.
#[derive(serde::Deserialize, schemars::JsonSchema)]
struct InstructionsInput {
    /// The mod's id, as the server instructions list it.
    mod_id: String,
}

fn instructions_tool() -> Value {
    let mut tool = tool_definition(
        INSTRUCTIONS_TOOL_NAME,
        schemars::schema_for!(InstructionsInput),
        "",
    );
    tool["description"] = json!(
        "Returns one installed mod's full instructions, with its commands and startup content. \
         The server instructions show only when to use each mod; call this before you act for \
         one."
    );
    tool["annotations"]["readOnlyHint"] = json!(true);
    tool
}

fn show_visualization_tool() -> Value {
    let mut tool = tool_definition(
        SHOW_VISUALIZATION_TOOL_NAME,
        schemars::schema_for!(ShowVisualizationInput),
        "",
    );
    // It only shows a page that can't reach anything.
    tool["annotations"]["readOnlyHint"] = json!(true);
    tool
}

#[cfg(windows)]
fn view_video_tool() -> Value {
    let mut tool = tool_definition(
        crate::video::VIEW_VIDEO_TOOL_NAME,
        schemars::schema_for!(crate::video::ViewVideoInput),
        "",
    );
    tool["annotations"]["readOnlyHint"] = json!(true);
    tool
}

fn check_visualization(arguments: Value) -> Result<String> {
    serde_json::from_value::<ShowVisualizationInput>(arguments)
        .context("reading the visualization")?
        .check()?;
    Ok("The user sees the page in the conversation.".into())
}

#[derive(schemars::JsonSchema)]
struct ListProjectsInput {}

fn list_projects_tool() -> Value {
    let mut tool = tool_definition(
        LIST_PROJECTS_TOOL_NAME,
        schemars::schema_for!(ListProjectsInput),
        "Lists the folders of the projects the user opened in Graft, last used first.",
    );
    tool["annotations"]["readOnlyHint"] = json!(true);
    tool
}

fn suggest_project_tool() -> Value {
    let mut tool = tool_definition(
        SUGGEST_PROJECT_TOOL_NAME,
        schemars::schema_for!(SuggestProjectInput),
        "",
    );
    // It only shows a button.
    tool["annotations"]["readOnlyHint"] = json!(true);
    tool
}

fn check_suggested_project(arguments: Value) -> Result<String> {
    let input = serde_json::from_value::<SuggestProjectInput>(arguments)
        .context("reading the suggestion")?;
    input.check()?;
    Ok(format!(
        "The user now sees a button to continue in {}. End your turn: they decide.",
        input.path.display()
    ))
}

fn slot_list(manifest: &ModManifest) -> String {
    manifest
        .slots
        .iter()
        .map(|slot| slot.label())
        .collect::<Vec<_>>()
        .join(" and ")
}

/// A mod's first paragraph, which says when to use it, cut to [`MOD_SUMMARY_CHARS`].
fn mod_summary(manifest: &ModManifest) -> String {
    let first_paragraph = manifest
        .instructions
        .split("\n\n")
        .map(str::trim)
        .find(|paragraph| !paragraph.is_empty())
        .unwrap_or_default()
        .replace('\n', " ");
    let summary = if first_paragraph.is_empty() {
        manifest.description.clone()
    } else {
        first_paragraph
    };
    util::truncate_and_trailoff(&summary, MOD_SUMMARY_CHARS)
}

fn save_mod_tool() -> Value {
    let mut tool = tool_definition(
        SAVE_MOD_TOOL_NAME,
        schemars::schema_for!(SaveModInput),
        "Create or change one of the user's Graft mods.",
    );
    // The startup content would pull in the schema of every slot component, about 10,000 tokens
    // that every request carries. mod_guide documents the components, and saving checks them.
    tool["inputSchema"]["$defs"]["ModManifest"]["properties"]["startup"] = json!({
        "type": "object",
        "description": "What the mod shows as soon as a conversation opens, before the agent does \
            anything. Use it for a mod that should always be there, such as a side panel with a \
            \"Load my work\" button. Leave it out otherwise.",
        "properties": {
            "band": {
                "type": "object",
                "description": "Shown in the band: a slot content object, as set_mod_slot takes \
                    it. mod_guide lists its components. Only for mods that declare the band slot.",
            },
            "panel": {
                "type": "object",
                "description": "Shown in the side panel, so the panel opens with every \
                    conversation: a slot content object, as set_mod_slot takes it. mod_guide \
                    lists its components. Only for mods that declare the panel slot.",
            },
            "command": {
                "type": "string",
                "description": "A command from the mod's `commands` that runs whenever a \
                    conversation opens, so the slot fills with live data without asking the \
                    agent.",
            },
        },
        "additionalProperties": false,
    });
    remove_unreferenced_definitions(&mut tool["inputSchema"]);
    // With `replace`, it overwrites a mod file.
    tool["annotations"]["destructiveHint"] = json!(true);
    tool["annotations"]["idempotentHint"] = json!(false);
    tool
}

/// Drops the `$defs` entries that nothing outside `$defs`, directly or through other
/// definitions, refers to.
fn remove_unreferenced_definitions(schema: &mut Value) {
    fn collect_references(value: &Value, references: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    if key == "$ref"
                        && let Some(name) = child.as_str().and_then(|r| r.strip_prefix("#/$defs/"))
                    {
                        references.push(name.to_string());
                    } else {
                        collect_references(child, references);
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect_references(item, references);
                }
            }
            _ => {}
        }
    }

    let Some(definitions) = schema.get("$defs").and_then(Value::as_object).cloned() else {
        return;
    };
    let mut pending = Vec::new();
    if let Value::Object(map) = &*schema {
        for (key, child) in map {
            if key != "$defs" {
                collect_references(child, &mut pending);
            }
        }
    }
    let mut reachable = HashSet::default();
    while let Some(name) = pending.pop() {
        if reachable.insert(name.clone())
            && let Some(definition) = definitions.get(&name)
        {
            collect_references(definition, &mut pending);
        }
    }
    if let Some(Value::Object(definitions)) = schema.get_mut("$defs") {
        definitions.retain(|name, _| reachable.contains(name));
    }
}

fn tool_definition(name: &str, schema: schemars::Schema, fallback_description: &str) -> Value {
    let description = schema
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or(fallback_description)
        .to_string();
    json!({
        "name": name,
        "description": description,
        "inputSchema": schema,
        "annotations": {
            "readOnlyHint": false,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false,
        },
    })
}

/// The id of the mod loaded from `path`, if any.
fn existing_mods_at(mods_dir: &Path, path: &Path) -> Option<String> {
    let (mods, _) = load_mods(mods_dir);
    mods.into_iter()
        .find(|installed| installed.path == path)
        .map(|installed| installed.manifest.id)
}

/// Writes `<id>.json`, or replaces the file that already holds that id.
fn save_mod_file(mods_dir: &Path, input: SaveModInput) -> Result<(ModManifest, PathBuf)> {
    let text = serde_json::to_string_pretty(&input.manifest).context("serializing the mod")?;
    let manifest = ModManifest::parse(&text)?;

    let (existing_mods, _) = load_mods(mods_dir);
    let existing = existing_mods
        .iter()
        .find(|installed| installed.manifest.id == manifest.id)
        .cloned();
    let path = match existing {
        Some(existing) if !input.replace => bail!(
            "a mod with id {:?} already exists ({}); ask the user before replacing it, then \
             call save_mod again with replace: true, or pick another id",
            manifest.id,
            existing.path.display()
        ),
        Some(existing) => existing.path,
        None => {
            let path = mods_dir.join(format!("{}.json", manifest.id));
            if let Some(other) = existing_mods_at(mods_dir, &path) {
                bail!(
                    "{} holds the {:?} mod, so this mod can't use that file; pick another id",
                    path.display(),
                    other
                );
            }
            if path.exists() && !input.replace {
                bail!(
                    "{} exists but isn't a valid mod; ask the user before replacing it, then \
                     call save_mod again with replace: true",
                    path.display()
                );
            }
            path
        }
    };

    std::fs::create_dir_all(mods_dir)
        .with_context(|| format!("creating {}", mods_dir.display()))?;
    // Graft watches the folder, so write elsewhere first to never load a half-written file.
    let temporary_path = path.with_extension("json.partial");
    std::fs::write(&temporary_path, format!("{text}\n"))
        .with_context(|| format!("writing {}", temporary_path.display()))?;
    std::fs::rename(&temporary_path, &path)
        .with_context(|| format!("moving the mod into {}", path.display()))?;
    Ok((manifest, path))
}

fn tool_result(is_error: bool, text: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    })
}

fn error_response(id: Value, code: i64, message: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ModManifest, SlotName};

    fn test_server(hidden: &[&str]) -> Server {
        let manifest = ModManifest {
            id: "tickets".into(),
            name: "Tickets".into(),
            description: String::new(),
            icon: None,
            version: None,
            author: None,
            slots: vec![SlotName::Band],
            scope: Default::default(),
            instructions: "Show the ticket.".into(),
            startup: Default::default(),
            commands: Default::default(),
        };
        Server::new(
            PathBuf::from("/mods"),
            vec![InstalledMod {
                manifest,
                path: PathBuf::from("/mods/tickets.json"),
            }],
            hidden.iter().map(|id| id.to_string()).collect(),
        )
    }

    fn call(server: &Server, message: Value) -> Value {
        let response = server
            .handle_message(&message.to_string())
            .expect("a request gets a response");
        serde_json::from_str(&response).expect("response is JSON")
    }

    fn set_slot(server: &Server, arguments: Value) -> (bool, String) {
        let response = call(
            server,
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                   "params": {"name": SET_SLOT_TOOL_NAME, "arguments": arguments}}),
        );
        let result = &response["result"];
        (
            result["isError"].as_bool().unwrap_or(true),
            result["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        )
    }

    #[test]
    fn initializes_with_mod_instructions() {
        let server = test_server(&[]);
        let response = call(
            &server,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2025-03-26"}}),
        );
        assert_eq!(response["result"]["protocolVersion"], "2025-03-26");
        let instructions = response["result"]["instructions"].as_str().unwrap_or("");
        assert!(instructions.contains("mod_id `tickets`"));
        assert!(instructions.contains("Show the ticket."));

        let hidden = server_instructions(&["tickets"]);
        assert!(!hidden.contains("Show the ticket."));
    }

    #[test]
    fn instructions_stay_short_and_the_tool_returns_the_rest() {
        let dir = std::env::temp_dir().join(format!("graft-mods-summary-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create mods dir");
        let long_rest = "Details. ".repeat(2_000);
        std::fs::write(
            dir.join("work.json"),
            json!({
                "id": "work", "name": "Work", "slots": ["panel"],
                "instructions": format!("Use only in the TMLY repo.\n\n{long_rest}"),
                "commands": {"refresh": {"run": ["true"]}}
            })
            .to_string(),
        )
        .expect("write mod");
        let (mods, errors) = load_mods(&dir);
        assert!(errors.is_empty(), "{errors:?}");
        let server = Server::new(dir.clone(), mods, HashSet::default());
        let instructions = server.instructions();
        assert!(instructions.contains("- Work (mod_id `work`, panel): Use only in the TMLY repo."));
        assert!(!instructions.contains("Details."));
        assert!(
            instructions.len() < 2_000,
            "{} characters",
            instructions.len()
        );

        let full = server
            .mod_instructions(json!({"mod_id": "work"}))
            .expect("the mod's instructions");
        assert!(full.contains(&long_rest));
        assert!(full.contains("`refresh`"));
        assert!(
            server
                .mod_instructions(json!({"mod_id": "missing"}))
                .is_err()
        );
        std::fs::remove_dir_all(&dir).expect("remove mods dir");
    }

    fn server_instructions(hidden: &[&str]) -> String {
        test_server(hidden).instructions()
    }

    #[test]
    fn ignores_notifications_and_lists_the_tool() {
        let server = test_server(&[]);
        assert_eq!(
            server.handle_message(
                &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string()
            ),
            None
        );
        let response = call(
            &server,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        );
        assert_eq!(response["result"]["tools"][0]["name"], SET_SLOT_TOOL_NAME);
        let names = response["result"]["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|tool| tool["name"].as_str())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut expected = vec![
            SET_SLOT_TOOL_NAME,
            UPDATE_CARDS_TOOL_NAME,
            SAVE_MOD_TOOL_NAME,
            GUIDE_TOOL_NAME,
            INSTRUCTIONS_TOOL_NAME,
            SHOW_VISUALIZATION_TOOL_NAME,
        ];
        #[cfg(windows)]
        expected.push(crate::video::VIEW_VIDEO_TOOL_NAME);
        assert_eq!(names, expected);
        for tool in response["result"]["tools"].as_array().into_iter().flatten() {
            assert!(tool["inputSchema"].is_object(), "{tool}");
            assert!(
                tool["description"]
                    .as_str()
                    .is_some_and(|description| !description.is_empty()),
                "{tool}"
            );
        }
        assert!(response["result"]["tools"][0]["inputSchema"].is_object());
    }

    #[test]
    fn offers_slot_tools_only_with_a_mod_turned_on() {
        let names = |server: &Server| {
            server
                .tools()
                .iter()
                .filter_map(|tool| tool["name"].as_str().map(str::to_string))
                .collect::<Vec<_>>()
        };
        let with_mod = names(&test_server(&[]));
        assert!(with_mod.iter().any(|name| name == SET_SLOT_TOOL_NAME));
        assert!(with_mod.iter().any(|name| name == UPDATE_CARDS_TOOL_NAME));

        let server = test_server(&["tickets"]);
        let without_mod = names(&server);
        assert!(!without_mod.iter().any(|name| name == SET_SLOT_TOOL_NAME));
        assert!(!without_mod.iter().any(|name| name == UPDATE_CARDS_TOOL_NAME));
        assert!(without_mod.iter().any(|name| name == SAVE_MOD_TOOL_NAME));
        assert!(server.instructions().contains("None are turned on."));
    }

    #[test]
    fn save_mod_schema_stays_small_and_complete() {
        let tool = save_mod_tool();
        let size = tool.to_string().len();
        assert!(size < 16_000, "save_mod's definition is {size} characters");

        let schema = &tool["inputSchema"];
        let definitions = schema["$defs"].as_object().cloned().unwrap_or_default();
        assert!(definitions.contains_key("ModManifest"));
        assert!(!definitions.contains_key("SlotContent"));
        let mut references = Vec::<String>::new();
        let mut pending = vec![schema.clone()];
        while let Some(value) = pending.pop() {
            match value {
                Value::Object(map) => {
                    for (key, child) in map {
                        match child.as_str() {
                            Some(reference) if key == "$ref" => references.push(reference.into()),
                            _ => pending.push(child),
                        }
                    }
                }
                Value::Array(items) => pending.extend(items),
                _ => {}
            }
        }
        for reference in references {
            let name = reference.strip_prefix("#/$defs/").unwrap_or(&reference);
            assert!(definitions.contains_key(name), "dangling {reference}");
        }
    }

    #[test]
    fn checks_visualizations() {
        let server = test_server(&[]);
        let show = |arguments: Value| {
            let result = server
                .call_tool(&json!({"name": SHOW_VISUALIZATION_TOOL_NAME, "arguments": arguments}));
            let shows = crate::visualization_from_tool_call(None, Some(&arguments)).is_some();
            assert_eq!(result["isError"], !shows, "{result}");
            shows
        };
        assert!(show(json!({"title": "Sales", "html": "<p>1</p>"})));
        assert!(show(json!({
            "title": "Sales", "html": "<p>1</p>", "libraries": ["d3", "chart.js"], "height": 300
        })));
        assert!(!show(json!({"title": "Sales", "html": " "})));
        assert!(!show(
            json!({"title": "Sales", "html": "<p>1</p>", "libraries": ["jquery"]})
        ));
    }

    #[test]
    fn suggests_projects_only_in_a_session_without_one() {
        let folder = tempfile::tempdir().expect("a temporary folder");
        let project = folder.path().join("shop");
        std::fs::create_dir(&project).expect("a project folder");
        let projects_file = folder.path().join("projects.json");
        std::fs::write(
            &projects_file,
            json!([project, folder.path().join("deleted")]).to_string(),
        )
        .expect("the list of projects");

        let mut server = test_server(&[]);
        let suggest = |server: &Server, path: &Path| {
            server.call_tool(&json!({
                "name": SUGGEST_PROJECT_TOOL_NAME,
                "arguments": {"path": path, "reason": "It has the cart.", "handoff": "Fix the cart."},
            }))
        };
        assert_eq!(suggest(&server, &project)["isError"], true);
        assert!(!server.instructions().contains("suggest_project"));
        let tool_count = server.tools().len();

        server.projects_file = Some(projects_file);
        assert!(server.instructions().contains("suggest_project"));
        assert_eq!(server.tools().len(), tool_count + 2);
        let list = server.call_tool(&json!({"name": LIST_PROJECTS_TOOL_NAME}));
        let list = list["content"][0]["text"].as_str().unwrap_or_default();
        assert!(list.contains("shop"), "{list}");
        assert!(!list.contains("deleted"), "{list}");
        assert_eq!(suggest(&server, &project)["isError"], false);
        assert_eq!(suggest(&server, Path::new("shop"))["isError"], true);
        assert_eq!(
            suggest(&server, &folder.path().join("deleted"))["isError"],
            true
        );
    }

    #[test]
    fn checks_set_slot_calls() {
        let server = test_server(&[]);
        let content = json!({"title": "T-1", "items": [{"type": "pill", "label": "Open", "tone": "warning"}]});

        let (is_error, _) = set_slot(
            &server,
            json!({"mod_id": "tickets", "slot": "band", "content": content}),
        );
        assert!(!is_error);

        let (is_error, text) = set_slot(
            &server,
            json!({"mod_id": "tickets", "slot": "panel", "content": content}),
        );
        assert!(is_error);
        assert!(text.contains("panel"), "{text}");

        let (is_error, _) = set_slot(
            &server,
            json!({"mod_id": "missing", "slot": "band", "content": null}),
        );
        assert!(is_error);

        let (is_error, _) = set_slot(
            &server,
            json!({"mod_id": "tickets", "slot": "band", "content": {"url": "javascript:alert(1)"}}),
        );
        assert!(is_error);

        let (is_error, _) = set_slot(
            &test_server(&["tickets"]),
            json!({"mod_id": "tickets", "slot": "band", "content": null}),
        );
        assert!(is_error);
    }

    #[test]
    fn saves_mods_and_refuses_silent_overwrites() {
        let dir = std::env::temp_dir().join(format!("graft-save-mod-test-{}", std::process::id()));
        let server = Server::new(dir.clone(), Vec::new(), HashSet::default());
        let save = |name: &str, replace: bool| {
            let response = call(
                &server,
                json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
                       "params": {"name": SAVE_MOD_TOOL_NAME, "arguments": {
                           "mod": {"id": "issues", "name": name, "slots": ["band"],
                                   "instructions": "Show the issue."},
                           "replace": replace}}}),
            );
            (
                response["result"]["isError"].as_bool().unwrap_or(true),
                response["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
            )
        };

        let (is_error, text) = save("Issues", false);
        assert!(!is_error, "{text}");
        let (is_error, text) = save("Issues 2", false);
        assert!(is_error, "{text}");
        let (is_error, text) = save("Issues 2", true);
        assert!(!is_error, "{text}");

        std::fs::write(
            dir.join("other.json"),
            r#"{"id": "different", "name": "Other", "slots": ["band"], "instructions": "x"}"#,
        )
        .expect("write other mod");
        std::fs::rename(dir.join("other.json"), dir.join("taken.json")).expect("rename mod");
        let taken = call(
            &server,
            json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
                   "params": {"name": SAVE_MOD_TOOL_NAME, "arguments": {
                       "mod": {"id": "taken", "name": "Taken", "slots": ["band"],
                               "instructions": "x"},
                       "replace": true}}}),
        );
        assert_eq!(taken["result"]["isError"], true, "{taken}");
        std::fs::remove_file(dir.join("taken.json")).expect("remove other mod");

        let (mods, errors) = load_mods(&dir);
        let invalid = call(
            &server,
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call",
                   "params": {"name": SAVE_MOD_TOOL_NAME, "arguments": {
                       "mod": {"id": "Bad Id", "name": "Bad", "slots": ["band"],
                               "instructions": "x"}}}}),
        );
        let files = std::fs::read_dir(&dir)
            .map(|entries| entries.count())
            .unwrap_or(0);
        std::fs::remove_dir_all(&dir).expect("remove test dir");

        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].manifest.name, "Issues 2");
        assert_eq!(mods[0].path, dir.join("issues.json"));
        assert_eq!(invalid["result"]["isError"], true);
        assert_eq!(files, 1);
    }

    #[test]
    fn checks_card_updates_and_serves_the_guide() {
        let server = test_server(&[]);
        let call_tool = |name: &str, arguments: Value| {
            let response = call(
                &server,
                json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call",
                       "params": {"name": name, "arguments": arguments}}),
            );
            (
                response["result"]["isError"].as_bool().unwrap_or(true),
                response["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
            )
        };

        let (is_error, text) = call_tool(
            UPDATE_CARDS_TOOL_NAME,
            json!({"mod_id": "tickets", "slot": "band", "cards_id": "work",
                   "upsert": [{"id": "a", "title": "A", "progress": 0.5}]}),
        );
        assert!(!is_error, "{text}");

        let (is_error, _) = call_tool(
            UPDATE_CARDS_TOOL_NAME,
            json!({"mod_id": "tickets", "slot": "band", "cards_id": "work",
                   "upsert": [{"id": "a", "progress": 2.0}]}),
        );
        assert!(is_error);

        let (is_error, _) = call_tool(
            UPDATE_CARDS_TOOL_NAME,
            json!({"mod_id": "tickets", "slot": "band", "cards_id": "work"}),
        );
        assert!(is_error);

        let (is_error, guide) = call_tool(GUIDE_TOOL_NAME, json!({}));
        assert!(!is_error);
        assert!(guide.contains("update_mod_cards"));
    }

    #[test]
    fn guide_examples_are_valid_content() {
        let mut checked = 0;
        for block in MOD_GUIDE.split("```json").skip(1) {
            let Some((example, _)) = block.split_once("```") else {
                continue;
            };
            let value: Value = serde_json::from_str(example)
                .unwrap_or_else(|error| panic!("guide example isn't JSON: {error}\n{example}"));
            if let Some(content) = value.get("content") {
                let content: crate::SlotContent = serde_json::from_value(content.clone())
                    .unwrap_or_else(|error| panic!("bad guide content: {error}\n{example}"));
                content
                    .validate()
                    .unwrap_or_else(|error| panic!("invalid guide content: {error}\n{example}"));
                checked += 1;
            } else if value.get("upsert").is_some() {
                let input: UpdateCardsInput = serde_json::from_value(value)
                    .unwrap_or_else(|error| panic!("bad guide card update: {error}\n{example}"));
                input.validate().unwrap_or_else(|error| {
                    panic!("invalid guide card update: {error}\n{example}")
                });
                checked += 1;
            } else if let Some(manifest) = value.get("mod") {
                ModManifest::parse(&manifest.to_string())
                    .unwrap_or_else(|error| panic!("invalid guide mod: {error}\n{example}"));
                checked += 1;
            }
        }
        assert!(checked >= 5, "only {checked} guide examples were checked");
    }
}
