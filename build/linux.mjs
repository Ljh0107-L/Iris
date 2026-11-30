// Builds irisd for Linux hosts into target/remote, which the app ships so it
// can install it over SSH. Needs the cross tools in target/tools:
//
//   rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
//   python3 -m pip install --target target/tools/zig ziglang
//   cargo install cargo-zigbuild --locked --root target/tools
//
// Without them the app is built all the same and can only set up macOS hosts.
import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, rmSync } from 'node:fs';
import { delimiter, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(fileURLToPath(import.meta.url), '../..');
const out = join(root, 'target/remote');
const zig = join(root, 'target/tools/zig/ziglang');
const tools = join(root, 'target/tools/bin');

rmSync(out, { recursive: true, force: true });
mkdirSync(out, { recursive: true });
if (!existsSync(join(zig, 'zig')) || !existsSync(join(tools, 'cargo-zigbuild'))) {
  console.warn('Linux builds of irisd are left out: the cross tools are not in target/tools (see build/linux.mjs).');
  process.exit(0);
}
const env = { ...process.env, PATH: [tools, zig, process.env.PATH].join(delimiter) };
for (const [target, name] of [['x86_64-unknown-linux-musl', 'irisd-linux-x86_64'], ['aarch64-unknown-linux-musl', 'irisd-linux-aarch64']]) {
  execFileSync('cargo', ['zigbuild', '--release', '--bin', 'irisd', '--target', target], { cwd: root, env, stdio: 'inherit' });
  copyFileSync(join(root, 'target', target, 'release/irisd'), join(out, name));
}
