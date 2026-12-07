<p align="center">
  <img src="build/icon.png" alt="Collate" width="96" height="96" />
</p>

<h1 align="center">Collate</h1>

<p align="center"><strong>Review staged changes before they become commits</strong></p>

<p align="center">
  A local multi-repository review workbench for macOS and Windows.<br />
  Stage what you mean to ship, let the model pull its own context from a frozen snapshot,<br />
  and commit only after you have read the report.
</p>

<p align="center">
  <a href="https://github.com/DashingMonkey/collate/releases"><img src="https://img.shields.io/badge/download-releases-6f6fff?style=flat-square" alt="Download releases" /></a>
  <a href="https://github.com/DashingMonkey/collate/releases"><img src="https://img.shields.io/badge/version-1.1.0-6f6fff?style=flat-square" alt="Version 1.1.0" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-3b9b69?style=flat-square" alt="MIT license" /></a>
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows-4b5563?style=flat-square" alt="macOS and Windows" />
  <img src="https://img.shields.io/badge/Tauri%20v2-Rust%20%2B%20React-24c8db?style=flat-square" alt="Tauri v2" />
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#interface">Interface</a> ·
  <a href="#features">Features</a> ·
  <a href="#project-layout">Project layout</a> ·
  <a href="#development">Development</a> ·
  <a href="README.zh-CN.md">简体中文</a>
</p>

Collate is a desktop workbench that treats **staging** as the review unit. Instead of reviewing a branch or a diff dump, you stage exactly what you intend to commit, and Collate freezes that index into an immutable snapshot. The model then reads from the snapshot with tools — `read_diff`, `list_files`, `read_file`, `search_code` — so every claim in the report is traceable to evidence it actually fetched.

Git is never bundled. Collate drives the system `git` binary with argument arrays, keeps your hooks and signing configuration, and re-checks `HEAD` and the index tree before and after every write.

## Quick start

Requirements: system Git, Node.js (pinned in `.node-version`) and the Rust toolchain pinned in `rust-toolchain.toml`. Git is not distributed with the app; you can also point Collate at a specific `git` path in settings.

```sh
npm ci
npm run dev
```

`dev` starts Vite with hot reload behind the Tauri v2 shell. Edits under `src/` reload instantly; changes under `core/` or `src-tauri/` trigger a Rust rebuild.

```sh
npm run build
```

Bundles the desktop app: `target/release/bundle/macos/Collate.app` on macOS (the `.dmg` is produced separately in CI via `hdiutil`), `target/release/Collate.exe` plus an NSIS installer on Windows. Release builds reuse the system WebView (WKWebView / WebView2) and statically link the review engine, so the binary stays well under 30 MB.

### Platform support

Prebuilt binaries are published for **Windows only** for now. The macOS build is not code-signed or notarized yet, so a downloaded `.app` would be stopped by Gatekeeper — build it from source instead; the steps above work as-is on Apple silicon.

## Interface

Screenshots below are rendered from the real interface with sample data. Click to enlarge.

| Light | Dark |
| :---: | :---: |
| [![Light workbench](doc/images/workbench-en-light.png)](doc/images/workbench-en-light.png) | [![Dark workbench](doc/images/workbench-en-dark.png)](doc/images/workbench-en-dark.png) |

The interface ships in Chinese as well — see the [Chinese README](README.zh-CN.md) for the same workbench with a Chinese UI.

## Features

- **Multi-repository staging desk** — discovers every Git repository under one workspace folder, filters by path, and shows partially staged files (`MM`) in both the staged and working-tree groups instead of hiding one of them.
- **Read-only diffs that stay out of the way** — a floating, non-modal Monaco diff drawer; the workbench behind it keeps its scroll position and selection.
- **Git history graph** — Bézier branch lanes, hover cards with the full message and `--stat`, colored refs, inline file diffs, and right-click to push any commit — one per repository — into a review.
- **Model-driven evidence gathering** — DeepSeek, GLM and any Chat Completions–compatible endpoint. After the snapshot is frozen, the model calls tools to fetch diffs and surrounding code on demand, and can dispatch parallel read-only sub-agents, optionally guided by your own `SKILL.md`.
- **Reports you can audit later** — archived as Markdown with Mermaid diagrams, stored next to the immutable snapshot that produced them.
- **Streaming commit messages** — generated against your repository rules, stop in place, restore the previous draft in one click.
- **Safe Git writes** — normal `git commit` with hooks and signing preserved; `HEAD` and index tree verified before and after; non-force pushes pinned to a verified OID; no silent rollback or replay on failure.
- **Local credential vault** — provider keys sealed with AES-256-GCM in a local envelope store under the app data directory (`secrets/`), with plaintext key buffers zeroized on drop. On Windows, `vault.key` is additionally wrapped via DPAPI (`CryptProtectData`); on macOS/Linux (unsigned source builds), `vault.key` sits alongside the ciphertext with `0700`/`0600` permissions. Keys never enter settings files or the renderer. This protects against copied settings and backups, not against other processes running as the same OS user.
- **Bilingual, light and dark** — Chinese and English UI following the system language, with Alabaster (light) and Obsidian (dark) themes plus alternate accent colors.

## Project layout

| Path | Responsibility |
| --- | --- |
| `src/` | Workbench UI, read-only Monaco diff, Git graph, report rendering, Tauri RPC bridge, settings |
| `src-tauri/` | Tauri v2 window shell, in-process core bridge, whitelisted RPC, streaming LLM executor, multi-agent orchestration, AES-256-GCM credential vault, skills, update checks |
| `core/src/` | Git execution with argument arrays, path capabilities, immutable snapshots, SQLite persistence, commit plans (statically linked into `src-tauri`) |
| `core/schema.sql` | SQLite baseline schema plus incremental migrations via `PRAGMA user_version` |
| `shared/generated/` | Rust DTO bindings exported by `cargo test -p collate-core export_bindings` |
| `shared/api.ts`, `shared/methods.ts` | Front-end type contract and the RPC method whitelist (asserted against `src-tauri/src/lib.rs`) |
| `tests/`, `core/tests/`, `src-tauri/src/` | Front-end, contract and i18n tests, Rust core behavior tests, Tauri integration tests |

## Development

```sh
npm run check          # typecheck + vitest + cargo test + fmt + clippy
npm run format:check   # prettier
npm run test           # vitest + cargo test only
```

`shared/generated/` is produced by the `export_bindings` test. CI fails when the checked-in bindings drift, so run `npm run gen` after changing Rust DTOs.

`Desktop verification` runs on release tags, pull requests and manual dispatch — not on every commit. It checks both `windows-2025` and `macos-15`, so the macOS build-from-source path stays verified without spending ten minutes on every push.

## License

Released under the [MIT License](LICENSE).
