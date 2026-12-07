---
name: graft-update-from-zed
description: Bring Zed's latest changes into Graft. Run only when the user asks for it by name; never start it on your own.
disable-model-invocation: true
---

# Update Graft from Zed

Graft is a personal editor built on Zed. This repository keeps Zed's full history, so Zed's new work comes in with an ordinary merge. Never squash, rebase or re-create the history: the shared history is what lets Git tell Zed's changes from Graft's.

Remotes:

- `origin` is the Graft repository. Work lands on `main`.
- `upstream` is `https://github.com/zed-industries/zed.git`. Add it if it is missing.

Do the steps in order. Stop and ask the user wherever a step says to.

## 1. Start clean

```sh
git status --short
git switch main
```

If there are uncommitted changes, stop and ask the user what to do with them.

## 2. See what is new

```sh
git fetch upstream main
BASE=$(git merge-base main upstream/main)
git rev-list --count $BASE..upstream/main
git log --reverse --format='%h %s' $BASE..upstream/main
```

If the count is 0, Graft is up to date. Say so and stop.

## 3. Find where Zed and Graft touched the same files

```sh
comm -12 \
  <(git diff --name-only $BASE main | sort) \
  <(git diff --name-only $BASE upstream/main | sort)
git merge-tree --write-tree main upstream/main | tail -20
```

The first command lists files changed on both sides. The second is a trial merge that changes nothing: a bare tree hash means a clean merge, anything else lists the conflicts.

## 4. Report before merging

Tell the user, in plain words:

- how many commits are new and over which dates;
- the changes that matter to them (Linux, Wayland, agent threads, the git panel, the terminal, editing, security fixes), and that the rest is harmless;
- whether the trial merge is clean, and if not, which files conflict;
- anything upstream that brings back what Graft removed (see step 6).

Recommend taking everything. Do not cherry-pick a subset: it makes every later update harder. Wait for the user's go-ahead.

## 5. Merge

```sh
git merge upstream/main -m "Merge Zed main into Graft"
```

On a conflict, keep Graft's intent and take Zed's new code around it. `git diff $BASE main -- <file>` shows what Graft changed in that file and why it matters. When the right resolution is not obvious, ask the user.

## 6. Check that Graft is still Graft

A clean merge can still undo Graft's choices, because Zed can add new code in files Graft never touched. After merging, check each of these and fix what slipped back:

- **Name.** `APP_NAME` in `crates/paths/src/paths.rs` is `Graft`; the binary in `crates/zed/Cargo.toml` is `graft`; the display names and app ids in `crates/release_channel/src/lib.rs` say Graft.
- **No account.** No sign-in button in the title bar, onboarding or collaboration panel. Search new upstream code for `SignIn` and "Sign in".
- **No hosted AI.** `CloudLanguageModelProvider` is not registered in `crates/language_models/src/language_models.rs`; the agent panel's new-thread menu has no built-in Zed agent entry; no subscription or plan pitch in `crates/ai_onboarding`. Search the new upstream diff for "Zed AI", "Zed Pro" and new plan names.
- **Agent shortcuts.** `crates/agent_ui/src/agent_shortcuts.rs` exists and is added to the status bar in `crates/zed/src/zed.rs`.
- **Commit title warning.** `update_commit_title_overflow_highlight` is still wired up in `crates/git_ui/src/git_panel.rs`.
- **Defaults.** In `assets/settings/default.json`: telemetry off, `auto_update` false, edit prediction provider `none`, `show_sign_in` false, collaboration panel button off.
- **README.** Still the short Graft one.

```sh
git diff $BASE upstream/main | grep -inE '^\+.*(zed ai|zed pro|sign ?in)' | head -40
```

Commit any fixes as their own commit on top of the merge.

## 7. Build

The build is the real check that the merged code compiles. It takes 25 to 35 minutes and slows the machine, so ask the user when to run it, then run it in a terminal they can see, at low priority:

```sh
ZED_RELEASE_CHANNEL=stable nice -n 19 ionice -c 3 cargo build --release
```

Do not pipe the output through `tail` or run it hidden: the user wants cargo's progress counter. The launcher and `~/.local/bin/graft` point at `target/release/graft`, so nothing needs installing afterwards. Tell the user to close and reopen Graft.

If the build fails, fix it in a new commit. Do not undo the merge without asking.

## 8. Push

Push only when the user says to, after they have seen what will go up:

```sh
git push origin main
```

Never force push a merge. If Git cannot find credentials, use the GitHub CLI login for that one command:

```sh
git -c credential.helper= -c credential.helper='!gh auth git-credential' push origin main
```

## 9. Report

Say what was merged, whether the build passed, whether it was pushed, and anything from step 6 that had to be put back.
