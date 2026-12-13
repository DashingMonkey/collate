import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { chmod, mkdir, readFile, readdir, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const pkg = JSON.parse(await readFile(path.join(root, 'package.json'), 'utf8'));

const PLUGIN_MANIFESTS = [
  'integrations/claude-code-plugin/.claude-plugin/plugin.json',
  'integrations/cursor-plugin/.cursor-plugin/plugin.json',
];

const UNIVERSAL_SKILL_PATH = 'skills/collate-review/SKILL.md';
const PLUGIN_SKILL_TARGETS = [
  { path: 'integrations/claude-code-plugin/skills/review/SKILL.md', name: 'review' },
  { path: 'integrations/cursor-plugin/skills/review/SKILL.md', name: 'review' },
];

const PLUGIN_SHIM_SOURCE = 'scripts/run-collate.mjs';
const PLUGIN_SHIM_TARGETS = [
  'integrations/claude-code-plugin/bin/run-collate.mjs',
  'integrations/cursor-plugin/bin/run-collate.mjs',
];

export function renderPluginSkill(universalSkill, skillName) {
  const normalized = universalSkill.replace(/\r\n/g, '\n');
  const match = normalized.match(/^---\n([\s\S]*?)\n---\n([\s\S]*)$/);
  if (!match) {
    throw new Error(`Invalid YAML frontmatter in ${UNIVERSAL_SKILL_PATH}`);
  }
  const frontmatter = match[1].replace(/^name:\s*.+$/m, `name: ${skillName}`);
  return `---\n${frontmatter}\n---\n${match[2]}`;
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isMain) {
  const syncedPlugins = [];
  for (const rel of PLUGIN_MANIFESTS) {
    const full = path.join(root, rel);
    if (!existsSync(full)) continue;
    const parsed = JSON.parse(await readFile(full, 'utf8'));
    if (parsed.version !== pkg.version) {
      parsed.version = pkg.version;
      await writeFile(full, JSON.stringify(parsed, null, 2) + '\n');
    }
    syncedPlugins.push({ path: rel, version: parsed.version });
  }

  const universalSkill = await readFile(path.join(root, UNIVERSAL_SKILL_PATH), 'utf8');
  for (const target of PLUGIN_SKILL_TARGETS) {
    const full = path.join(root, target.path);
    const rendered = renderPluginSkill(universalSkill, target.name);
    const existing = existsSync(full) ? (await readFile(full, 'utf8')).replace(/\r\n/g, '\n') : null;
    if (existing !== rendered) {
      await mkdir(path.dirname(full), { recursive: true });
      await writeFile(full, rendered);
    }
  }

  const shimSource = (await readFile(path.join(root, PLUGIN_SHIM_SOURCE), 'utf8')).replace(/\r\n/g, '\n');
  for (const rel of PLUGIN_SHIM_TARGETS) {
    const full = path.join(root, rel);
    const existing = existsSync(full) ? (await readFile(full, 'utf8')).replace(/\r\n/g, '\n') : null;
    if (existing !== shimSource) {
      await mkdir(path.dirname(full), { recursive: true });
      await writeFile(full, shimSource);
    }
    if (process.platform !== 'win32') {
      await chmod(full, 0o755);
    }
  }

  if (process.argv.includes('--sync-plugins-only')) {
    process.exit(0);
  }

  const releaseDir = path.join(root, 'release');
  const files = await readdir(releaseDir);
  const artifacts = [];
  for (const name of files.filter((n) => /\.(?:dmg|exe|zip|msi)$/i.test(n))) {
    const data = await readFile(path.join(releaseDir, name));
    artifacts.push({ name, bytes: data.length, sha256: createHash('sha256').update(data).digest('hex') });
  }
  const winCliPath = path.join(releaseDir, 'cli', 'collate.exe');
  if (existsSync(winCliPath)) {
    const data = await readFile(winCliPath);
    artifacts.push({
      name: 'cli/collate.exe',
      bytes: data.length,
      sha256: createHash('sha256').update(data).digest('hex'),
    });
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
        plugins: syncedPlugins,
        artifacts,
        runtimeDependencies: pkg.dependencies,
        generatedAt: new Date().toISOString(),
        signing: 'Development package; release signing and notarization are not configured',
      },
      null,
      2,
    ) + '\n',
  );
}
