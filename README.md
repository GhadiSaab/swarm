# Swarmy

Swarmy is a Linux terminal app for running coding agents in parallel and seeing
what your teammates' agents are working on. Use the agent CLIs you already have.
Each editing task gets its own Git worktree so you can review its changes before
applying them.

<img src="docs/media/project.png" alt="Swarmy project view with the lead's conversation and parallel task cards" width="860">

## Install

You need **Git** and at least one supported agent CLI installed and signed in.
Claude Code, Codex, and GitHub Copilot CLI can serve as the project lead. Swarmy
also supports Antigravity, OpenCode, and other ACP agents.

Download the archive for your CPU from [GitHub Releases](https://github.com/GhadiSaab/swarm/releases/latest).
Run `uname -m` if you are unsure which one to pick.

| `uname -m` | Download |
| --- | --- |
| `x86_64` | `swarmy-v…-linux-x86_64.tar.gz` |
| `aarch64` | `swarmy-v…-linux-aarch64.tar.gz` |
| `armv7l` | `swarmy-v…-linux-armv7.tar.gz` |

The binaries are statically linked for Linux distributions using glibc or musl,
including Ubuntu, Fedora, and Alpine. To check a download, run `sha256sum` on
the archive and compare the result with `SHA256SUMS` on the release page.

Extract the archive and run these commands from the extracted folder.

```sh
mkdir -p "$HOME/.local/bin"
install -m 755 swarmy "$HOME/.local/bin/swarmy"
export PATH="$HOME/.local/bin:$PATH"
swarmy --version
```

Add the `export` line to your shell profile if `~/.local/bin` is missing from your
usual `PATH`.

### Arch Linux

Download the x86-64 `.pkg.tar.zst` file from the same release page. From the
download folder, install it with Pacman.

```sh
sudo pacman -U ./swarmy-*-1-x86_64.pkg.tar.zst
swarmy --version
```

<details>
<summary>Build from source with Rust</summary>

```sh
cargo install --locked --git https://github.com/GhadiSaab/swarm --bin swarmy
```

</details>

## Try it on a project

1. Open a Git repo in your terminal and run `swarmy`. The setup wizard detects
   your installed CLIs and lets you choose a lead and worker permissions.
2. At the Home prompt, ask the lead to delegate two independent changes. On a sample repo, try
   “Start one thread to add an argument parser test and another to fix a typo
   in the README. Keep their changes separate.”
3. Open a thread to review its changes. With the default **Manual** finish
   policy, select **Apply** to bring those changes into your checkout.

Use `Ctrl+K` to navigate projects, threads, and settings. Work continues in the
background if you close the terminal. An eligible lead in **Active Lead** mode
can make small edits directly in the checkout. Use **Delegate** mode
(`Shift+Tab` on the project screen) to keep implementation in worker threads.

## Invite a teammate

Open the same repo on both machines. Use `Ctrl+K` to share your project and
send the invite to your teammate. They can join from the setup wizard or the
command palette. Each person runs their own signed-in agents. The shared view
shows teammate threads and highlights overlapping file edits.

Shared project activity is end-to-end encrypted. Direct sharing requires a
reachable host on your LAN or private network. For other setups, see the
[relay instructions](docs/user-guide.md#project-sharing-e2ee).

## Learn more

- [User guide](docs/user-guide.md) for permissions, sharing, configuration, SSH, and CLI commands.
- [Contributing](CONTRIBUTING.md) to report bugs or work on Swarmy.
- [MIT license](LICENSE).
