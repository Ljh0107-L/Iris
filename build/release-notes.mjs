// Prints the CHANGELOG.md section of one version, for the GitHub release. A version without one is an error:
// a release is not published without its notes.
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

export function releaseNotes(changelog, version) {
  const sections = changelog.split(/^## /m).slice(1);
  const section = sections.find(text => text.split('\n')[0].trim() === version);
  if (!section) throw new Error(`CHANGELOG.md has no section for ${version}`);
  return `${section.split('\n').slice(1).join('\n').trim()}\n`;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const root = resolve(fileURLToPath(import.meta.url), '../..');
  process.stdout.write(releaseNotes(readFileSync(join(root, 'CHANGELOG.md'), 'utf8'), process.argv[2]));
}
