// Makes the app's icons from the two drawings: `npm run icons` (#393).
// src/logo.svg is the logo. icons/logo-small.svg is a simpler one for 16 and 24 pixels,
// where the logo's thin lines blur.
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const ICONS = "src-tauri/icons";
const SMALL = [16, 24];

const out = mkdtempSync(join(tmpdir(), "icons-"));
const small = join(out, "small");
const tauri = (...args) =>
  execFileSync(process.execPath, ["node_modules/@tauri-apps/cli/tauri.js", "icon", ...args]);
tauri("src/logo.svg", "-o", out);
tauri(`${ICONS}/logo-small.svg`, "-p", SMALL.join(), "-o", small);

// The mobile icons it also makes are not used.
for (const f of readdirSync(out)) if (/\.(png|icns)$/.test(f)) copyFileSync(join(out, f), join(ICONS, f));

// An .ico is a header, a 16-byte entry per image, then the images. Swap the small ones.
const ico = readFileSync(join(out, "icon.ico"));
const n = ico.readUInt16LE(4);
let offset = 6 + 16 * n;
const head = Buffer.from(ico.subarray(0, offset));
const images = [];
for (let e = 6; e < head.length; e += 16) {
  const [size, length, at] = [head[e], ico.readUInt32LE(e + 8), ico.readUInt32LE(e + 12)];
  const image = SMALL.includes(size)
    ? readFileSync(join(small, `${size}x${size}.png`))
    : ico.subarray(at, at + length);
  head.writeUInt32LE(image.length, e + 8);
  head.writeUInt32LE(offset, e + 12);
  offset += image.length;
  images.push(image);
}
writeFileSync(join(ICONS, "icon.ico"), Buffer.concat([head, ...images]));
rmSync(out, { recursive: true });
