// Checks the compressed copies assemble.sh writes into the site.
//
//   npm test   (in ui/; needs Node.js only)
import assert from 'node:assert';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { brotliDecompressSync, gunzipSync } from 'node:zlib';
import { precompress } from '../scripts/precompress.mjs';

test('text files get a gzip and a brotli copy, images and fonts get none', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'site-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  mkdirSync(join(dir, 'assets'));
  const script = 'const answer = 42;\n'.repeat(50);
  writeFileSync(join(dir, 'assets', 'app.js'), script);
  writeFileSync(join(dir, 'icon.png'), 'not really an image');
  writeFileSync(join(dir, 'font.woff2'), 'not really a font');

  precompress(dir);

  const copy = (name) => readFileSync(join(dir, 'assets', name));
  assert.strictEqual(gunzipSync(copy('app.js.gz')).toString(), script);
  assert.strictEqual(brotliDecompressSync(copy('app.js.br')).toString(), script);
  for (const name of ['icon.png.gz', 'icon.png.br', 'font.woff2.gz', 'font.woff2.br']) {
    assert.ok(!existsSync(join(dir, name)), name);
  }
});
