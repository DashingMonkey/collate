#!/usr/bin/env node
// Collate cross-platform launcher shim for Claude Code / Cursor plugins.
// Runs natively on macOS, Linux, and Windows (no POSIX sh required) and probes
// PATH plus standard desktop-bundled install locations so minimal-PATH GUI hosts
// prefer the dedicated `collate` CLI and seamlessly fall back to single-file
// portable `Collate.exe` on Windows.

import { spawn } from 'node:child_process';
import {
  accessSync,
  constants,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const isWindows = process.platform === 'win32';
const MANAGED_SHIM_MARKER = 'rem collate-managed-shim';

function isExactCasedExecutable(candidate, expectedName) {
  try {
    const st = statSync(candidate);
    if (!st.isFile()) return false;
    if (!isWindows) {
      accessSync(candidate, constants.X_OK);
    }
    const dir = path.dirname(candidate);
    const entries = readdirSync(dir);
    return entries.includes(expectedName);
  } catch {
    return false;
  }
}

function findCaseInsensitiveExecutable(dir, expectedLowerName) {
  try {
    const entries = readdirSync(dir);
    const matched = entries.find((entry) => entry.toLowerCase() === expectedLowerName);
    if (!matched) return null;
    const candidate = path.join(dir, matched);
    const st = statSync(candidate);
    if (!st.isFile()) return null;
    if (!isWindows) {
      accessSync(candidate, constants.X_OK);
    }
    return candidate;
  } catch {
    return null;
  }
}

function resolveCandidateTarget(candidate) {
  if (!isWindows || !candidate.toLowerCase().endsWith('.cmd')) {
    return candidate;
  }
  try {
    const raw = readFileSync(candidate, 'utf8');
    let hasMarker = false;
    for (const line of raw.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (trimmed.toLowerCase() === MANAGED_SHIM_MARKER) {
        hasMarker = true;
        continue;
      }
      if (hasMarker && trimmed.startsWith('"')) {
        const endQuote = trimmed.indexOf('"', 1);
        if (endQuote > 1 && trimmed.slice(endQuote + 1).trim() === '%*') {
          const target = trimmed.slice(1, endQuote).replace(/%%/g, '%');
          if (target) {
            try {
              if (statSync(target).isFile()) {
                return target;
              }
            } catch {
              // Target executable moved or removed; skip stale managed shim and keep probing.
            }
          }
          return null;
        }
      }
    }
    if (hasMarker) return null;
  } catch {
    return null;
  }
  return candidate;
}

function resolveCollateBin() {
  const pathEnv = process.env.PATH || '';
  const pathDirs = pathEnv.split(path.delimiter).filter(Boolean);

  // 1. Prefer dedicated lowercase CLI binary (`collate` / `collate.exe` / `collate.cmd`) in PATH.
  const names = isWindows ? ['collate.exe', 'collate.cmd'] : ['collate'];
  for (const dir of pathDirs) {
    for (const name of names) {
      const candidate = path.join(dir, name);
      if (isExactCasedExecutable(candidate, name)) {
        const resolved = resolveCandidateTarget(candidate);
        if (resolved) return resolved;
      }
    }
  }

  // 2. On Windows, fall back to case-insensitive `Collate.exe` / `Collate.cmd` in PATH
  //    (single-file portable `Collate.exe` natively dispatches `mcp`, `hook`, `review`, etc. without launching GUI).
  if (isWindows) {
    for (const dir of pathDirs) {
      for (const lowerName of ['collate.exe', 'collate.cmd']) {
        const hit = findCaseInsensitiveExecutable(dir, lowerName);
        if (hit) {
          const resolved = resolveCandidateTarget(hit);
          if (resolved) return resolved;
        }
      }
    }
  }

  const home = os.homedir();
  const standardCandidates = isWindows
    ? [
        process.env.LOCALAPPDATA
          ? path.join(process.env.LOCALAPPDATA, 'Programs', 'Collate', 'bin', 'collate.exe')
          : '',
        process.env.ProgramFiles ? path.join(process.env.ProgramFiles, 'Collate', 'bin', 'collate.exe') : '',
        process.env.LOCALAPPDATA
          ? path.join(process.env.LOCALAPPDATA, 'Programs', 'Collate', 'bin', 'collate.cmd')
          : '',
        process.env.LOCALAPPDATA
          ? path.join(process.env.LOCALAPPDATA, 'Programs', 'Collate', 'Collate.exe')
          : '',
        process.env.ProgramFiles ? path.join(process.env.ProgramFiles, 'Collate', 'Collate.exe') : '',
      ]
    : [
        home ? path.join(home, '.local', 'bin', 'collate') : '',
        '/opt/homebrew/bin/collate',
        '/usr/local/bin/collate',
        '/Applications/Collate.app/Contents/Resources/bin/collate',
        home ? path.join(home, 'Applications', 'Collate.app', 'Contents', 'Resources', 'bin', 'collate') : '',
      ];

  for (const candidate of standardCandidates) {
    if (!candidate) continue;
    const expectedName = path.basename(candidate);
    const hit = isWindows
      ? findCaseInsensitiveExecutable(path.dirname(candidate), expectedName.toLowerCase())
      : isExactCasedExecutable(candidate, expectedName)
        ? candidate
        : null;
    if (!hit) continue;
    const resolved = resolveCandidateTarget(hit);
    if (resolved) return resolved;
  }

  return null;
}

function failMissing(args) {
  // Fail-Open for hook invocations so a missing binary never disrupts the coding loop.
  if (args[0] === 'hook') {
    try {
      const markerDir = path.join(os.tmpdir(), 'collate-shim-hints');
      mkdirSync(markerDir, { recursive: true });
      const markerFile = path.join(markerDir, `missing-${process.ppid || 0}.flag`);
      let alreadyWarned = false;
      try {
        statSync(markerFile);
        alreadyWarned = true;
      } catch {
        alreadyWarned = false;
      }
      if (!alreadyWarned) {
        writeFileSync(markerFile, '');
        process.stderr.write(
          '[collate] `collate` binary not found in PATH or Collate app bundle. Open Collate Settings -> CLI & Agent Integrations to install it.\n',
        );
      }
    } catch {
      // Ignore hint marker I/O failures to stay strictly Fail-Open.
    }
    if (args[1] === 'cursor-stop' || args[1] === 'cursor-post-edit') {
      process.stdout.write('{}\n');
    }
    process.exit(0);
  }

  process.stderr.write(
    '[collate] `collate` binary not found. Install Collate Desktop and click "Install CLI to PATH" in Settings, or place `collate` in ~/.local/bin.\n',
  );
  process.exit(127);
}

// Node 18.20+/20.12+/22+ 直接 spawn .cmd/.bat 会抛 EINVAL（CVE-2024-27980 防护），
// Windows 下这类包装脚本必须经 cmd.exe 转发；始终包裹脚本路径，并对含空白/元字符的参数做安全转义。
export function quoteCmdBin(binPath) {
  const text = String(binPath);
  if (/[\r\n\0"]/.test(text)) {
    throw new Error('Windows .cmd/.bat path contains unsupported control or quote characters');
  }
  return `"${text.replace(/%/g, '"^%"')}"`;
}

export function quoteCmdArg(value) {
  const text = String(value);
  if (/[\r\n\0]/.test(text)) {
    throw new Error('Windows .cmd/.bat arguments cannot contain CR, LF, or NUL characters');
  }
  if (text !== '' && !/[\s"&|<>^()%!,;]/.test(text)) {
    return text;
  }
  const escaped = text
    .replace(/(\\*)"/g, '$1$1""')
    .replace(/(\\*)(%)/g, '$1$1"^%"')
    .replace(/(\\+)$/, '$1$1');
  return `"${escaped}"`;
}

export function buildCmdCommandLine(bin, args) {
  const parts = [quoteCmdBin(bin), ...args.map(quoteCmdArg)];
  return `"${parts.join(' ')}"`;
}

function spawnCollate(bin, args) {
  const options = {
    stdio: 'inherit',
    windowsHide: true,
    env: { ...process.env, COLLATE_FORCE_CLI: '1' },
  };
  if (isWindows && /\.(cmd|bat)$/i.test(bin)) {
    const comspec = process.env.ComSpec || 'cmd.exe';
    const commandLine = buildCmdCommandLine(bin, args);
    return spawn(comspec, ['/d', '/v:off', '/s', '/c', commandLine], {
      ...options,
      windowsVerbatimArguments: true,
    });
  }
  return spawn(bin, args, options);
}

function isDirectRun() {
  if (!process.argv[1]) return false;
  const selfPath = fileURLToPath(import.meta.url);
  try {
    const realSelf = realpathSync(selfPath);
    const realEntry = realpathSync(process.argv[1]);
    return isWindows ? realSelf.toLowerCase() === realEntry.toLowerCase() : realSelf === realEntry;
  } catch {
    const resolvedSelf = path.resolve(selfPath);
    const resolvedEntry = path.resolve(process.argv[1]);
    return isWindows
      ? resolvedSelf.toLowerCase() === resolvedEntry.toLowerCase()
      : resolvedSelf === resolvedEntry;
  }
}

if (isDirectRun()) {
  const args = process.argv.slice(2);
  const bin = resolveCollateBin();
  if (!bin) {
    failMissing(args);
  }

  let child;
  try {
    child = spawnCollate(bin, args);
  } catch (err) {
    process.stderr.write(`[collate] ${err instanceof Error ? err.message : String(err)}\n`);
    process.exit(1);
  }

  for (const sig of ['SIGINT', 'SIGTERM']) {
    process.on(sig, () => {
      try {
        child.kill(sig);
      } catch {
        // Child already exited.
      }
    });
  }

  child.on('error', () => {
    failMissing(args);
  });

  child.on('exit', (code, signal) => {
    if (signal) {
      process.kill(process.pid, signal);
    } else {
      process.exit(code ?? 1);
    }
  });
}
