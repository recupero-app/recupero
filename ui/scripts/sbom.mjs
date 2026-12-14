#!/usr/bin/env node
// CycloneDX SBOM of the front end of the configuration UI image.
//
//   node scripts/sbom.mjs site <site directory>
//     Prints the SBOM of the front end: every package that `npm ci`
//     installed from package-lock.json (markdown-pages.js, pinned to a git
//     commit), and the libraries markdown-pages.js vendors, for those the
//     site ships in assets/vendor/ (versions from its versions.json), and
//     the fonts in assets/fonts/.
//     Run in ui/ after `npm ci` and scripts/assemble.sh.
//
//   node scripts/sbom.mjs merge <crate SBOM> <front-end SBOM>
//     Prints the SBOM of the whole image: the SBOM of the recupero-web crate
//     (cargo-cyclonedx) with the front end added as dependencies of it.

import { randomUUID } from 'node:crypto';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join, resolve as resolvePath } from 'node:path';
import { pathToFileURL } from 'node:url';

const SPEC_VERSION = '1.5';

// Licences of the libraries vendored in markdown-pages.js, which carry no
// package.json in the site. A library the site starts to ship needs an
// entry here.
const VENDORED_LICENSES = {
  'showdown': 'MIT',
  'dompurify': 'MPL-2.0 OR Apache-2.0',
  '@schreibtischhelden/showdown-forms': 'MIT',
  '@schreibtischhelden/markdown-pages-editor': 'MIT',
  '@highlightjs/cdn-assets': 'BSD-3-Clause',
  '@picocss/pico': 'MIT',
};

// The font files in site/assets/fonts/, copied unchanged from these
// Fontsource packages (the same files as the Recupero website). A font the
// site starts to ship needs an entry here.
const BUNDLED_FONTS = {
  'inter-latin-wght-normal.woff2': { name: '@fontsource-variable/inter', version: '5.3.0', license: 'OFL-1.1' },
  'ibm-plex-mono-latin-400-normal.woff2': { name: '@fontsource/ibm-plex-mono', version: '5.3.0', license: 'OFL-1.1' },
};

const readJson = (path) => JSON.parse(readFileSync(path, 'utf8'));

function licenses(expression) {
  if (!expression) return undefined;
  return /\s(OR|AND|WITH)\s/.test(expression)
    ? [{ expression }]
    : [{ license: { id: expression } }];
}

function npmPurl(name, version) {
  const encoded = name.startsWith('@') ? `%40${name.slice(1)}` : name;
  return `pkg:npm/${encoded}@${encodeURIComponent(version)}`;
}

function splitScope(name) {
  const slash = name.indexOf('/');
  return name.startsWith('@') && slash > 0
    ? { group: name.slice(0, slash), name: name.slice(slash + 1) }
    : { name };
}

// npm's integrity (`sha512-<base64>`) as CycloneDX hashes.
function hashes(integrity) {
  if (!integrity) return undefined;
  const algs = { sha1: 'SHA-1', sha256: 'SHA-256', sha384: 'SHA-384', sha512: 'SHA-512' };
  const list = integrity.split(/\s+/).flatMap((entry) => {
    const [alg, digest] = entry.split('-', 2);
    return algs[alg] && digest
      ? [{ alg: algs[alg], content: Buffer.from(digest, 'base64').toString('hex') }]
      : [];
  });
  return list.length ? list : undefined;
}

