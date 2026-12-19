// Same pinned upstream binary for development, CI and the packaged Apple Silicon app.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const version = '16.0.0';
const name = `ripgrep-${version}-aarch64-apple-darwin`;
const digest = '5a145656d5067144001bfce6648767fd3254599aa736f1ffdb7fb907760b8ca1';
const dir = fileURLToPath(new URL('../target/rg-dist/', import.meta.url));
const archive = join(dir, `${name}.tar.gz`);
const bin = join(dir, 'bin');
mkdirSync(bin, { recursive: true });

let data = existsSync(archive) ? readFileSync(archive) : null;
if (!data) {
  const url = `https://github.com/BurntSushi/ripgrep/releases/download/${version}/${name}.tar.gz`;
  data = execFileSync('curl', ['-fsSL', '--retry', '3', '--max-time', '90', url], { maxBuffer: 16 << 20 });
}
if (createHash('sha256').update(data).digest('hex') !== digest) {
  throw new Error(`Unexpected ripgrep archive checksum. Remove ${archive} and retry.`);
}
if (!existsSync(archive)) writeFileSync(archive, data);
execFileSync('tar', ['-xzf', '-', '-C', bin, '--strip-components=1',
  ...['rg', 'COPYING', 'LICENSE-MIT', 'UNLICENSE'].map(file => `${name}/${file}`)], { input: data });
execFileSync(join(bin, 'rg'), ['--version'], { stdio: 'inherit' });
