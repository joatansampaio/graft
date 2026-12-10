---
name: catch-up-with-zed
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

A clean merge can still undo Graft's choices, because Zed can add new code in files Graft never touched. After merging, run:

```sh
script/graft-check --tests
```

It checks Graft's name, that there is no sign-in or hosted AI, the privacy defaults in `assets/settings/default.json`, and that each Graft feature is still wired in, then runs the tests for those features. When HEAD is the merge, it also lists new upstream lines that mention sign-in or hosted AI; read those by hand, since they can be harmless (tests, docs).

Fix anything that fails and commit the fixes as their own commit on top of the merge. If a check fails because Zed moved or renamed code while Graft's behavior is intact, update the check in `script/graft-check` instead.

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
