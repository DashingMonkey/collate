import { createHash } from 'node:crypto';
import { readFile, readdir, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const pkg = JSON.parse(await readFile(path.join(root, 'package.json'), 'utf8'));
const releaseDir = path.join(root, 'release');
const files = await readdir(releaseDir);
const artifacts = [];
for (const name of files.filter((n) => /\.(?:dmg|exe|zip|msi)$/i.test(n))) {
  const data = await readFile(path.join(releaseDir, name));
  artifacts.push({ name, bytes: data.length, sha256: createHash('sha256').update(data).digest('hex') });
}
await writeFile(
  path.join(releaseDir, 'manifest.json'),
  JSON.stringify(
    {
      version: pkg.version,
      runtime: 'tauri-v2',
      platform: process.platform,
      architecture: process.arch,
      node: process.version,
      rust: execFileSync('rustc', ['--version'], { encoding: 'utf8', cwd: root }).trim(),
      artifacts,
      runtimeDependencies: pkg.dependencies,
      generatedAt: new Date().toISOString(),
      signing: 'Development package; release signing and notarization are not configured',
    },
    null,
    2,
  ) + '\n',
);
