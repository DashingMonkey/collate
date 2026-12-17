import { spawnSync } from 'node:child_process';
import { chmod, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { expect, it } from 'vitest';
import { IPC_METHODS } from '../shared/methods';
import { DEFAULT_MESSAGE_RULE_PROMPT, cleanCodeFence, cleanStreamingCodeFence } from '../shared/rules';
import { graphRows } from '../src/graph';
import type { HistoryCommit } from '../shared/types';

it('keeps frontend IPC_METHODS in exact sync with Rust Tauri ALLOWED_METHODS and blocks internal commands', async () => {
  const libRs = await readFile(path.resolve('src-tauri/src/lib.rs'), 'utf8');
  const blockMatch = libRs.match(/const ALLOWED_METHODS:\s*&\[&str\]\s*=\s*&\[([\s\S]*?)\];/);
  expect(blockMatch).toBeTruthy();
  const rustMethods = [...blockMatch![1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);

  expect([...IPC_METHODS].sort()).toEqual([...rustMethods].sort());
  expect(rustMethods).not.toContain('core.hello');
  expect(rustMethods).not.toContain('context.read');
  expect(rustMethods).not.toContain('context.collectLockfiles');
  expect(rustMethods).not.toContain('context.gitLog');
  expect(rustMethods).not.toContain('context.gitBlame');
  expect(rustMethods).not.toContain('context.gitShow');
  expect(rustMethods).not.toContain('reviews.finish');
  expect(rustMethods).not.toContain('reviews.completeWithoutReport');
  expect(rustMethods).not.toContain('commits.execute');
  expect(rustMethods).not.toContain('agent.start');
  expect(rustMethods).not.toContain('agent.cancel');
  expect(rustMethods).not.toContain('agent.decidePermission');
});

it('grants workbench windows both show and set-focus capabilities for startup reveal', async () => {
  const capRaw = await readFile(path.resolve('src-tauri/capabilities/default.json'), 'utf8');
  const cap = JSON.parse(capRaw) as { windows: string[]; permissions: string[] };
  expect(cap.windows).toContain('main');
  expect(cap.windows).toContain('win-*');
  expect(cap.permissions).toContain('core:window:allow-show');
  expect(cap.permissions).toContain('core:window:allow-set-focus');
});

it('keeps built-in DEFAULT_MESSAGE_RULE_PROMPT identical across shared, core, and engine', async () => {
  const corePersistence = await readFile(path.resolve('core/src/service/persistence.rs'), 'utf8');
  const engineRules = await readFile(path.resolve('engine/src/rules.rs'), 'utf8');
  expect(corePersistence).toContain(DEFAULT_MESSAGE_RULE_PROMPT);
  expect(engineRules).toContain(DEFAULT_MESSAGE_RULE_PROMPT);
});

it('graph preserves all merge parent connections through expansion-independent rows', () => {
  const commits = [
    { oid: 'merge', parents: ['main', 'feature'] },
    { oid: 'feature', parents: ['root'] },
    { oid: 'main', parents: ['root'] },
    { oid: 'root', parents: [] },
  ].map((c) => ({ ...c, author: '', subject: '', time: '', refs: '' }) satisfies HistoryCommit);
  const rows = graphRows(commits);
  expect(rows[0].parents).toHaveLength(2);
  expect(rows[1].through).toHaveLength(1);
  expect(rows[3].parents).toHaveLength(0);
  expect(rows.every((r) => r.through.every((e) => e.to >= 0))).toBe(true);
});

it('strips markdown code fences cleanly for final and streaming commit messages', () => {
  expect(cleanCodeFence('```text\nfeat(ui): 完整消息\n```')).toBe('feat(ui): 完整消息');
  expect(cleanStreamingCodeFence('')).toBe('');
  expect(cleanStreamingCodeFence('`')).toBe('');
  expect(cleanStreamingCodeFence('``')).toBe('');
  expect(cleanStreamingCodeFence('```text')).toBe('');
  expect(cleanStreamingCodeFence('```text\nfeat(ui): 流式填入')).toBe('feat(ui): 流式填入');
  expect(cleanStreamingCodeFence('```text\nfeat(ui): 流式填入\n```')).toBe('feat(ui): 流式填入');
  expect(cleanStreamingCodeFence('feat(ui): 支持 `foo` 内联代码')).toBe('feat(ui): 支持 `foo` 内联代码');
});

it('keeps plugin SKILL.md copies and plugin.json versions in sync with the universal skill and package.json', async () => {
  const pkg = JSON.parse(await readFile(path.resolve('package.json'), 'utf8')) as { version: string };
  const universal = (await readFile(path.resolve('skills/collate-review/SKILL.md'), 'utf8')).replace(
    /\r\n/g,
    '\n',
  );
  const frontmatterMatch = universal.match(/^---\n([\s\S]*?)\n---\n([\s\S]*)$/);
  expect(frontmatterMatch).toBeTruthy();
  const expectedPluginSkill = `---\n${frontmatterMatch![1].replace(/^name:\s*.+$/m, 'name: review')}\n---\n${frontmatterMatch![2]}`;

  for (const manifestPath of [
    'integrations/claude-code-plugin/.claude-plugin/plugin.json',
    'integrations/cursor-plugin/.cursor-plugin/plugin.json',
  ]) {
    const manifest = JSON.parse(await readFile(path.resolve(manifestPath), 'utf8')) as { version: string };
    expect(manifest.version).toBe(pkg.version);
  }

  for (const skillPath of [
    'integrations/claude-code-plugin/skills/review/SKILL.md',
    'integrations/cursor-plugin/skills/review/SKILL.md',
  ]) {
    const actual = (await readFile(path.resolve(skillPath), 'utf8')).replace(/\r\n/g, '\n');
    expect(actual).toBe(expectedPluginSkill);
  }

  const expectedShim = (await readFile(path.resolve('scripts/run-collate.mjs'), 'utf8')).replace(
    /\r\n/g,
    '\n',
  );
  expect(expectedShim).toContain("args[1] === 'cursor-stop' || args[1] === 'cursor-post-edit'");
  expect(expectedShim).toContain('/Applications/Collate.app/Contents/Resources/bin/collate');
  expect(expectedShim).not.toContain('Contents/MacOS/collate');
  expect(expectedShim).toContain("'Programs', 'Collate', 'bin', 'collate.cmd'");
  expect(expectedShim).toContain("'Programs', 'Collate', 'Collate.exe'");
  expect(expectedShim).toContain('rem collate-managed-shim');
  expect(expectedShim).toContain(
    'findCaseInsensitiveExecutable(path.dirname(candidate), expectedName.toLowerCase())',
  );
  expect(expectedShim).toContain("COLLATE_FORCE_CLI: '1'");
  for (const shimPath of [
    'integrations/claude-code-plugin/bin/run-collate.mjs',
    'integrations/cursor-plugin/bin/run-collate.mjs',
  ]) {
    const actual = (await readFile(path.resolve(shimPath), 'utf8')).replace(/\r\n/g, '\n');
    expect(actual).toBe(expectedShim);
  }

  // 插件 hooks.json 中的脚本必须通过 node 调用并用双引号包裹路径，避免空格拆词且原生支持 Windows/macOS/Linux。
  const claudeHooks = JSON.parse(
    await readFile(path.resolve('integrations/claude-code-plugin/hooks/hooks.json'), 'utf8'),
  ) as { hooks: Record<string, Array<{ hooks?: Array<{ command: string }> }>> };
  for (const entries of Object.values(claudeHooks.hooks)) {
    for (const entry of entries) {
      for (const h of entry.hooks ?? []) {
        expect(h.command).toMatch(/^node "\$\{CLAUDE_PLUGIN_ROOT\}\/bin\/run-collate\.mjs" hook /);
      }
    }
  }

  const cursorHooks = JSON.parse(
    await readFile(path.resolve('integrations/cursor-plugin/hooks/hooks.json'), 'utf8'),
  ) as { hooks: Record<string, Array<{ command: string }>> };
  for (const entries of Object.values(cursorHooks.hooks)) {
    for (const entry of entries) {
      expect(entry.command).toMatch(/^node "\$\{CURSOR_PLUGIN_ROOT\}\/bin\/run-collate\.mjs" hook /);
    }
  }

  // 插件 .mcp.json 必须走跨平台 node 命令启动垫片。
  const claudeMcp = JSON.parse(
    await readFile(path.resolve('integrations/claude-code-plugin/.mcp.json'), 'utf8'),
  ) as { mcpServers: { collate: { command: string; args: string[] } } };
  expect(claudeMcp.mcpServers.collate.command).toBe('node');
  expect(claudeMcp.mcpServers.collate.args).toEqual(['${CLAUDE_PLUGIN_ROOT}/bin/run-collate.mjs', 'mcp']);

  const cursorMcp = JSON.parse(
    await readFile(path.resolve('integrations/cursor-plugin/.mcp.json'), 'utf8'),
  ) as { mcpServers: { collate: { command: string; args: string[] } } };
  expect(cursorMcp.mcpServers.collate.command).toBe('node');
  expect(cursorMcp.mcpServers.collate.args).toEqual(['${CURSOR_PLUGIN_ROOT}/bin/run-collate.mjs', 'mcp']);
});

it('executes cross-platform run-collate.mjs shim with exact-case lookup and argument passthrough', async () => {
  const tmp = await mkdtemp(path.join(os.tmpdir(), 'collate shim test-'));
  try {
    const isWin = process.platform === 'win32';
    const shimPath = path.resolve('scripts/run-collate.mjs');
    const fakeBin = path.join(tmp, isWin ? 'collate.cmd' : 'collate');
    if (isWin) {
      await writeFile(fakeBin, '@echo off\r\necho SHIM_OK:%*\r\nexit /b 0\r\n');
    } else {
      await writeFile(fakeBin, '#!/bin/sh\nprintf "SHIM_OK:%s\\n" "$*"\nexit 0\n');
      await chmod(fakeBin, 0o755);
    }

    const res = spawnSync(process.execPath, [shimPath, 'hook', 'claude-stop', '--mode', 'fast'], {
      env: { ...process.env, PATH: tmp, HOME: tmp, USERPROFILE: tmp, LOCALAPPDATA: tmp },
      encoding: 'utf8',
    });
    expect(res.status).toBe(0);
    expect(res.stdout.trim()).toBe('SHIM_OK:hook claude-stop --mode fast');
  } finally {
    await rm(tmp, { recursive: true, force: true });
  }
});

it('safely quotes Windows cmd.exe command lines for unmanaged .cmd shims', async () => {
  const shimUrl = pathToFileURL(path.resolve('scripts/run-collate.mjs')).href;
  const { quoteCmdBin, quoteCmdArg, buildCmdCommandLine } = (await import(shimUrl)) as {
    quoteCmdBin: (binPath: string) => string;
    quoteCmdArg: (value: string) => string;
    buildCmdCommandLine: (bin: string, args: string[]) => string;
  };

  expect(quoteCmdArg('hook')).toBe('hook');
  expect(quoteCmdArg('--mode')).toBe('--mode');
  expect(quoteCmdArg('')).toBe('""');
  expect(quoteCmdArg('C:\\My Repo')).toBe('"C:\\My Repo"');
  expect(quoteCmdArg('C:\\My Repo\\')).toBe('"C:\\My Repo\\\\"');
  expect(quoteCmdArg('a" & calc')).toBe('"a"" & calc"');
  expect(quoteCmdArg('a\\" & calc')).toBe('"a\\\\"" & calc"');
  expect(quoteCmdArg('%PATH%')).toBe('""^%"PATH"^%""');
  expect(quoteCmdArg('a,b;c')).toBe('"a,b;c"');
  expect(() => quoteCmdArg('safe\ncalc')).toThrow();
  expect(() => quoteCmdArg('safe\rcalc')).toThrow();
  expect(() => quoteCmdArg('safe\0calc')).toThrow();

  expect(quoteCmdBin('C:\\Users\\John Smith\\collate.cmd')).toBe('"C:\\Users\\John Smith\\collate.cmd"');
  expect(quoteCmdBin('C:\\Users\\100% Dev\\collate.cmd')).toBe('"C:\\Users\\100"^%" Dev\\collate.cmd"');
  expect(() => quoteCmdBin('C:\\bad"path\\collate.cmd')).toThrow();
  expect(() => quoteCmdBin('C:\\bad\npath\\collate.cmd')).toThrow();

  expect(
    buildCmdCommandLine('C:\\Users\\John Smith\\collate.cmd', [
      'hook',
      'claude-stop',
      '--path',
      'C:\\My Repo\\',
    ]),
  ).toBe('""C:\\Users\\John Smith\\collate.cmd" hook claude-stop --path "C:\\My Repo\\\\""');
});
