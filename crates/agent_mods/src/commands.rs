use crate::{
    CardPatch, MAX_REFRESH_SECONDS, MIN_REFRESH_SECONDS, ModCommand, ModManifest, SlotContent,
    SlotName, validate_url,
};
use anyhow::{Context as _, Result, bail, ensure};
use futures::FutureExt as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{future::Future, path::PathBuf};

/// Environment variables are capped at about 128 KiB on Linux, so larger content isn't passed.
const MAX_CONTENT_ENV_BYTES: usize = 100_000;
const MAX_OUTPUT_BYTES: usize = 4_000_000;
const MAX_ERROR_CHARS: usize = 600;

/// What a mod command prints on standard output: nothing, or a JSON object with any of these
/// fields. Graft applies them in this order: the slot change, then `message`, `url` and `prompt`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommandOutput {
    /// Replaces the slot's content, in the same format as set_mod_slot's content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<SlotContent>,
    /// Clears the slot.
    #[serde(default)]
    pub clear: bool,
    /// Adds, changes or removes cards in one cards block of the slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cards: Option<CommandCards>,
    /// A short note shown at the top of the slot until the next command runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Opened in the browser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Sent to the agent as the user's next message, for work only the agent can do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Runs the slot's refreshing command again after this many seconds instead of its own
    /// `refresh_seconds`, for the next run only, so a command can watch something closely while
    /// it settles and then fall back to the usual pace. From 15 to 86400.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_seconds: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommandCards {
    pub cards_id: String,
    #[serde(default)]
    pub upsert: Vec<CardPatch>,
    #[serde(default)]
    pub remove: Vec<String>,
}

impl CommandOutput {
    pub fn parse(stdout: &[u8], manifest: &ModManifest) -> Result<Self> {
        let text = std::str::from_utf8(stdout).context("the command's output isn't UTF-8")?;
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        let mut raw: serde_json::Value =
            serde_json::from_str(text).context("the command's output isn't JSON")?;
        crate::fit_text_limits(&mut raw);
        let output: Self = serde_json::from_value(raw).context(
            "the command's output should be empty or a JSON object with content, clear, cards, \
             message, url, prompt or refresh_seconds",
        )?;
        ensure!(
            output
                .refresh_seconds
                .is_none_or(
                    |seconds| (MIN_REFRESH_SECONDS..=MAX_REFRESH_SECONDS).contains(&seconds)
                ),
            "the command's refresh_seconds must be from {MIN_REFRESH_SECONDS} to {MAX_REFRESH_SECONDS}"
        );
        ensure!(
            !(output.clear && output.content.is_some()),
            "the command's output has both content and clear; give one"
        );
        if let Some(content) = &output.content {
            manifest.check_commands(&content.validated_commands()?)?;
        }
        if let Some(cards) = &output.cards {
            ensure!(!cards.cards_id.trim().is_empty(), "cards_id can't be empty");
            for patch in &cards.upsert {
                manifest.check_commands(&patch.validated_commands()?)?;
            }
        }
        if let Some(url) = &output.url {
            validate_url(url)?;
        }
        Ok(output)
    }
}

/// One run of a mod command.
pub struct CommandRun {
    pub mods_dir: PathBuf,
    pub mod_id: String,
    pub slot: SlotName,
    pub command: ModCommand,
    pub input: Option<String>,
    pub project_dir: Option<PathBuf>,
    /// The agent's id for the conversation, when it has one.
    pub session_id: Option<String>,
    pub content: Option<SlotContent>,
}

impl CommandRun {
    fn resolve(&self, arg: &str) -> PathBuf {
        crate::resolve_mod_path(&self.mods_dir, arg)
    }

