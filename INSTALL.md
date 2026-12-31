# Installing EO Mini

These instructions are for an agent (Claude Code, say) installing EO Mini for a person. Do the steps in order, run each check, and stop to ask the person wherever a step says so. Don't decide those things for them. At the end, report back as step 7 says.

EO Mini is one binary, `eom`, plus a Claude Code plugin that runs it, and a tray app, `eom-tray`, that shows the items in flight. Install all of them: step 3c installs the tray and starts it at login. This version runs on macOS (Apple silicon and Intel), Linux (x86_64) and Windows (x86_64). On anything else, build from source (step 2b).

The project's tests and setup commands run inside an OS sandbox: `sandbox-exec` on macOS (built in) and `bwrap` (bubblewrap) on Linux. On Linux, check `bwrap --version`; if it's missing, ask the person to install it (`apt install bubblewrap`, `dnf install bubblewrap` or their distribution's package). Don't install it for them. `eom doctor` checks that the sandbox starts.

Windows has no sandbox yet: the tests and setup commands run with everything the person's account can reach, and `eom doctor` warns about it. Tell the person before you set up a project there. On Windows, EO Mini also needs Git for Windows, whose `sh` runs those commands (`git --version` in step 1 checks it), and Claude Code runs the plugin through Git Bash.

## 1. Check the prerequisites

```sh
git --version
gh auth status
```

Check: git prints a version, and `gh auth status` says it's logged in to github.com. Release downloads go through `gh`.

If `gh` is missing, or not logged in, stop and ask the person to install it or run `gh auth login` themselves. Don't sign in for them.

## 2. Install `eom`

First see whether there is a release to download:

```sh
gh release list --repo rockarxiv/eo-mini --limit 1
```

If it prints a release, use 2a. If it prints nothing, no release has been published yet: build from source with 2b, and tell the person that's why. Don't try 2a first, because `gh release download` fails without a release.

### 2a. From a release

Pick the target for this machine from `uname -sm`:

| `uname -sm` | target |
| --- | --- |
| `Darwin arm64` | `aarch64-apple-darwin` |
| `Darwin x86_64` | `x86_64-apple-darwin` |
| `Linux x86_64` | `x86_64-unknown-linux-musl` |
| Windows (x86_64) | `x86_64-pc-windows-msvc` (see below) |

Then download the newest release, check its checksum and put the binary in `~/.local/bin`:

```sh
T=aarch64-apple-darwin            # the target from the table
cd "$(mktemp -d)"
gh release download --repo rockarxiv/eo-mini --pattern "eom-$T.tar.gz*"
shasum -a 256 -c "eom-$T.tar.gz.sha256"     # on Linux without shasum: sha256sum -c
tar -xzf "eom-$T.tar.gz"
mkdir -p ~/.local/bin
install -m 755 "eom-$T/eom" ~/.local/bin/eom
~/.local/bin/eom install
```

Check: the checksum line ends in `OK`, and `eom install` prints `Recorded …/.local/bin/eom`. If the checksum fails, stop and tell the person; don't install that file.

On Windows, run these in Git Bash. The download is a zip, and `eom.exe` goes in the same `~/.local/bin`:

```sh
T=x86_64-pc-windows-msvc
cd "$(mktemp -d)"
gh release download --repo rockarxiv/eo-mini --pattern "eom-$T.zip*"
sha256sum -c "eom-$T.zip.sha256"
/c/Windows/System32/tar.exe -xf "eom-$T.zip"   # Windows' own tar unpacks zips
mkdir -p ~/.local/bin
cp "eom-$T/eom.exe" ~/.local/bin/eom.exe
~/.local/bin/eom install
```

The builds aren't signed. If macOS refuses to run `eom` because it can't check the developer, run `xattr -d com.apple.quarantine ~/.local/bin/eom` and try again.

Keep the unpacked folder until step 3c: the tray, `eom-tray`, is in it too.

### 2b. From source (no release yet, any other machine, or if the person prefers)

Local builds, including `cargo build --release`, report `0.0.0-dev`. The release workflow sets the binary version from the tag, so `v0.1.0` produces `0.1.0`.

With Rust installed (`cargo --version`):

```sh
gh repo clone rockarxiv/eo-mini && cd eo-mini
cargo build --release --locked
mkdir -p ~/.local/bin && install -m 755 target/release/eom ~/.local/bin/eom
~/.local/bin/eom install
```

On Windows the binary is `target/release/eom.exe`; copy it to `~/.local/bin/eom.exe` instead.

### Check

```sh
~/.local/bin/eom --version
~/.local/bin/eom doctor
```

`eom --version` prints something like `eom 0.1.0 (contract 2, schema 10)`, and `eom doctor` says `eom install recorded this binary`. This is the one copy of `eom`: the plugin and the person's terminal both use it.

If `command -v eom` finds nothing, `~/.local/bin` isn't on the person's `PATH`. The plugin still finds the binary. Ask the person whether to add `~/.local/bin` to `PATH` in their shell profile; don't edit it without their yes. Until then, call it as `~/.local/bin/eom`.

## 3. Connect Claude Code

Install the plugin once per user. It brings the MCP server, the `eom-drive` skill, the `eom-pipelines` and `eom-scripts` skills for changing a pipeline or writing a project script, the `eom-agents` skill for giving the workers extra skills and MCP servers or adding a worker role of the project's own, the `eom-update` skill for updating EO Mini and each repository's `eom/`, the implementer, reviewer and planner agents, and the `eom-wait` monitor that wakes a session when an item needs it:

```sh
claude plugin marketplace add rockarxiv/eo-mini
claude plugin install eom@eo-mini
```

Check: `claude plugin list` shows `eom@eo-mini`, and `eom doctor` says the plugin is installed and speaks the same contract. `eom doctor` also checks that Claude Code is 2.1.105 or later, which plugin monitors need.

A Claude Code session that is already running won't see the plugin. Tell the person to start a new session.

## 3b. Connect Codex (if the person uses it)

There are two ways. Ask the person which they want: the plugin, set up once for every repository, or a setup in each repository, which commits EO Mini's Codex files with the repository so everyone who clones it has them.

### The Codex plugin (once per user)

The plugin brings the `eom` MCP server and the `eom-drive`, `eom-setup`, `eom-projects`, `eom-pipelines`, `eom-scripts`, `eom-agents` and `eom-update` skills. Codex runs a plugin's tools without asking unless the person set something stricter, which scheduled runs need. Codex loads agents only from its own folders, never from a plugin, so `eom install --agent codex --user` writes the worker agents (`eom_implementer`, `eom_reviewer`, `eom_planner`) to `~/.codex/agents/` (or `$CODEX_HOME/agents/`), once per machine:

```sh
codex plugin marketplace add rockarxiv/eo-mini
codex plugin add eom@eo-mini
eom install --agent codex --user
```

Check: `eom doctor` in a repository says Codex's EO Mini plugin is installed and that its agents match this eom. The plugin starts `eom` from `PATH`, so `~/.local/bin` must be on it (step 2); ask the person as step 2 says. Then tell the person to start a new Codex chat at the repository's top folder.

Codex starts an MCP server with only a few environment variables of its own (`HOME`, `PATH`, `USER`, `LANG` and a few more), where Claude Code passes everything. So the plugin's `.mcp.json` asks Codex, through `env_vars`, to pass on what git needs under `eom mcp` to push and sign: `SSH_AUTH_SOCK` (the SSH agent), the GPG variables, `DISPLAY` and `WAYLAND_DISPLAY` for a pinentry, `XDG_RUNTIME_DIR`, the `XDG_*_HOME` folders, gh's token and host, proxies, `CODEX_HOME` and EO Mini's own `EOM_DATA_DIR`, `EOM_CONFIG_DIR` and `EOM_SH`. A variable the shell doesn't have is skipped. The full list, with why each is there, is `FORWARDED_ENV` in `src/codex.rs`. If `SSH_AUTH_SOCK` still doesn't arrive (an older plugin, a config written by hand), EO Mini looks for the agent in the usual places itself; [`docs/troubleshooting.md`](docs/troubleshooting.md) says where.

### In each repository

`eom install --agent codex`, run in the repository, writes what Codex needs into it:

```sh
cd <the repository>
eom install --agent codex
```

It adds an `eom` entry to `.codex/config.toml` (keeping anything else there) that starts a bare `eom` from `PATH` with `default_tools_approval_mode = "auto"`, so EO Mini's tools run without asking, which scheduled runs need, and with the same `env_vars` as the plugin (keeping any names the person added), so git reaches the SSH and GPG agents. It writes the worker agents to `.codex/agents/` (`eom_implementer`, `eom_reviewer`, `eom_planner`) and the `eom-drive`, `eom-setup`, `eom-projects`, `eom-pipelines`, `eom-scripts`, `eom-agents` and `eom-update` skills to `.agents/skills/`. Running it again changes only what differs. Don't use it in a repository where the person also has the plugin: `eom doctor` warns when Codex gets EO Mini both ways.

Check: `eom doctor` in the repository says Codex starts `eom` with its tools approved, that the agents and skills match this eom, and whether Codex trusts the repository. Codex reads `.codex/config.toml` only in a project it trusts: if the doctor says it doesn't, tell the person to open the folder in Codex and trust it when asked. Don't edit `~/.codex/config.toml` for them. Codex starts `eom` from `PATH`, so `~/.local/bin` must be on it (step 2); ask the person as step 2 says.

Tell the person to commit `.codex/config.toml`, `.codex/agents/` and `.agents/skills/`, and to start a new Codex chat at the repository's top folder.

### Either way

In the Codex app, a scheduled task can check the repository every 10 minutes and carry items on with no chat open. It costs a short model turn each run. Tell the person about it; if they want it, they run `$eom-setup` in a Codex chat there, which explains it and creates the task with their go-ahead. Don't create it for them. The Codex CLI has no scheduled tasks; there, the person runs `$eom-drive` again, or relies on the OS timer's notifications.

## 3c. Install the tray app

`eom-tray` is EO Mini's read-only tray: an icon in the menu bar on macOS, the notification area on Windows or the top bar on Linux, with the count of open items and an orange dot when one needs the person. Click it for a panel that lists them. Clicking an item that has a pull request opens it in the browser. It only reads EO Mini's stores and changes nothing, so it needs no settings and no yes: install it with `eom` every time, set it to start when the person logs in, start it now, and tell the person in step 7 where to find the icon. From then on `eom self-update` updates it with `eom` (see [Updating](#updating)).

### Get it

The tray has to be the same version as `eom`: it reads the same stores, and an older tray can misread a newer store.

**From the release (after 2a).** It's in the folder step 2a unpacked, `eom-$T`. In that shell, see that it runs here and name it for the blocks below:

```sh
TRAY_BIN="$PWD/eom-$T/eom-tray"      # eom-tray.exe on Windows
"$TRAY_BIN" --version
```

If the folder is gone, download and unpack the archive again as step 2a says, but of the release `eom` came from (`gh release download "v$(~/.local/bin/eom --version | awk '{print $2}')" …`), and leave `eom` as it is. Releases up to v0.4.2 have no tray in them; build it from source for those.

On Linux it needs GTK 3 and WebKitGTK 4.1 (`libwebkit2gtk-4.1-0` on Debian and Ubuntu, `webkit2gtk4.1` on Fedora, `webkit2gtk-4.1` on Arch) and glibc 2.39 or later (Ubuntu 24.04, Debian 13, Fedora 40 and newer, and Arch). If `--version` says that a library is missing, ask the person to install it; don't install it for them. If it says `GLIBC_2.39' not found`, this system is older than that: build the tray from source.

**From source (after 2b, or where the release's tray doesn't run).**

```sh
cargo --version
```

If Rust is missing, ask the person whether to install it (rustup.rs) or leave the tray for now. Don't install it for them. On Linux the build needs GTK 3 and WebKitGTK 4.1 with their headers: `libgtk-3-dev` and `libwebkit2gtk-4.1-dev` on Debian and Ubuntu, `gtk3-devel` and `webkit2gtk4.1-devel` on Fedora, `gtk3` and `webkit2gtk-4.1` on Arch. If the build says one is missing, ask the person to install it; don't install it for them.

With a source build (2b), build in the same checkout. With a release (2a), clone the repository and check out the release's tag first:

```sh
gh repo clone rockarxiv/eo-mini && cd eo-mini      # skip if 2b already cloned it
git checkout "v$(~/.local/bin/eom --version | awk '{print $2}')"   # only after 2a: the tag eom came from
cargo build --release --locked -p eom-tray
TRAY_BIN="$PWD/target/release/eom-tray"      # eom-tray.exe on Windows
```

### Install it and start it at login

Each block stops a tray that is already running (Windows can't replace a running `.exe`), puts the binary from `$TRAY_BIN` next to `eom` in `~/.local/bin`, adds the entry that starts it when the person logs in, and starts it now. Running a block again changes nothing else, so it's the same for a first install and for putting another build in its place.

**Linux.** An XDG autostart entry, which GNOME, KDE Plasma, Xfce, Cinnamon and most other desktops read:

```sh
pkill -x eom-tray || true
install -m 755 "$TRAY_BIN" ~/.local/bin/eom-tray
AUTOSTART="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
mkdir -p "$AUTOSTART"
cat > "$AUTOSTART/eom-tray.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=EO Mini tray
Comment=EO Mini's items in flight and the ones that need you
Exec=$HOME/.local/bin/eom-tray
Terminal=false
X-GNOME-Autostart-enabled=true
EOF
setsid -f ~/.local/bin/eom-tray >/dev/null 2>&1 < /dev/null
```

Check: `pgrep -x eom-tray` prints a process id.

GNOME shows no tray icons without the "AppIndicator and KStatusNotifierItem Support" extension. If `echo "$XDG_CURRENT_DESKTOP"` names GNOME and `gnome-extensions list --enabled` lists nothing with `appindicator` in its name, tell the person the icon won't show, and ask which they want: turn the extension on themselves (Ubuntu and Fedora ship it; elsewhere it's on extensions.gnome.org), or have the tray open as an ordinary window at login, which you do by changing the `Exec=` line to end in ` --window` and starting it again with `--window`. Don't install the extension for them.

**macOS.** A launchd user agent, `com.eo-mini.tray`, beside EO Mini's timer:

```sh
launchctl bootout "gui/$(id -u)/com.eo-mini.tray" 2>/dev/null || true
pkill -x eom-tray || true
install -m 755 "$TRAY_BIN" ~/.local/bin/eom-tray
mkdir -p ~/Library/LaunchAgents
cat > ~/Library/LaunchAgents/com.eo-mini.tray.plist <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>com.eo-mini.tray</string>
  <key>ProgramArguments</key><array><string>$HOME/.local/bin/eom-tray</string></array>
  <key>RunAtLoad</key><true/>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>ProcessType</key><string>Interactive</string>
</dict>
</plist>
EOF
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/com.eo-mini.tray.plist
```

Check: `launchctl print "gui/$(id -u)/com.eo-mini.tray"` says `state = running`. It has no `KeepAlive`, so when the person quits the tray from its menu it stays closed until they next log in. macOS may show a "Background Items Added" notice; that's this entry. It also lists it under System Settings, General, Login Items, where the person can turn it off.

**Windows.** In Git Bash. A value under the `Run` key of the person's own registry hive, which needs no administrator:

```sh
export MSYS_NO_PATHCONV=1     # keep Git Bash from rewriting /IM, /v and the other switches as paths
taskkill /IM eom-tray.exe /F 2>/dev/null && sleep 1 || true
cp "$TRAY_BIN" ~/.local/bin/eom-tray.exe
TRAY="$(cygpath -w ~/.local/bin/eom-tray.exe)"
reg add 'HKCU\Software\Microsoft\Windows\CurrentVersion\Run' /v 'EO Mini tray' /t REG_SZ /d "\"$TRAY\"" /f
powershell -NoProfile -Command "Start-Process -FilePath '$TRAY'"
```

Check: `reg query 'HKCU\Software\Microsoft\Windows\CurrentVersion\Run' /v 'EO Mini tray'` shows the path in quotes, and `tasklist /FI "IMAGENAME eq eom-tray.exe"` lists it. Windows often puts a new icon in the hidden icons under the `^` beside the clock; tell the person they can drag it onto the taskbar. The person can turn it off under Settings, Apps, Startup. It uses WebView2, which Windows 10 and 11 have.

## 4. Set up the project (only if the person named a repository)

Ask the person for the project's test command (run on every commit EO Mini makes, like `npm test`) and its setup command (which prepares a fresh checkout, like `npm ci`; empty if there's none). Then:

```sh
cd <the repository>
eom init --yes --test-cmd "<test command>" --setup-cmd "<setup command>"
eom validate
```

Check: `eom validate` says there are no problems.

`eom init` writes `eom/project.yaml`, `eom/pipelines/` and `eom/actions/`, and adds `.eom/` to `.git/info/exclude`. It commits nothing. Tell the person to commit `eom/`, and to restart any Claude Code session already open in the repository. Sessions must start in the repository's top folder, not a subfolder.

## 5. Things the person decides

- **Permission rules.** `eom permissions` lists the rules that let EO Mini's tools run and its workers edit the item worktrees and run the tests without asking each time. The worktrees are in the project's worktree folder, outside the repository, so the rules add that folder as an extra folder (`permissions.additionalDirectories`). Show them to the person. Only if they say yes, run `eom permissions --write`, which adds them to `.claude/settings.local.json` in the folder the session starts in (which stays on this computer), or `eom permissions --write --user` for their own settings, which every session reads. For Codex, `eom install --agent codex --allow-worktree-folder` (add `--user` with the plugin), run in the repository, lets its sandbox write in the folder, again only on their yes.

- **The background timer.** Explain [background polling](#background-polling) and its scope. Only run `eom timer install` if the person asks for it.

- **Which model each worker runs on.** EO Mini's implementer, reviewer and planner name no model, so by default each runs on the model of the session that drives it. Ask the person, one role at a time, which model it should run on, and offer "the same as my session" first; then name the models this host offers (on Claude Code, `opus`, `sonnet` and `haiku`, or a full model id; on Codex, a model `codex` lists). Record each choice that isn't the session's own with `eom models set <role> <model>` (add `--host claude` or `--host codex` when the person uses both and wants different models), and leave the rest unset. `eom models` lists the choices, and the person can change one later the same way, or ask the agent, which calls `agent_model_set`. The choices are kept for this user in EO Mini's registry, never in a repository.

- **How hard each worker thinks.** EO Mini's workers name no effort either, so the worker thinks as hard as the session that drives it (or, where a model was chosen for its role, usually at that model's own default). Mention once that it can be set per role, with or without a model, and only set it if the person wants to: `eom effort set reviewer high`, `eom effort set planner low` (add `--host claude` or `--host codex` for one host). The levels are `low`, `medium`, `high`, `xhigh` and `max`, and on Codex also `none`, `minimal`, `ultra` and `persistent`; a model may have only some of them. `eom effort unset <role>` goes back. It needs Claude Code v2.1.292 or later, where the `CLAUDE_CODE_EFFORT_LEVEL` variable still wins over it, or Codex 0.145 or later (0.115 to 0.144 may hide the setting). On anything older the worker runs without it, and the agent says so.

- **Skills and MCP servers for the workers.** Only if the person wants a worker role to have more than EO Mini's tools (a skill, an MCP server's tools), add them with the `eom-agents` skill, under `agents` in `eom/repo.yaml` or `eom/project.yaml`, by the names their agent host already knows, on their yes; [`docs/pipelines.md`](docs/pipelines.md) has the format. On Claude Code, then run `eom install --agent claude` in the folder sessions start in, which writes the project's own worker agents to `.claude/agents/`, and tell the person to start a new session. On Codex, each server must also be in Codex's config; `eom doctor` checks both. The same skill adds a worker role of the project's own (`eom/roles/`), like a security reviewer, only if the person asks for one.

Custom scripts need nothing at install time. When the person wants one, the agent writes it in `eom/scripts/` with the `eom-scripts` skill, on their yes; [`docs/scripts.md`](docs/scripts.md) describes them.

## 6. Run the doctor

```sh
eom doctor
```

Check: no `FAIL` lines. Each `warn` line says what to do; fix those you can, and pass the rest to the person.

## 7. Report back

Tell the person, in plain words:

- what you installed, and where (`eom --version`, the binary's path);
- which model each worker runs on, and any effort they chose (`eom models`);
- whether the tray is running and starts at login (step 3c), and where its icon is; or why it isn't, if Rust, a library or GNOME's extension stopped it;
- what they still need to do: commit `eom/` (and the Codex files, if you set Codex up in the repository in step 3b), restart Claude Code or start a new Codex chat, decide on the permission rules, anything `eom doctor` left;
- whether the sandbox works (`eom doctor`), and what `eom init`'s dry run said;
- how to start: in a new Claude Code session at the repository's top folder, run `/eom:eom-drive` and say "create an item for …". In Codex, start a chat there and run `$eom-drive`.

## Updating

The easiest way is to ask your agent to update EO Mini. Its `eom-update` skill runs the commands below, then goes through each repository you drive with EO Mini and merges the new shipped pipelines and actions into its `eom/` folder, keeping your own changes, and shows you each change before writing it. EO Mini never rewrites `eom/` by itself. `eom template list` and `eom template show` print what this version ships, if you'd rather compare yourself. By hand:

```sh
eom self-update
claude plugin marketplace update eo-mini
claude plugin update eom@eo-mini
```

To keep running a source build, use `git pull` and repeat step 2b. Running `eom self-update` on a dev build switches to the latest release without `--force`.

`eom self-update` also updates the tray beside `eom`: it closes the one that runs, puts the release's in its place and starts it again, as a tray or as a window, as it was. One that isn't running stays closed, and the start-at-login entry goes on as it is. If the release's tray can't run on this computer, or the running one doesn't close, it leaves the tray alone, says why and exits with 1; `eom` itself is updated all the same. Run `eom self-update` again once that's fixed: with `eom` up to date it updates only a tray of another version. `eom doctor` says when the two differ. If the tray isn't installed yet, install it now as step 3c says.

Two cases need a step more:

- **Coming from 0.4.2 or older.** That version's `self-update` knows nothing of the tray, so run `eom self-update` a second time, which brings the tray along. A tray older than 0.4.2 can't be told to close: quit it from its menu first, and start the new one after.
- **A tray built from source**, because the release's doesn't run here or `eom` is a source build: build it again at the new version and run its block in step 3c. That's after `git pull` for a source build, or, after `eom self-update`, `git fetch --tags` and `git checkout` of the tag `eom --version` now names.

`eom self-update` downloads the newest release with `gh` (with no release published, it says so and changes nothing), checks its checksum, replaces the binary and the tray, and migrates every project's store, so items in flight carry on. `eom self-update --check` only says whether there is a newer release. It refuses a release that drops a script version an item in flight still uses; finish those items first. Then restart Claude Code sessions, which keep running the old binary until they do. With the Codex plugin, run `codex plugin marketplace upgrade eo-mini`, `codex plugin add eom@eo-mini` and `eom install --agent codex --user`, which update the skills and the agents. In each repository set up for Codex on its own, run `eom install --agent codex` again. Then start a new Codex chat.

## Background polling

`eom timer install` installs one timer for your account on this computer. Run it once from any folder, in a shell where Git and `gh` work. Every 10 minutes it runs `eom poll --all --once --notify` with the recorded `PATH`. It covers all registered projects, including future ones, once each regardless of repository count. Reinstalling updates the timer and migrates older per-project timers.

**This can run queued jobs, project scripts and approved pushes while your agent is closed.** Check `eom project list` before installing. You can exclude projects before or after installation. If you have old per-project timers, run `eom timer uninstall` first, set your exclusions, then install the global timer. The old timers ignore exclusions.

- `eom timer disable --project NAME` excludes a project from global polling. `eom timer enable --project NAME` includes it again.
- `eom timer status` shows the timer and project coverage. `eom doctor` checks it in a project.
- `eom poll --all --once` runs a round manually. Plain `eom poll` still works in the current project, even when excluded.
- `eom timer uninstall` removes the global timer and any old per-project timers for registered projects. Your exclusions stay in the registry.

Linux uses a systemd user timer, macOS uses a launchd user agent, and Windows uses Task Scheduler while you are signed in. Windows uses the current account without elevation or a stored password. Task Scheduler calls a hidden Windows Script Host launcher. Windows PowerShell provides access to the scheduler and native toast notifications. Local policy can restrict these components. Set `EOM_NOTIFY_CMD` before installation to use your own notifier.

Only the monitor in the item's owning session gets its wake line. If that session has no live monitor, the timer sends you a desktop notification with the project and item key. When an item ends that way, you hear it once: "EOM-12 is done: PR #93 merged." if its PR merged. The timer looks every 10 minutes and checks each PR about as often, so this can come up to 20 minutes after the merge. It spends no model tokens and cannot wake an idle Codex chat. Open the project and ask your agent to continue the item.

## Uninstalling

1. `claude plugin uninstall eom@eo-mini`, then `claude plugin marketplace remove eo-mini`. With the Codex plugin: `codex plugin remove eom@eo-mini`, then `codex plugin marketplace remove eo-mini`, and delete `eom_implementer.toml`, `eom_reviewer.toml` and `eom_planner.toml` from `~/.codex/agents/`.
2. Quit the tray and remove its start-at-login entry and binary. Linux: `pkill -x eom-tray`, then delete `~/.config/autostart/eom-tray.desktop` and `~/.local/bin/eom-tray`. macOS: `launchctl bootout "gui/$(id -u)/com.eo-mini.tray"`, then delete `~/Library/LaunchAgents/com.eo-mini.tray.plist` and `~/.local/bin/eom-tray`. Windows, in Git Bash with `MSYS_NO_PATHCONV=1`: `taskkill /IM eom-tray.exe /F`, `reg delete 'HKCU\Software\Microsoft\Windows\CurrentVersion\Run' /v 'EO Mini tray' /f`, then delete `~/.local/bin/eom-tray.exe`.
3. Run `eom timer uninstall` once if you installed the timer. `eom uninstall` shows what it would remove (the binary and the path `eom install` recorded); `eom uninstall --yes` removes them.
4. In each repository: delete `.eom/` and run `git worktree prune`, remove the `eom` entry from `.codex/config.toml` the EO Mini files in `.codex/agents/` and `.agents/skills/eom-drive/`, `eom-setup/`, `eom-projects/`, `eom-pipelines/`, `eom-scripts/`, `eom-agents/` and `eom-update/`, and the EO Mini tick in the Codex app's Scheduled view, if they're there, remove the `/.eom/` line from `.git/info/exclude`, and remove EO Mini's rules from `.claude/settings.local.json`. `eom/` is committed and stays unless the person removes it.
5. EO Mini's data folder (the project stores and job logs; `eom uninstall` prints where it is) stays. Delete it only after asking the person. Archived work stays in each repository under `refs/eom/archive/`.

If something goes wrong, see [`docs/troubleshooting.md`](docs/troubleshooting.md).
