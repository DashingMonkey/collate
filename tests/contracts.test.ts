import { readFile } from 'node:fs/promises';
import path from 'node:path';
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
  expect(rustMethods).not.toContain('reviews.finish');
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

it('keeps built-in DEFAULT_MESSAGE_RULE_PROMPT identical across shared, core, and src-tauri', async () => {
  const corePersistence = await readFile(path.resolve('core/src/service/persistence.rs'), 'utf8');
  const tauriRules = await readFile(path.resolve('src-tauri/src/rules.rs'), 'utf8');
  expect(corePersistence).toContain(DEFAULT_MESSAGE_RULE_PROMPT);
  expect(tauriRules).toContain(DEFAULT_MESSAGE_RULE_PROMPT);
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
