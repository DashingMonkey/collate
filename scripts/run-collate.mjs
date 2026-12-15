#!/usr/bin/env node
// Collate cross-platform launcher shim for Claude Code / Cursor plugins.
// Runs natively on macOS, Linux, and Windows (no POSIX sh required) and probes
// PATH plus standard desktop-bundled install locations so minimal-PATH GUI hosts
// still resolve the `collate` binary without ever colliding with desktop `Collate`.

import { spawn } from 'node:child_process';
import { accessSync, constants, mkdirSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const isWindows = process.platform === 'win32';

function isExactCasedExecutable(candidate, expectedLowerName) {
  try {
    const st = statSync(candidate);
    if (!st.isFile()) return false;
    if (!isWindows) {
      accessSync(candidate, constants.X_OK);
    }
    // Reject case-insensitive hits against desktop `Collate` / `Collate.exe` on APFS/NTFS.
    const dir = path.dirname(candidate);
    const entries = readdirSync(dir);
    if (entries.includes(expectedLowerName)) {
      return true;
    }
    return false;
  } catch {
    return false;
  }
}

function resolveCollateBin() {
  const pathEnv = process.env.PATH || '';
  const names = isWindows ? ['collate.exe', 'collate.cmd'] : ['collate'];
  for (const dir of pathEnv.split(path.delimiter)) {
    if (!dir) continue;
    for (const name of names) {
      const candidate = path.join(dir, name);
      if (isExactCasedExecutable(candidate, name)) {
        return candidate;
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
    const expectedName = path.basename(candidate).toLowerCase();
    if (isExactCasedExecutable(candidate, expectedName)) {
      return candidate;
    }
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

const args = process.argv.slice(2);
const bin = resolveCollateBin();
if (!bin) {
  failMissing(args);
}

// Node 18.20+/20.12+/22+ 直接 spawn .cmd/.bat 会抛 EINVAL（CVE-2024-27980 防护），
// Windows 下这类包装脚本必须经 cmd.exe 转发；仅对含空白或 cmd 元字符的参数加引号。
function quoteCmdArg(value) {
  const text = String(value);
  if (text !== '' && !/[\s"&|<>^()%!]/.test(text)) {
    return text;
  }
  return `"${text.replace(/"/g, '^"')}"`;
}

function spawnCollate(bin, args) {
  const options = { stdio: 'inherit', windowsHide: true };
  if (isWindows && /\.(cmd|bat)$/i.test(bin)) {
    const comspec = process.env.ComSpec || 'cmd.exe';
    const line = [bin, ...args].map(quoteCmdArg).join(' ');
    return spawn(comspec, ['/d', '/s', '/c', `"${line}"`], {
      ...options,
      windowsVerbatimArguments: true,
    });
  }
  return spawn(bin, args, options);
}

const child = spawnCollate(bin, args);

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
