<p align="center"><img src="xmax-logo.png" alt="XMAX" width="96" /></p>

<h1 align="center">XMAX</h1>

<p align="center">A lightweight Windows desktop console for coding agents — Rust + Tauri v2.</p>

<p align="center"><b>English</b> | <a href="README.fa.md">فارسی</a></p>

XMAX puts **Claude Code** (main harness) and **OpenCode** (alternative harness) behind one minimal, terminal-dark window. Pick a model and a harness inside the prompt box, open a project folder, and watch the agent stream its answer live. Models come from Claude, OpenCode, Codex and Antigravity providers; the app itself stays small and fast.

![XMAX main window](docs/screenshots/main.png)

## Features

- **Sessions and projects sidebar** — session history, recent project folders, and a live git section (branch, changed files, diff viewer).
- **Prompt box with model and harness pickers** — models grouped by provider (Claude, OpenCode, Codex, Antigravity), harness switch between Claude Code and OpenCode, plan mode toggle, `@file` mentions with attachment chips, send/stop.
- **Live streaming output** — text streams line by line, tool calls are listed, token usage and cost appear in the status bar.
- **Parallel runs** — one active run per session; switch sessions while other runs keep going.
- **Harness and Models pages** — choose the default harness, toggle model sources, browse and refresh models.
- **Settings** — default harness, masked per-provider API keys editable in-app (stored locally, applied without restart), OpenCode status, theme/font, "Confirm before running commands" toggle, voice off.
- **In-app CLI setup** — detects Claude Code and OpenCode, shows a check mark and version, installs a missing CLI with the official npm command (`npm install -g @anthropic-ai/claude-code` / `npm install -g @opencode/cli`) with live output and automatic re-detect, shows the real error and a Retry button on failure. A harness whose CLI is missing is disabled with a reason while the other harness keeps working.
- **Confirmations before actions** — dangerous commands and file edits show an Approve / Deny row inside the chat flow; edits include a diff preview. Turning off "Confirm before running commands" auto-approves.
- **Git checkpoints with one-click undo** — before every non-plan run in a git repository XMAX snapshots the working tree (without touching `HEAD` or the index); clicking `undo` under the prompt restores modified files and removes files the run created.
- **Lightweight** — ~78 MB idle private working set, sub-second startup, one ~12 MB executable.

## Screenshots

| Settings | Setup (one CLI missing) |
|---|---|
| ![Settings](docs/screenshots/settings.png) | ![Setup](docs/screenshots/setup-one-missing.png) |

| Dangerous command confirmation | Diff confirmation |
|---|---|
| ![Command confirmation](docs/screenshots/confirm-command.png) | ![Diff confirmation](docs/screenshots/confirm-diff.png) |

| Checkpoint undo | Install failure with Retry |
|---|---|
| ![Checkpoint undo](docs/screenshots/checkpoint-undo.png) | ![Install failure](docs/screenshots/install-failed.png) |

| Harness page | Models page |
|---|---|
| ![Harness](docs/screenshots/harness.png) | ![Models](docs/screenshots/models.png) |

## Measured performance

Measured on the release build on an Intel Core i3-10100F, 15.9 GB RAM, Windows 11 Pro (10.0.26300):

| Metric | Measured |
|---|---|
| Idle memory (Task Manager private working set, 3 runs) | 78.0 / 78.3 / 78.2 MB — median **78.2 MB** |
| Startup (process start → ready, 3 runs) | 716 / 651 / 717 ms — median **716 ms** |
| App binary (`xmax-app.exe`) | **12,338,176 bytes** (11.77 MiB) |
| Windows installer (`xmax_0.1.0_x64-setup.exe`) | **4,796,104 bytes** (4.57 MiB) |
| Harness memory during a real OpenCode run | 233.6 MB private WS total: `opencode run` 45.0 MB + `opencode serve --stdio` 181.3 MB + `cmd.exe`/`conhost` 7.2 MB |

## Install (Windows)

1. Download `xmax_0.1.0_x64-setup.exe` from the [Releases](../../releases) page.
2. Run it. It installs per-user to `%LOCALAPPDATA%\xmax` (no admin rights needed) and bundles the WebView2 bootstrapper, so the WebView2 runtime is installed automatically if it is missing.
3. Launch **XMAX** from the Start menu.
4. Open **Settings** and paste your API key(s) — Anthropic, OpenAI and Gemini keys are masked, stored locally in `%APPDATA%\com.xmax.app\keys.json`, never logged, and take effect on the next run without restarting. Alternatively keep a `.env` file next to the executable or in the working folder (see `.env.example`).
5. Open **Settings → Setup**: XMAX detects Claude Code and OpenCode and shows their versions. If one is missing, click **Install** (runs the official npm command; Node.js/npm must be on `PATH`).
6. Open a folder, choose a model and harness in the prompt box, and send a prompt.

XMAX drives the official Claude Code and OpenCode CLIs — it does not bundle them. Claude Code needs an Anthropic API key; OpenCode uses its own credentials (`opencode auth login`).

## Build from source

Prerequisites: Rust (stable, MSVC toolchain), Node.js/npm (only for the in-app CLI installer), WebView2 runtime (preinstalled on Windows 11), and the Tauri v2 CLI for packaging.

```bash
# build the app
cargo build --release -p xmax-app

# run the test suite and lints
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# build the Windows installer (NSIS, per-user, WebView2 bootstrapper embedded)
cargo install tauri-cli --version "^2"   # once
cd crates/xmax-app
cargo tauri build --bundles nsis
```

Outputs:

- `target/release/xmax-app.exe`
- `target/release/bundle/nsis/xmax_0.1.0_x64-setup.exe`

## Configuration and data locations

| Path | Contents |
|---|---|
| `%APPDATA%\com.xmax.app\keys.json` | API keys saved in Settings (overrides `.env`) |
| `%APPDATA%\com.xmax.app\preferences.json` | Harness, model, model sources, recent folders, plan mode, confirm toggle |
| `%APPDATA%\com.xmax.app\sessions\` | Session history |
| `%APPDATA%\com.xmax.app\models_cache.json` | Cached model catalog |
| `.env` (optional, next to the exe or working folder) | `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY` — see `.env.example` |

## Security

- API keys are stored only on this machine, masked in the UI, never logged, never returned to the UI, and passed only to the selected provider's CLI through its environment.
- `.env`, `keys.json` and build output are gitignored.
- Commands and file edits require confirmation by default; the toggle in Settings controls this.
- Git checkpoints let you undo the file changes of a run with one click.

## Project layout

| Crate | Responsibility |
|---|---|
| `crates/xmax-core` | Config and `.env` loading, local key store, session store, router, git checkpoints, diff preview, file mentions |
| `crates/xmax-harness` | `Harness` trait, Claude Code (stream-json stdin protocol, `can_use_tool` host prompts), OpenCode (`opencode run --format json`), CLI detection and install specs |
| `crates/xmax-providers` | Model catalogs for Claude, OpenCode, Codex and Antigravity |
| `crates/xmax-app` | Tauri v2 app: commands, events, UI (`ui/`), icons, bundle config |

## Documentation

`ARCHITECTURE.md`, `DESIGN.md`, `PROJECT.md`, `STRUCTURE.md`, `BUILD-STEPS.md`, `CHECKLIST.md`, `skills/` and the UI mockups in `docs/ui/` document the design and build process (these planning documents are in Persian). Real-app screenshots live in `docs/screenshots/`.

## License

MIT — see [LICENSE](LICENSE).
