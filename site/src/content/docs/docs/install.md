---
title: Install
description: "Install tsk on macOS, Linux, or Windows 10/11 with one command, connect it to Herdr or Rex, give your agent the skill, then upgrade or remove it."
head:
  - tag: title
    content: "Install tsk on macOS, Linux, or Windows, with Herdr or Rex"
  - tag: meta
    attrs:
      property: og:title
      content: "Install tsk on macOS, Linux, or Windows, with Herdr or Rex"
---

Install tsk on macOS, Linux, or Windows 10/11, on ARM64 or x86-64. Then connect it to Herdr or Rex and give your agent the skill. Windows builds are checksum-verified but not code-signed, and are not in a Windows package manager yet.

## Install

### macOS and Linux

```sh
curl -fsSL https://gettsk.sh/install.sh | sh
```

Or use Homebrew:

```sh
brew install smarzban/tap/tsk
```

If the installer asks you to, reopen your terminal or run the `export` command it prints.

### Windows

Run this in a PowerShell window (Windows PowerShell 5.1 or PowerShell 7). From Command Prompt, run `powershell` first.

```powershell
irm https://www.gettsk.sh/install.ps1 | iex
```

It installs `tsk.exe` in `%LOCALAPPDATA%\Programs\tsk\bin` and adds that directory to your user PATH. Open a new terminal to use it.

### What the installer does