// A package of package-lock.json as a component, pinned to the exact
// version (registry) or commit (GitHub).
export function lockComponent(name, entry) {
  const resolved = entry.resolved ?? '';
  const git = resolved.match(
    /^git\+(?:ssh:\/\/git@|https:\/\/)github\.com[/:]([^/]+)\/([^#]+?)(?:\.git)?#([0-9a-f]{40})$/,
  );
  let purl;
  let externalReferences;
  if (git) {
    const [, owner, repo, commit] = git;
    purl = `pkg:github/${owner}/${repo}@${commit}`;
    externalReferences = [
      { type: 'vcs', url: `https://github.com/${owner}/${repo}.git#${commit}` },
    ];
  } else if (/^https:\/\//.test(resolved) && entry.version) {
    purl = npmPurl(name, entry.version);
    externalReferences = [{ type: 'distribution', url: resolved }];
  } else {
    throw new Error(`${name}: unsupported source ${JSON.stringify(resolved)}`);
  }
  return {
    type: 'library',
    'bom-ref': purl,
    ...splitScope(name),
    version: entry.version,
    scope: 'required',
    hashes: hashes(entry.integrity),
    licenses: licenses(entry.license),
    purl,
    externalReferences,
  };
}

// The installed packages of a lockfile (v2/v3): components and their
// dependencies, development packages left out.
export function lockPackages(lock) {
  const packages = lock.packages ?? {};
  const paths = Object.keys(packages).filter(
    (path) => path.startsWith('node_modules/') && !packages[path].dev,
  );
  const refs = new Map();
  const components = paths.map((path) => {
    const name = path.slice(path.lastIndexOf('node_modules/') + 'node_modules/'.length);
    const component = lockComponent(name, packages[path]);
    refs.set(path, component['bom-ref']);
    return component;
  });
  // Node's resolution: the closest node_modules up from the dependent.
  const resolve = (from, dep) => {
    for (let base = from; ; ) {
      const candidate = `${base ? `${base}/` : ''}node_modules/${dep}`;
      if (refs.has(candidate)) return refs.get(candidate);
      if (!base) return undefined;
      const cut = base.lastIndexOf('/node_modules/');
      base = cut < 0 ? '' : base.slice(0, cut);
    }
  };
  const dependsOn = (path) =>
    Object.keys({
      ...packages[path]?.dependencies,
      ...packages[path]?.optionalDependencies,
    })
      .map((dep) => resolve(path, dep))
      .filter(Boolean);
  const dependencies = paths.map((path) => ({ ref: refs.get(path), dependsOn: dependsOn(path) }));
  return { components, dependencies, direct: dependsOn(''), refs };
}

// The libraries markdown-pages.js vendors that the site ships: one folder
// in assets/vendor/ each, named after the last part of the package name.
export function vendoredComponents(versions, shipped) {
  return shipped.map((folder) => {
    const name = Object.keys(versions).find((pkg) => pkg.split('/').pop() === folder);
    if (!name) throw new Error(`assets/vendor/${folder}: no version in versions.json`);
    if (!(name in VENDORED_LICENSES)) throw new Error(`${name}: licence unknown`);
    const purl = npmPurl(name, versions[name]);
    return {
      type: 'library',
      'bom-ref': purl,
      ...splitScope(name),
      version: versions[name],
      scope: 'required',
      description: 'Vendored in markdown-pages.js',
      licenses: licenses(VENDORED_LICENSES[name]),
      purl,
    };
  });
}

// The fonts the site ships, one component per package.
export function fontComponents(files) {
  const packages = new Map();
  for (const file of files) {
    const font = BUNDLED_FONTS[file];
    if (!font) throw new Error(`assets/fonts/${file}: font unknown`);
    packages.set(font.name, font);
  }
  return [...packages.values()].map((font) => {
    const purl = npmPurl(font.name, font.version);
    return {
      type: 'library',
      'bom-ref': purl,
      ...splitScope(font.name),
      version: font.version,
      scope: 'required',
      description: 'Font files in assets/fonts',
      licenses: licenses(font.license),
      purl,
    };
  });
}

function strip(value) {
  return JSON.parse(JSON.stringify(value));
}

export function siteSbom(uiDir, siteDir) {
  const pkg = readJson(join(uiDir, 'package.json'));
  const lock = readJson(join(uiDir, 'package-lock.json'));
  const { components, dependencies, direct, refs } = lockPackages(lock);

  const renderer = 'node_modules/markdown-pages';
  if (!refs.has(renderer)) throw new Error('markdown-pages missing from package-lock.json');
  const versions = readJson(join(uiDir, renderer, 'assets/vendor/versions.json'));
  const vendorDir = join(siteDir, 'assets/vendor');
  const shipped = existsSync(vendorDir)
    ? readdirSync(vendorDir, { withFileTypes: true })
        .filter((entry) => entry.isDirectory())
        .map((entry) => entry.name)
        .sort()
    : [];
  const vendored = vendoredComponents(versions, shipped);
  const rendererDeps = dependencies.find((dep) => dep.ref === refs.get(renderer));
  rendererDeps.dependsOn.push(...vendored.map((c) => c['bom-ref']));
  const fontDir = join(siteDir, 'assets/fonts');
  const fonts = fontComponents(
    existsSync(fontDir) ? readdirSync(fontDir).filter((name) => name.endsWith('.woff2')).sort() : [],
  );

  const root = pkg.name;
  return strip({
    bomFormat: 'CycloneDX',
    specVersion: SPEC_VERSION,
    serialNumber: `urn:uuid:${randomUUID()}`,
    version: 1,
    metadata: {
      component: {
        type: 'application',
        'bom-ref': root,
        name: root,
        version: pkg.version,
        licenses: licenses(pkg.license),
      },
    },
    components: [...components, ...vendored, ...fonts],
    dependencies: [
      { ref: root, dependsOn: [...direct, ...fonts.map((c) => c['bom-ref'])] },
      ...dependencies,
      ...vendored.map((c) => ({ ref: c['bom-ref'], dependsOn: [] })),
      ...fonts.map((c) => ({ ref: c['bom-ref'], dependsOn: [] })),
    ],
  });
}

// The crate SBOM with the components of the front end, which become
// dependencies of the crate's own component.
export function mergeSboms(crate, site) {
  const root = crate.metadata?.component?.['bom-ref'];
  if (!root) throw new Error('crate SBOM: no metadata.component');
  const siteRoot = site.metadata.component['bom-ref'];
  const known = new Set((crate.components ?? []).map((c) => c['bom-ref']));
  for (const c of site.components) {
    if (known.has(c['bom-ref'])) throw new Error(`duplicate component ${c['bom-ref']}`);
  }
  const direct = site.dependencies.find((dep) => dep.ref === siteRoot)?.dependsOn ?? [];
  const dependencies = (crate.dependencies ?? []).map((dep) =>
    dep.ref === root ? { ...dep, dependsOn: [...(dep.dependsOn ?? []), ...direct] } : dep,
  );
  if (!dependencies.some((dep) => dep.ref === root)) {
    dependencies.push({ ref: root, dependsOn: direct });
  }
  return {
    ...crate,
    serialNumber: `urn:uuid:${randomUUID()}`,
    components: [...(crate.components ?? []), ...site.components],
    dependencies: [...dependencies, ...site.dependencies.filter((dep) => dep.ref !== siteRoot)],
  };
}

function main(argv) {
  const [command, ...args] = argv;
  if (command === 'site' && args.length === 1) {
    return siteSbom(process.cwd(), args[0]);
  }
  if (command === 'merge' && args.length === 2) {
    return mergeSboms(readJson(args[0]), readJson(args[1]));
  }
  throw new Error('usage: sbom.mjs site <site directory> | merge <crate SBOM> <front-end SBOM>');
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolvePath(process.argv[1])).href) {
  try {
    process.stdout.write(`${JSON.stringify(main(process.argv.slice(2)), null, 2)}\n`);
  } catch (error) {
    console.error(`sbom.mjs: ${error.message}`);
    process.exit(1);
  }
}
