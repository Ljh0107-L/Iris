// Where updates come from, and the small file that describes the latest one: latest-mac.yml in the newest
// GitHub release, written by build/release-manifest.mjs. Only that file's own shape is read, so it needs
// no YAML library (the app ships without node_modules).

/** The repository releases are published in. Change it here, and only here. */
export const REPOSITORY = 'Ljh0107-L/Iris';
export const RELEASES = `https://github.com/${REPOSITORY}/releases`;
// A release asset needs no token and does not use the REST API's shared hourly allowance.
export const MANIFEST_URL = `${RELEASES}/latest/download/latest-mac.yml`;
export const MAX_MANIFEST_BYTES = 64 * 1024;
const MAX_UPDATE_BYTES = 2 * 1024 * 1024 * 1024;
const VERSION = /^(0|[1-9]\d{0,5})\.(0|[1-9]\d{0,5})\.(0|[1-9]\d{0,5})$/;

/** The name the zip of `version` for `arch` must have. */
export const zipName = (version, arch) => `Iris-${version}-${arch}-mac.zip`;

/** Whether version `a` comes after `b`. */
export function newer(a, b) {
  const pa = String(a).replace(/^v/, '').split('.').map(Number), pb = String(b).replace(/^v/, '').split('.').map(Number);
  for (let i = 0; i < 3; i++) if ((pa[i] || 0) !== (pb[i] || 0)) return (pa[i] || 0) > (pb[i] || 0);
  return false;
}

/** The version and the zip for this Mac, or an error saying what is wrong with the file. */
export function parseManifest(text, arch = process.arch) {
  if (Buffer.byteLength(text, 'utf8') > MAX_MANIFEST_BYTES) throw new Error('The update manifest is too large');
  const version = /^version: (\S+)$/m.exec(text)?.[1];
  if (!version || !VERSION.test(version)) throw new Error('The update manifest has no valid version');
  // Each file is `- url:` followed by its `sha512:` and `size:`.
  const files = text.split(/^ {2}- /m).slice(1).map(block => ({
    url: /^url: (\S+)$/m.exec(block)?.[1],
    sha512: /^ {4}sha512: (\S+)$/m.exec(block)?.[1],
    size: Number(/^ {4}size: (\d+)$/m.exec(block)?.[1]),
  }));
  if (arch !== 'arm64') throw new Error(`There is no update for ${arch} Macs`);
  const name = zipName(version, arch);
  // Only the exact name expected, never another address or path.
  const found = files.filter(file => file.url === name);
  if (found.length !== 1) throw new Error(`The update manifest must list ${name} once`);
  const { sha512, size } = found[0];
  if (!/^[A-Za-z0-9+/]{86}==$/.test(sha512 ?? '')) throw new Error('The update manifest has an invalid checksum');
  if (!Number.isSafeInteger(size) || size <= 0 || size > MAX_UPDATE_BYTES) throw new Error('The update manifest has an invalid size');
  // The version is pinned: /latest may move on while the zip downloads.
  return { version, name, sha512, size, url: `${RELEASES}/download/v${version}/${name}` };
}
