// Pictures and files added to a message. Large pictures are scaled down first:
// services refuse big ones, and detail past this size is not used.
import { isWebMode } from './web-bridge.js';

const MAX_SIDE = 2000;
const MAX_BYTES = 3.5 * 1024 * 1024;
const MAX_WEB_FILE_BYTES = 50 * 1024 * 1024;
const TYPES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'];

const asDataUrl = blob => new Promise((resolve, reject) => {
  const reader = new FileReader();
  reader.onload = () => resolve(reader.result);
  reader.onerror = () => reject(reader.error);
  reader.readAsDataURL(blob);
});

async function picture(file) {
  const bitmap = await createImageBitmap(file);
  const scale = Math.min(1, MAX_SIDE / Math.max(bitmap.width, bitmap.height));
  if (scale === 1 && file.size <= MAX_BYTES) return file;
  const canvas = new OffscreenCanvas(Math.max(1, Math.round(bitmap.width * scale)), Math.max(1, Math.round(bitmap.height * scale)));
  canvas.getContext('2d').drawImage(bitmap, 0, 0, canvas.width, canvas.height);
  const png = await canvas.convertToBlob({ type: 'image/png' });
  return png.size <= MAX_BYTES ? png : canvas.convertToBlob({ type: 'image/jpeg', quality: 0.85 });
}

let next = 0;
export async function attachment(file) {
  const key = `a${Date.now()}-${++next}`;
  if (TYPES.includes(file.type)) {
    try {
      const url = await asDataUrl(await picture(file));
      const [, media_type, data] = /^data:([^;]+);base64,(.*)$/.exec(url);
      return { key, kind: 'image', name: file.name || 'image', media_type, data, preview: url };
    } catch {
      if (!isWebMode()) throw new Error(`${file.name || 'This image'} could not be read.`);
    }
  }
  const path = window.iris.pathForFile(file);
  if (path) return { key, kind: 'file', name: file.name, path };
  if (isWebMode()) {
    if (file.size > MAX_WEB_FILE_BYTES) {
      throw new Error(`${file.name || 'This file'} exceeds the 50 MB upload limit.`);
    }
    return { key, kind: 'file', name: file.name || 'file', size: file.size, file };
  }
  throw new Error(`${file.name || 'This item'} cannot be attached: add it from a file on disk.`);
}
