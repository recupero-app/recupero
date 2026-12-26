#!/usr/bin/env node
// Writes a gzip (.gz) and a brotli (.br) copy next to every text file of the
// assembled site, at the highest level, for recupero-web to serve to clients
// that accept them. Images and fonts are compressed already and get none.
// assemble.sh runs it; it needs Node only.
//
//   node scripts/precompress.mjs <site directory>

import { readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { extname, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { brotliCompressSync, constants, gzipSync } from 'node:zlib';

const TEXT = new Set(['.css', '.html', '.js', '.json', '.md', '.mjs', '.svg', '.txt', '.webmanifest']);

export function precompress(dir) {
  for (const entry of readdirSync(dir, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile() || !TEXT.has(extname(entry.name))) continue;
    const path = join(entry.parentPath, entry.name);
    const bytes = readFileSync(path);
    writeFileSync(`${path}.gz`, gzipSync(bytes, { level: constants.Z_BEST_COMPRESSION }));
    writeFileSync(`${path}.br`, brotliCompressSync(bytes, {
      params: {
        [constants.BROTLI_PARAM_QUALITY]: constants.BROTLI_MAX_QUALITY,
        [constants.BROTLI_PARAM_SIZE_HINT]: bytes.length,
      },
    }));
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  const [dir, ...rest] = process.argv.slice(2);
  if (!dir || rest.length) {
    console.error('usage: precompress.mjs <site directory>');
    process.exit(1);
  }
  precompress(dir);
}
