// Draws the macOS menu-bar icon: the app's "Q" with its check mark in solid black on a transparent
// background. macOS treats it as a "template" image and tints it for light and dark menu bars.
// Same geometry as scripts/make-icon.ps1 (1024 px design space), no dependencies.
//
//   node scripts/make-tray-icon.mjs        # writes src-tauri/icons/tray-template.png (44x44, i.e. 22 pt @2x)
import { deflateSync } from 'node:zlib';
import { writeFileSync } from 'node:fs';

const SIZE = 44, SS = 8; // output size and supersampling per axis
const BOX = { cx: 505, cy: 497, side: 700 }; // the part of the design that is drawn
const scale = (SIZE - 4) / BOX.side; // 2 px margin

const dist = (px, py, ax, ay, bx, by, clampStart = true) => {
  const dx = bx - ax, dy = by - ay;
  let t = ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy);
  t = Math.min(1, clampStart ? Math.max(0, t) : t);
  return Math.hypot(px - (ax + t * dx), py - (ay + t * dy));
};

function inside(x, y) {
  // ring
  if (Math.abs(Math.hypot(x - 500, y - 490) - 270) <= 56) return true;
  // tail: only the part outside the ring, so the hole stays clear at menu-bar size
  if (Math.hypot(x - 500, y - 490) >= 250 && dist(x, y, 600, 590, 790, 780) <= 56) return true;
  // check mark, kept clear of the ring
  return dist(x, y, 402, 492, 466, 556) <= 38 || dist(x, y, 466, 556, 588, 412) <= 38;
}

const raw = Buffer.alloc(SIZE * (SIZE * 4 + 1));
for (let py = 0; py < SIZE; py++) {
  raw[py * (SIZE * 4 + 1)] = 0; // PNG filter: none
  for (let px = 0; px < SIZE; px++) {
    let hits = 0;
    for (let sy = 0; sy < SS; sy++) for (let sx = 0; sx < SS; sx++) {
      const x = BOX.cx + ((px + (sx + 0.5) / SS) - SIZE / 2) / scale;
      const y = BOX.cy + ((py + (sy + 0.5) / SS) - SIZE / 2) / scale;
      if (inside(x, y)) hits++;
    }
    const o = py * (SIZE * 4 + 1) + 1 + px * 4;
    raw[o + 3] = Math.round((hits / (SS * SS)) * 255); // black, alpha = coverage
  }
}

const crcTable = Array.from({ length: 256 }, (_, n) => { let c = n; for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1; return c >>> 0; });
const crc = buf => { let c = 0xffffffff; for (const b of buf) c = crcTable[(c ^ b) & 255] ^ (c >>> 8); return (c ^ 0xffffffff) >>> 0; };
const chunk = (type, data) => {
  const body = Buffer.concat([Buffer.from(type), data]);
  const out = Buffer.alloc(body.length + 8);
  out.writeUInt32BE(data.length, 0); body.copy(out, 4); out.writeUInt32BE(crc(body), body.length + 4);
  return out;
};
const ihdr = Buffer.alloc(13);
ihdr.writeUInt32BE(SIZE, 0); ihdr.writeUInt32BE(SIZE, 4); ihdr[8] = 8; ihdr[9] = 6; // 8-bit RGBA
writeFileSync('src-tauri/icons/tray-template.png', Buffer.concat([
  Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk('IHDR', ihdr), chunk('IDAT', deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
]));
console.log('wrote src-tauri/icons/tray-template.png');
