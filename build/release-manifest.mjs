// Writes release/latest-mac.yml: the version, and the SHA-512 and size of each zip. The installed app reads
// it from the latest GitHub release (app/main/updater.mjs) and checks what it downloads against it.
import { createHash } from 'node:crypto';
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

export function releaseManifest(dir, version, date = new Date()) {
  const files = readdirSync(dir).filter(name => name.endsWith('.zip')).sort().map(name => {
    const data = readFileSync(join(dir, name));
    return `  - url: ${name}\n    sha512: ${createHash('sha512').update(data).digest('base64')}\n    size: ${data.length}`;
  });
  if (!files.length) throw new Error(`No zip in ${dir}: package the app first (npm run dist).`);
  return `version: ${version}\nfiles:\n${files.join('\n')}\nreleaseDate: ${date.toISOString()}\n`;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const root = resolve(fileURLToPath(import.meta.url), '../..');
  const { version } = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
  const manifest = releaseManifest(join(root, 'release'), version);
  writeFileSync(join(root, 'release/latest-mac.yml'), manifest);
  process.stdout.write(manifest);
}