    /// Runs the command and returns its raw standard output, or fails with its error output.
    /// It's stopped when `timeout` finishes first.
    pub async fn run(self, timeout: impl Future<Output = ()>) -> Result<Vec<u8>> {
        let Some((program, args)) = self.command.run.split_first() else {
            bail!("the command has nothing to run");
        };
        // A relative program path would otherwise resolve against Graft's own working folder on
        // some platforms, not the mods folder the command runs in.
        let program = if program.starts_with("~/") || program.contains(['/', '\\']) {
            self.resolve(program).into_os_string()
        } else {
            program.into()
        };
        let args = args
            .iter()
            .map(|arg| match arg.strip_prefix("~/") {
                Some(_) => self.resolve(arg).into_os_string(),
                None => arg.into(),
            })
            .collect::<Vec<_>>();

        let mut command = util::command::new_command(&program);
        command
            .args(args)
            .current_dir(&self.mods_dir)
            .env("GRAFT_MOD_ID", &self.mod_id)
            .env("GRAFT_SLOT", self.slot.label())
            .env("GRAFT_INPUT", self.input.as_deref().unwrap_or_default())
            .stdin(util::command::Stdio::null())
            .kill_on_drop(true);
        if let Some(project_dir) = &self.project_dir {
            command.env("GRAFT_PROJECT_DIR", project_dir);
        }
        if let Some(session_id) = &self.session_id {
            command.env("GRAFT_SESSION_ID", session_id);
        }
        if let Some(content) = &self.content
            && let Ok(json) = serde_json::to_string(content)
            && json.len() <= MAX_CONTENT_ENV_BYTES
        {
            command.env("GRAFT_CONTENT", json);
        }

        let output = futures::select_biased! {
            output = command.output().fuse() => output
                .with_context(|| format!("running {}", program.to_string_lossy()))?,
            _ = timeout.fuse() => bail!("the command didn't finish in time and was stopped"),
        };
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim();
            let tail = stderr
                .char_indices()
                .rev()
                .nth(MAX_ERROR_CHARS)
                .map_or(stderr, |(index, _)| &stderr[index..]);
            bail!(
                "the command failed ({}){}{tail}",
                output.status,
                if tail.is_empty() { "" } else { ": " }
            );
        }
        ensure!(
            output.stdout.len() <= MAX_OUTPUT_BYTES,
            "the command printed more than {MAX_OUTPUT_BYTES} bytes"
        );
        Ok(output.stdout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn manifest() -> ModManifest {
        ModManifest::parse(
            &json!({
                "id": "work",
                "name": "Work",
                "slots": ["panel"],
                "instructions": "Do it.",
                "commands": {"refresh": {"run": ["sh", "-c", "true"]}}
            })
            .to_string(),
        )
        .expect("valid manifest")
    }

    #[test]
    fn parses_command_output() {
        let manifest = manifest();
        assert_eq!(
            CommandOutput::parse(b"  \n", &manifest).expect("empty output"),
            CommandOutput::default()
        );
        let output = CommandOutput::parse(
            json!({
                "content": {"title": "Work", "actions": [{"label": "Refresh", "command": "refresh"}]},
                "message": "Loaded"
            })
            .to_string()
            .as_bytes(),
            &manifest,
        )
        .expect("valid output");
        assert_eq!(output.message.as_deref(), Some("Loaded"));
        let long = "file.cs, ".repeat(40);
        let output = CommandOutput::parse(
            json!({"content": {"items": [
                {"type": "list", "rows": [{"title": "Commit", "subtitle": long}]},
                {"type": "heading", "text": long},
                {"type": "text", "text": long}
            ]}})
            .to_string()
            .as_bytes(),
            &manifest,
        )
        .expect("long display text is cut, not refused");
        let content = serde_json::to_value(output.content).expect("serializes");
        let subtitle = content["items"][0]["rows"][0]["subtitle"]
            .as_str()
            .unwrap_or_default();
        assert_eq!(subtitle.chars().count(), 300);
        assert!(subtitle.ends_with('…'));
        assert_eq!(
            content["items"][2]["text"].as_str().map(str::len),
            Some(long.len()),
            "a text item allows longer text than a heading"
        );
        assert!(
            CommandOutput::parse(
                json!({"content": {"items": [{"type": "list", "rows": [
                    {"id": "x".repeat(200), "title": "Too long an id"}
                ]}]}})
                .to_string()
                .as_bytes(),
                &manifest,
            )
            .is_err(),
            "ids aren't cut"
        );

        let output = CommandOutput::parse(br#"{"refresh_seconds": 20}"#, &manifest)
            .expect("valid refresh override");
        assert_eq!(output.refresh_seconds, Some(20));

        for bad in [
            json!({"title": "not wrapped in content"}),
            json!({"content": {"title": "Work"}, "clear": true}),
            json!({"content": {"actions": [{"label": "Go", "command": "missing"}]}}),
            json!({"url": "file:///etc/passwd"}),
            json!({"refresh_seconds": 5}),
        ] {
            assert!(
                CommandOutput::parse(bad.to_string().as_bytes(), &manifest).is_err(),
                "{bad}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn runs_commands_with_their_context() {
        let dir = std::env::temp_dir().join(format!("graft-mod-command-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let run = |script: &str| CommandRun {
            mods_dir: dir.clone(),
            mod_id: "work".into(),
            slot: SlotName::Panel,
            command: ModCommand {
                run: vec!["sh".into(), "-c".into(), script.into()],
                slot: None,
                running_label: None,
                timeout_seconds: None,
                refresh_seconds: None,
                watch: Vec::new(),
            },
            input: Some("KR-1".into()),
            project_dir: None,
            session_id: Some("session-7".into()),
            content: None,
        };

        let stdout = futures::executor::block_on(
            run(
                r#"printf '{"message": "%s in %s for %s"}' "$GRAFT_INPUT" "$(basename "$PWD")" "$GRAFT_SESSION_ID""#,
            )
                .run(futures::future::pending()),
        )
        .expect("command runs");
        let output = CommandOutput::parse(&stdout, &manifest()).expect("valid output");
        let dir_name = dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        assert_eq!(
            output.message,
            Some(format!("KR-1 in {dir_name} for session-7"))
        );

        let error = futures::executor::block_on(
            run("echo 'token missing' >&2; exit 3").run(futures::future::pending()),
        )
        .expect_err("command fails");
        assert!(error.to_string().contains("token missing"), "{error}");

        let error = futures::executor::block_on(run("sleep 5").run(futures::future::ready(())))
            .expect_err("command times out");
        assert!(error.to_string().contains("in time"), "{error}");
        std::fs::remove_dir_all(&dir).expect("remove test dir");
    }
}