1. Downloads the release for your platform and checks it against the release's `SHA256SUMS`.
2. Installs `tsk` without sudo and adds it to your [PATH](#path).
3. If Herdr is installed, asks whether to run `tsk setup herdr`.
4. On macOS and Linux, if Rex is installed, asks whether to run `tsk setup rex`. On Windows, run `tsk setup rex` yourself.
5. If it finds coding agents, asks whether to install `tsk-cli` for them, then whether to install `tsk-coordinator`.
6. Ends with a [closing message](#prompts-and-closing-message) naming any setup step still to run.

Homebrew never asks. Its formula prints `tsk setup herdr` and `tsk setup agents` for you to run. Run `tsk setup rex` yourself for Rex.

## Add to Herdr

tsk ships as the `herdr-tsk` plugin for Herdr 0.9 or newer. Run `tsk setup herdr` and `herdr server reload-config`, then press `prefix+t` for a workspace's board and `prefix+a` for quick capture. Every workspace shares one local store, and starting an assigned project task dispatches its agent into a Git worktree and Herdr workspace.

[Install Herdr](https://herdr.dev/tui/docs/install/) 0.9 or newer, then:

```sh
tsk setup herdr
herdr server reload-config
```

| Shortcut | Action |
| --- | --- |
| `prefix+t` | Open the board in this workspace, or focus it across tabs |
| `prefix+a` | Quick capture |

- Use your configured Herdr prefix. See the [Herdr keyboard guide](https://herdr.dev/tui/docs/keyboard/).
- Focusing an open board keeps its view. Other workspaces keep their own boards.
- Herdr's Windows plugin support is a preview.

More: [Herdr setup details](#herdr-setup-details).

## Add to Rex

With [Rex](https://www.superlogical.com/rex) running:

```sh
tsk setup rex
```

| Shortcut | Action |
| --- | --- |
| `alt+t` | Open the board beside the focused pane, or focus it in this session |
| `alt+a` | Quick capture in a floating popup |

- Rex catches these keys in every pane, so the program in that pane never receives them. In Claude Code, `alt+t` toggles thinking.
- Pick other keys with `--board-key` and `--capture-key`, in Rex notation: `tsk setup rex --board-key ctrl+b>t`. `none` leaves an action without a key.
- The actions also appear in Rex's command list as `tsk: Open Board` and `tsk: Quick Capture`.

More: [Rex setup details](#rex-setup-details).

## Agent skill

`tsk setup` installs two skills for each agent:

| Skill | Teaches your agent to |
| --- | --- |
| `tsk-cli` | Read and update the board |
| `tsk-coordinator` | Run builder agents for you: assign tasks, review pull requests, and run live tests. [Coordinator skill](/docs/coordinator/) |

```sh
tsk setup           # find your agents and ask about each skill
tsk setup pi        # install tsk-cli for one agent
tsk setup pi --all  # install both skills for one agent
```

In a terminal, bare `tsk setup` finds your installed agents and asks about each skill in turn: `tsk-cli`, then `tsk-coordinator`. Answer each one yes or no.

To install for one agent, name it: `pi`, `omp`, `claude`, `cursor`, `grok`, `codex`, or `opencode`. Naming an agent installs `tsk-cli`. Add `--coordinator` for the other skill, or `--all` for both.

When an installed skill is older than your `tsk`, the next command you run in a terminal says so once, and names the command that updates it. Commands with `--json`, in a script, or run by a dispatched agent never print it.

Skill directories and options: [`tsk setup`](/docs/cli/#setup).

## First task

Open the board with `tsk`, `prefix+t` in Herdr, or `alt+t` in Rex. Press `+`, type a title, and press `Enter`. Or use the CLI:

```sh
tsk add -t "your task title"
```

Give your agent the task number to work on it. [Board guide](/docs/board/).

## Upgrade

| Installed with | Upgrade |
| --- | --- |
| Installer | `tsk update` |
| Homebrew | `brew update && brew upgrade tsk`, then `tsk setup agents --yes --installed` for the agent skills |
| Source | Pull and rebuild |

`tsk update` runs the same checksum-verifying installer for the latest stable release. It ignores a `TSK_VERSION` in your shell and never moves to an older release. On a Homebrew copy it prints the two commands above instead.

After it replaces the binary, `tsk update` refreshes what you already set up:

- **Herdr plugin:** re-registered without asking when both plugin shortcuts are bound, on any keys. Reload Herdr's config afterwards. If Herdr is installed but not set up, it asks as a first install does.
- **Rex keys:** on macOS and Linux, rewritten without asking when the Rex config loads them, keeping your keys. If Rex is installed but not set up, it asks as a first install does. On Windows, rerun `tsk setup rex` yourself.
- **Agent skills:** outdated skills are updated. In a terminal it asks once (for example `tsk skill installed for claude (v1.2.0), codex (v1.2.0); update to v1.3.0? [Y/n]`), and without a terminal it updates unattended. It refreshes only the skills an agent already has, so a skill you declined stays out. It never adds a skill for an agent that had none, unless no agent has one: then it asks the first-install questions.
- A refresh that fails leaves the new binary in place and prints the `tsk setup` command to run.

Close and reopen running boards to use the new binary.

**Windows:** close every other running board first. `tsk update` stages the new `tsk.exe` and returns. The running file is replaced, and the refresh finished, after `tsk` exits. If that step fails, `.tsk-update-error.log` beside `tsk.exe` says why and how to retry.

The board shows a notice when a newer release is out. [Update check settings](/docs/storage/#update-check).

## Uninstall

| Installed with | Remove |
| --- | --- |
| Installer | Delete `tsk` from its install directory, `~/.local/bin` by default. On Windows, delete `%LOCALAPPDATA%\Programs\tsk\bin\tsk.exe` |
| Homebrew | `brew uninstall tsk` |

Your [task data](/docs/storage/#location) stays in place.

- **Herdr:** run `herdr plugin unlink herdr-tsk`, remove the two shortcut bindings from Herdr's config, and reload it.
- **Rex:** delete `tsk.lua` beside your Rex `init.lua`, remove the `require("tsk")` line from `init.lua`, and run `rex config reload`.
- **PATH on macOS and Linux:** remove the `# tsk PATH` comment and the `case` line under it from the startup files the installer named.
- **PATH on Windows:** remove the tsk install directory from your user `Path` variable.

## Installer reference

### Options

| Option | Installer | Effect |
| --- | --- | --- |
| `TSK_VERSION=vX.Y.Z` | Both | Install that release instead of the latest stable one |
| `TSK_INSTALL_DIR=<dir>` | Both | Install in this absolute directory. The setup asks are skipped |
| `--help` | `install.sh` | Show help without downloading |
| `-NoPathUpdate` | `install.ps1` | Leave your user PATH unchanged |
| `-Help` | `install.ps1` | Show help without network access |

Set the variables in the environment, for example `curl -fsSL https://gettsk.sh/install.sh | TSK_INSTALL_DIR="$HOME/bin" sh`. To pass a PowerShell switch, download the script first, then run `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -NoPathUpdate`.

- `TSK_INSTALL_DIR` must be absolute and must not contain a newline or a PATH separator (`:` on macOS and Linux, `;` on Windows).
- `install.sh` needs `curl`, `tar`, and `sha256sum` or `shasum`, plus standard tools such as `sed` and `awk`.

### PATH

When the install directory is not on PATH, the installer adds it:

| Shell | Where |
| --- | --- |
| Zsh | `$ZDOTDIR/.zshrc`, or `~/.zshrc` |
| Bash | `~/.bashrc`, and the first of `~/.bash_profile`, `~/.bash_login`, or `~/.profile` that exists (`~/.profile` if none does) |
| Windows | Your user PATH |

- Other shells: the installer prints the directory to add yourself.
- It never sources your startup files. It skips a symlinked or unwritable one and says what to add by hand.
- A PATH change that fails never undoes the install.

### Prompts and closing message

The installer asks only in an interactive terminal, and only when it installs in the default directory. `curl | sh` can still ask: it reads your answer from the terminal.

| Prompt | When | Yes runs |
| --- | --- | --- |
| `Herdr detected. Set up the Herdr plugin now? [y/N]` | Herdr is on PATH | `tsk setup herdr` |
| `Rex detected. Add the tsk board (alt+t) and quick capture (alt+a) keys to Rex now? [y/N]` | Rex is on PATH | `tsk setup rex` |
| `Agents detected: claude, pi. Install tsk-cli, the skill for the board, for them? [y/N]` | Coding agents are found | `tsk setup agents --yes --cli` |
| `Install tsk-coordinator, the skill for running builder agents, for them too? [y/N]` | Right after, whatever the first answer | `tsk setup agents --yes --coordinator` |

With `CI` set, or without a terminal, it skips every prompt so it never hangs. A setup that fails never undoes the install.

It ends with one closing message, with a row for each setup step still to run:

```text
Done. Run tsk in a project directory to open the board.

    Herdr plugin:  tsk setup herdr
    Rex keys:      tsk setup rex
    Agent skills:  tsk setup
```

- After Herdr setup ran, the first line ends `, or press prefix+t in Herdr.` instead. After only Rex setup ran, it names the board key setup bound, such as `, or press alt+t in Rex.`
- `Herdr plugin:` appears when Herdr is installed but its setup was declined, skipped, or failed.
- `Rex keys:` appears the same way for Rex.
- `Agent skills:` appears when agents were found but `tsk-cli` was declined, skipped, or failed.
- With `TSK_INSTALL_DIR`, the installer never runs the new binary. It prints `Custom install directory: setup was not run. When you are ready:`, then the setup rows with the binary's full path.

## Herdr setup details

`tsk setup herdr` registers the plugin with your installed `tsk`. No source checkout is needed.

- **Version:** Herdr 0.9 or newer, including Herdr's `0.9.0-preview.*` Windows builds. An older Herdr is refused before anything is written: `herdr 0.8.2 found; tsk needs 0.9.0 or newer. Update Herdr, then run tsk setup herdr again`.
- **Config file:** `HERDR_CONFIG_PATH`, else `$XDG_CONFIG_HOME/herdr/config.toml`, else `~/.config/herdr/config.toml`. On Windows: `HERDR_CONFIG_PATH`, else `%XDG_CONFIG_HOME%\herdr\config.toml`, else `%APPDATA%\herdr\config.toml`, else `%USERPROFILE%\AppData\Roaming\herdr\config.toml`.
- **Backup:** before changing the config, setup saves a copy beside it, `config.toml.tsk-backup-<YYYYMMDD-HHMMSS>` in UTC. A second setup in the same second adds `-1`, `-2`, and so on.
- **Symlinks:** a symlinked config file or `herdr` directory (dotfiles) is followed. Setup edits the real file, keeps the link, and saves the copy beside the real file. A dangling or looping link is refused before any change.
- **Shortcut conflicts:** setup asks before replacing a binding. Declining keeps yours, and the output says so. Without a terminal, a conflict stops setup before it writes anything.
- **Your own keys:** a plugin command you already bound to another key keeps it. Setup does not add the default shortcut beside it.
- **Reruns:** running setup again updates the registration without duplicating bindings.
- **Binary path:** setup records the `tsk` you ran. Run the one on your PATH, not a versioned Homebrew Cellar path, so upgrades keep working.
- **Shortcuts:** `prefix+t` and `prefix+a` run your `tsk` directly, with no shell or PowerShell script in between.

Installing a new tsk does not refresh the registration by itself. `tsk update` refreshes it, and so does running `tsk setup herdr` again.

## Rex setup details

`tsk setup rex` adds two actions, `tsk_board` and `tsk_capture`, and their keys to your Rex config, then runs `rex config reload`.

- **Version:** Rex with server API revision 10 or newer (`rex version`). An older Rex is refused before anything is written.
- **Running Rex:** setup reads the keys already in use from the running Rex, so Rex must be running. A Rex server that reads a different config file is refused.
- **Config files:** `REX_CONFIG`, else `$XDG_CONFIG_HOME/rex/init.lua`, else `~/.config/rex/init.lua`. On Windows: `REX_CONFIG`, else `%APPDATA%\rex\init.lua` (or `%USERPROFILE%\AppData\Roaming\rex\init.lua`). Setup writes `tsk.lua` beside it and adds one `require("tsk")` line to the end of `init.lua`, creating it if needed. Your other lines are never changed.
- **Load order:** setup keeps its `require` line last in `init.lua`, moving it back on a rerun, so its keys win. If a later binding still takes one, setup names it.
- **`tsk.lua` is tsk's:** reruns rewrite it, so put your own changes in `init.lua`. Setup refuses a `tsk.lua` it did not write.
- **Backup:** before changing `init.lua`, setup saves a copy beside it, `init.lua.tsk-backup-<YYYYMMDD-HHMMSS>` in UTC.
- **Checks:** a config Rex reports errors in is refused before any change. After the change, Rex checks the merged config. If it reports errors, setup puts both files back.
- **Shortcut conflicts:** setup asks before taking a key that one of your bindings uses, or that starts or extends one of your key sequences. Declining leaves that action without a key. Without a terminal, a conflict stops setup before it writes anything.
- **Edited `init.lua` by hand?** Rex does not watch its config, and setup checks keys against the config Rex has loaded. Run `rex config reload` first, or setup cannot see your new bindings.
- **Your own keys:** an action you already bound in `init.lua` gets no default key. A rerun without key flags keeps the keys the last setup chose, and keeps any key you agreed to hand over.
- **Binary path:** `tsk.lua` launches the `tsk` you ran by its full path, so it works when Rex's shell has a different PATH.
- **Selected text:** Rex quick capture opens with an empty title. Herdr's popup prefills the selected text; Rex has no way to pass it yet.
- **Windows:** save `init.lua` as UTF-8 without a byte order mark. Rex rejects one at the start of the file.

Check whether setup is in place with `tsk setup rex --check`. It prints `bound` or `unbound` and never contacts Rex.

## Manual archives

Download your platform's archive and `SHA256SUMS` from the same [release](https://github.com/smarzban/tsk/releases).

| Platform | Archive target |
| --- | --- |
| macOS Apple silicon | `aarch64-apple-darwin` |
| macOS Intel | `x86_64-apple-darwin` |
| Linux ARM64 | `aarch64-unknown-linux-musl` |
| Linux x86-64 | `x86_64-unknown-linux-musl` |
| Windows 10/11 ARM64 | `aarch64-pc-windows-msvc` |
| Windows 10/11 x86-64 | `x86_64-pc-windows-msvc` |

Archives are named `tsk-vX.Y.Z-<target>.tar.gz`. Windows archives are `.zip` files holding `tsk.exe`.

1. Hash the archive: `shasum -a 256` on macOS, `sha256sum` on Linux, or `Get-FileHash -Algorithm SHA256` on Windows.
2. Compare the full digest with the archive's line in `SHA256SUMS`.
3. Extract the executable into a directory on your PATH.

## Source build

Requires Rust 1.96.0:

```sh
git clone https://github.com/smarzban/tsk.git
cd tsk
cargo build --release
export PATH="$PWD/target/release:$PATH"
```

To develop the Herdr plugin from a checkout, run `herdr plugin link "$PWD"` (Herdr 0.9 or newer). Rebuild after pulling changes.

[Contributing](https://github.com/smarzban/tsk/blob/main/CONTRIBUTING.md) · [Storage and configuration](/docs/storage/)
