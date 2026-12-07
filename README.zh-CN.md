<p align="center">
  <img src="build/icon.png" alt="Collate" width="96" height="96" />
</p>

<h1 align="center">Collate</h1>

<p align="center"><strong>提交之前，先把暂存的改动看清楚</strong></p>

<p align="center">
  面向 macOS 与 Windows 的本地多仓库代码审查工作台。<br />
  暂存你真正要发布的文件，让模型在冻结快照上自行取证，<br />
  读完报告再提交。
</p>

<p align="center">
  <a href="https://github.com/DashingMonkey/collate/releases"><img src="https://img.shields.io/badge/下载-发布版本-6f6fff?style=flat-square" alt="下载发布版本" /></a>
  <a href="https://github.com/DashingMonkey/collate/releases"><img src="https://img.shields.io/badge/version-1.1.0-6f6fff?style=flat-square" alt="版本 1.1.0" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-3b9b69?style=flat-square" alt="MIT 许可证" /></a>
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows-4b5563?style=flat-square" alt="macOS 与 Windows" />
  <img src="https://img.shields.io/badge/Tauri%20v2-Rust%20%2B%20React-24c8db?style=flat-square" alt="Tauri v2" />
</p>

<p align="center">
  <a href="#快速开始">快速开始</a> ·
  <a href="#界面预览">界面预览</a> ·
  <a href="#核心功能">核心功能</a> ·
  <a href="#工程结构">工程结构</a> ·
  <a href="#开发">开发</a> ·
  <a href="README.md">English</a>
</p>

Collate 把**暂存区**当作审查单元。它不审查分支，也不审查一整块 diff：你先精确暂存要进这次提交的文件，Collate 把该索引冻结成不可变快照，模型再通过 `read_diff`、`list_files`、`read_file`、`search_code` 自主取证——报告里的每条结论，都对应它实际读过的文件。

Git 不随应用分发。Collate 用参数数组调用系统 `git`，保留你的 hooks 与签名配置，并在每次写操作前后复核 `HEAD` 与索引树。

## 快速开始

需要系统已安装 Git，并具备 `.node-version` 指定的 Node.js 与 `rust-toolchain.toml` 指定的 Rust 工具链。Git 不随应用分发，也可以在设置中手动指定 `git` 路径。

```sh
npm ci
npm run dev
```

`dev` 在 Tauri v2 原生壳中启动 Vite 热更新：修改 `src/` 即时生效，修改 `core/` 或 `src-tauri/` 会自动重新编译重启。

```sh
npm run build
```

打包桌面应用：macOS 产出 `target/release/bundle/macos/Collate.app`（`.dmg` 由 CI 用 `hdiutil` 另行制作），Windows 产出 `target/release/Collate.exe` 与 NSIS 安装包。Release 构建复用系统 WebView（WKWebView / WebView2），审查引擎静态链接进二进制，产物体积远小于 30 MB。

### 平台说明

预编译产物目前**只发布 Windows 版**。macOS 构建尚未签名与公证，下载的 `.app` 会被 Gatekeeper 拦下，请直接按上面的步骤从源码构建，Apple silicon 同样适用。

## 界面预览

以下图片使用真实界面与模拟数据渲染，支持点击查看大图。

| 浅色 | 深色 |
| :---: | :---: |
| [![浅色工作台](doc/images/workbench-zh-light.png)](doc/images/workbench-zh-light.png) | [![深色工作台](doc/images/workbench-zh-dark.png)](doc/images/workbench-zh-dark.png) |

界面同时提供英文版本，英文版 README 中的截图即英文界面。

## 核心功能

- **多仓库暂存工作台**：自动发现工作空间内的 Git 仓库，支持路径筛选；部分暂存（`MM`）同时出现在「暂存的更改」与「更改」两组，而不是藏掉其中一半。
- **不打断思路的只读 Diff**：浮动、非模态的 Monaco Diff 抽屉，背后工作台的滚动位置与选中状态保持不变。
- **Git 历史图谱**：贝塞尔分支泳道、悬停查看完整 message 与 `--stat`、彩色 refs、行内展开文件差异；右键即可把单个仓库（每仓 1 条）的历史提交加入右侧审查。
- **模型自主按需取证**：支持 DeepSeek、GLM 及任意 Chat Completions 兼容服务。快照冻结后由模型自行调用工具获取 Diff 与上下文，并可派发并行只读子代理，可搭配自定义或导入的 `SKILL.md`。
- **可回看的报告**：以 Markdown + Mermaid 归档，与产生它的不可变快照一同保存，事后可逐条追溯。
- **流式提交消息**：按仓库规则生成，可原位停止，一键恢复上一版草稿。
- **安全的 Git 写操作**：常规 `git commit` 保留 hooks 与签名；提交前后校验 `HEAD` 与索引树；非强制推送固定已验证 OID；异常不自动回滚或重放。
- **本地凭据库**：模型密钥以 AES-256-GCM 加密存放在应用数据目录的本地信封库（`secrets/`）中，内存明文在释放时自动清零（`zeroize`）。Windows 下主密钥 `vault.key` 额外使用系统 DPAPI（`CryptProtectData`）封装；macOS/Linux（未签名源码构建）下以 `0700`/`0600` 权限存放。Key 不写入设置文件，也不回传渲染进程。防护边界是误拷、云备份与设置文件泄露，不隔离同一系统用户下的其他进程。
- **中英双语与主题**：界面语言跟随系统，可选 Alabaster 浅色与 Obsidian 深色主题，并支持切换强调色。

## 工程结构

| 路径 | 职责 |
| --- | --- |
| `src/` | 前端工作台、只读 Monaco Diff、Git 图谱、报告渲染、Tauri RPC 桥接与设置 |
| `src-tauri/` | Tauri v2 原生窗口壳、进程内 Core 桥接、白名单 RPC、LLM 流式执行器、多代理编排、本地 AES-256-GCM 凭据库、Skills 与更新检查 |
| `core/src/` | Git 参数数组执行、路径能力、不可变快照、SQLite 持久化与提交计划（作为 Rust 库静态链接进 `src-tauri`） |
| `core/schema.sql` | SQLite 基线结构，配合 `PRAGMA user_version` 做增量迁移 |
| `shared/generated/` | `cargo test -p collate-core export_bindings` 自动导出的 Rust DTO 类型 |
| `shared/api.ts`、`shared/methods.ts` | 前端类型契约与 RPC 方法白名单（与 `src-tauri/src/lib.rs` 静态对齐） |
| `tests/`、`core/tests/`、`src-tauri/src/` | 前端/契约/i18n 单测、Rust Core 行为测试与 Tauri 端到端集成测试 |

## 开发

```sh
npm run check          # 类型检查 + vitest + cargo test + fmt + clippy
npm run format:check   # prettier
npm run test           # 仅 vitest + cargo test
```

`shared/generated/` 由 `export_bindings` 测试生成。入库的绑定与代码不一致时 CI 会失败，改动 Rust DTO 后请先跑 `npm run gen`。

`Desktop verification` 只在发版 tag、PR 和手动触发时运行，日常提交不跑；它会同时验证 `windows-2025` 与 `macos-15`，既守住 macOS 源码构建这条路径，也不必每次推送都等十分钟。

## 许可证

基于 [MIT 许可证](LICENSE) 开源。
