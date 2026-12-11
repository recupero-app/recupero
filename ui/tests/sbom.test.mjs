import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fontComponents, lockPackages, mergeSboms, vendoredComponents } from '../scripts/sbom.mjs';

const lock = {
  lockfileVersion: 3,
  packages: {
    '': { name: 'site', dependencies: { 'markdown-pages': 'github:o/markdown-pages.js#v2.1.1' } },
    'node_modules/markdown-pages': {
      version: '2.1.1',
      resolved: 'git+ssh://git@github.com/o/markdown-pages.js.git#ae14fee4b84eea9e735e3282e46251ce56041ca0',
      license: 'MIT',
      dependencies: { '@s/lib': '^1.0.0' },
    },
    'node_modules/@s/lib': {
      version: '1.2.3',
      resolved: 'https://registry.npmjs.org/@s/lib/-/lib-1.2.3.tgz',
      integrity: 'sha512-AAEC',
      license: 'MIT OR Apache-2.0',
    },
    'node_modules/tool': { version: '9.0.0', resolved: 'https://registry.npmjs.org/tool/-/tool-9.0.0.tgz', dev: true },
  },
};

test('lockfile packages are pinned to a commit or version', () => {
  const { components, dependencies, direct } = lockPackages(lock);
  assert.deepEqual(components.map((c) => c.purl), [
    'pkg:github/o/markdown-pages.js@ae14fee4b84eea9e735e3282e46251ce56041ca0',
    'pkg:npm/%40s/lib@1.2.3',
  ]);
  assert.equal(components[0].version, '2.1.1');
  assert.deepEqual(components[0].licenses, [{ license: { id: 'MIT' } }]);
  assert.deepEqual(components[1].hashes, [{ alg: 'SHA-512', content: '000102' }]);
  assert.deepEqual(components[1].licenses, [{ expression: 'MIT OR Apache-2.0' }]);
  assert.equal(components[1].group, '@s');
  assert.deepEqual(direct, [components[0]['bom-ref']]);
  assert.deepEqual(dependencies[0].dependsOn, [components[1]['bom-ref']]);
});

test('unknown package sources are refused', () => {
  assert.throws(
    () => lockPackages({ packages: { 'node_modules/x': { version: '1.0.0', resolved: 'file:../x' } } }),
    /unsupported source/,
  );
});

test('vendored libraries take the version of versions.json', () => {
  const versions = { showdown: '2.1.0', '@picocss/pico': '2.1.1', '@highlightjs/cdn-assets': '11.12.0' };
  const components = vendoredComponents(versions, ['pico', 'showdown']);
  assert.deepEqual(components.map((c) => c.purl), ['pkg:npm/%40picocss/pico@2.1.1', 'pkg:npm/showdown@2.1.0']);
  assert.throws(() => vendoredComponents(versions, ['unknown']), /no version/);
});

test('the front end becomes a dependency of the crate', () => {
  const crate = {
    bomFormat: 'CycloneDX',
    metadata: { component: { 'bom-ref': 'ui' } },
    components: [{ 'bom-ref': 'serde' }],
    dependencies: [{ ref: 'ui', dependsOn: ['serde'] }, { ref: 'serde', dependsOn: [] }],
  };
  const site = {
    metadata: { component: { 'bom-ref': 'site' } },
    components: [{ 'bom-ref': 'mp' }],
    dependencies: [{ ref: 'site', dependsOn: ['mp'] }, { ref: 'mp', dependsOn: [] }],
  };
  const merged = mergeSboms(crate, site);
  assert.deepEqual(merged.components.map((c) => c['bom-ref']), ['serde', 'mp']);
  assert.deepEqual(merged.dependencies, [
    { ref: 'ui', dependsOn: ['serde', 'mp'] },
    { ref: 'serde', dependsOn: [] },
    { ref: 'mp', dependsOn: [] },
  ]);
  assert.throws(() => mergeSboms(crate, { ...site, components: [{ 'bom-ref': 'serde' }] }), /duplicate/);
});

test('fonts become one component per package', () => {
  const components = fontComponents(['ibm-plex-mono-latin-400-normal.woff2', 'inter-latin-wght-normal.woff2']);
  assert.deepEqual(components.map((c) => c.purl), [
    'pkg:npm/%40fontsource/ibm-plex-mono@5.3.0',
    'pkg:npm/%40fontsource-variable/inter@5.3.0',
  ]);
  assert.deepEqual(components[0].licenses, [{ license: { id: 'OFL-1.1' } }]);
  assert.throws(() => fontComponents(['other.woff2']), /font unknown/);
});
