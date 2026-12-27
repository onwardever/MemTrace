import { readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { extname, join } from 'node:path';
import { gzipSync } from 'node:zlib';

const dist = new URL('../dist/', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1');
const compressible = new Set(['.js', '.mjs', '.css', '.html', '.svg', '.json']);

function walk(dir, out = []) {
  for (const entry of readdirSync(dir)) {
    const p = join(dir, entry);
    if (statSync(p).isDirectory()) walk(p, out);
    else out.push(p);
  }
  return out;
}

const files = walk(dist);
let rawJsTotal = 0;
let gzJsTotal = 0;
let rawTotal = 0;

for (const file of files) {
  const ext = extname(file).toLowerCase();
  const raw = readFileSync(file);
  rawTotal += raw.length;
  if (!compressible.has(ext)) continue;
  const gz = gzipSync(raw, { level: 9 });
  writeFileSync(`${file}.gz`, gz);
  if (ext === '.js') {
    rawJsTotal += raw.length;
    gzJsTotal += gz.length;
  }
  if (file.endsWith('.html') || ext === '.css' || ext === '.js') {
    const name = file.replace(dist, 'dist/');
    console.log(`  ${name}: raw ${(raw.length / 1024).toFixed(1)} KiB, gzip ${(gz.length / 1024).toFixed(1)} KiB`);
  }
}

const budgetBytes = 350 * 1024;
console.log(`Total JS: raw ${(rawJsTotal / 1024).toFixed(1)} KiB, gzip ${(gzJsTotal / 1024).toFixed(1)} KiB (budget <= 350 KiB)`);
console.log(`Total dist size: ${(rawTotal / 1024 / 1024).toFixed(2)} MiB`);
if (gzJsTotal > budgetBytes) {
  console.error('BUNDLE BUDGET EXCEEDED: main JS gzip exceeds 350 KiB budget');
  process.exit(1);
}
if (rawTotal > 5 * 1024 * 1024) {
  console.error('DIST SIZE BUDGET EXCEEDED: dist exceeds 5 MiB');
  process.exit(1);
}
