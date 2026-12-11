use crate::{
    InstalledMod, MCP_SERVER_NAME, ModManifest, SAVE_MOD_TOOL_NAME, SET_SLOT_TOOL_NAME,
    SaveModInput, SetSlotInput, load_mods,
};
use anyhow::{Context as _, Result, bail};
use collections::HashSet;
use serde_json::{Value, json};
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};

/// Makes Graft's binary act as the stdio MCP server that agents call to fill mod slots.
pub const MCP_SERVER_FLAG: &str = "--mods-mcp";

const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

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
    let (mods_dir, hidden) = parse_args(args)?;
    let (mods, errors) = load_mods(&mods_dir);
    for error in errors {
        eprintln!("{MCP_SERVER_NAME}: {error}");
    }
    let server = Server::new(mods_dir, mods, hidden);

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

fn parse_args(args: Vec<String>) -> Result<(PathBuf, HashSet<String>)> {
    let mut mods_dir = None;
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
            other => bail!("unknown argument {other:?}"),
        }
    }
    Ok((mods_dir.unwrap_or_else(crate::mods_dir), hidden))
}

struct Server {
    mods_dir: PathBuf,
    mods: Vec<InstalledMod>,
    hidden: HashSet<String>,
}

impl Server {
    fn new(mods_dir: PathBuf, mods: Vec<InstalledMod>, hidden: HashSet<String>) -> Self {
        Self {
            mods_dir,
            mods,
            hidden,
        }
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
            "tools/list" => json!({ "tools": [set_slot_tool(), save_mod_tool()] }),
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
        let mut instructions = String::from(
            "Graft, the editor the user is chatting in, has mods: small pieces of UI around this \
             conversation that you fill with the set_mod_slot tool. The `band` slot is a strip \
             above the message box; the `panel` slot is a column beside the conversation. Each \
             call replaces what the mod showed in that slot; pass content null to clear it. \
             Content is a title, an optional url and icon, and items of these types: text, \
             field, pill, link, button (sends its prompt as the user's next message), progress \
             (0 to 1), divider and group. Tones: neutral, muted, accent, success, warning, \
             error. Don't mention the tool calls to the user; the UI speaks for itself.\n\n\
             To create or change a mod for the user, use save_mod.\n\n",
        );
        instructions.push_str(&format!(
            "Mods are JSON files in {}. Installed mods:\n",
            self.mods_dir.display()
        ));
        let mut any = false;
        for installed in self.visible_mods() {
            any = true;
            let manifest = &installed.manifest;
            let slots = manifest
                .slots
                .iter()
                .map(|slot| slot.label())
                .collect::<Vec<_>>()
                .join(", ");
            instructions.push_str(&format!(
                "\n## {} (mod_id `{}`, slots: {})\n{}\n",
                manifest.name, manifest.id, slots, manifest.instructions
            ));
        }
        if !any {
            instructions.push_str("\nNone are turned on. Don't call set_mod_slot.\n");
        }
        instructions
    }

    fn call_tool(&self, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
        let result = match name {
            SET_SLOT_TOOL_NAME => self.check_set_slot(arguments),
            SAVE_MOD_TOOL_NAME => self.save_mod(arguments),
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

    // The slot is drawn by Graft from this call's input in the conversation, so the server only
    // has to make sure that input is something Graft will draw.
    fn check_set_slot(&self, arguments: Value) -> Result<String> {
        let input = serde_json::from_value::<SetSlotInput>(arguments)
            .context("the arguments don't match the tool's input schema")?;
        let Some(installed) = self
            .mods
            .iter()
            .find(|installed| installed.manifest.id == input.mod_id)
        else {
            bail!("no mod with id {:?} is installed", input.mod_id);
        };
        if self.hidden.contains(&input.mod_id) {
            bail!(
                "the user turned the {} mod off; leave it alone",
                installed.manifest.name
            );
        }
        if !installed.manifest.slots.contains(&input.slot) {
            bail!(
                "the {} mod doesn't use the {} slot",
                installed.manifest.name,
                input.slot.label()
            );
        }
        match &input.content {
            Some(content) => {
                content.validate()?;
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
}

fn set_slot_tool() -> Value {
    tool_definition(
        SET_SLOT_TOOL_NAME,
        schemars::schema_for!(SetSlotInput),
        "Show content in one of Graft's mod slots.",
    )
}

fn save_mod_tool() -> Value {
    tool_definition(
        SAVE_MOD_TOOL_NAME,
        schemars::schema_for!(SaveModInput),
        "Create or change one of the user's Graft mods.",
    )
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

/// Writes `<id>.json`, or replaces the file that already holds that id.
fn save_mod_file(mods_dir: &Path, input: SaveModInput) -> Result<(ModManifest, PathBuf)> {
    let text = serde_json::to_string_pretty(&input.manifest).context("serializing the mod")?;
    let manifest = ModManifest::parse(&text)?;

    let (existing_mods, _) = load_mods(mods_dir);
    let existing = existing_mods
        .into_iter()
        .find(|installed| installed.manifest.id == manifest.id);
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
            version: None,
            author: None,
            slots: vec![SlotName::Band],
            instructions: "Show the ticket.".into(),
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
        assert_eq!(response["result"]["tools"][1]["name"], SAVE_MOD_TOOL_NAME);
        assert!(response["result"]["tools"][1]["inputSchema"].is_object());
        assert!(response["result"]["tools"][0]["inputSchema"].is_object());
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
}
