#!/usr/bin/env node
'use strict';

// Generate one TypeScript module per JSON schema under schemas/.
//
// Each generated module is self-contained: shared $defs (PrintOptions, Dither,
// Dpi, Margins, ...) are emitted in every schema module that references them, so
// the modules can be imported independently without one owning another's types.
// The schema contract requires the duplicated $defs to stay identical; this
// script fails closed if they drift. The output is committed so consumers do not
// need this dev dependency; npm run build:types regenerates it.

const fs = require('node:fs');
const path = require('node:path');
const { compile } = require('json-schema-to-typescript');

const nodeRoot = path.resolve(__dirname, '..');
const repoRoot = path.resolve(nodeRoot, '..', '..');
const schemaDir = path.join(repoRoot, 'schemas');
const outputDir = path.join(nodeRoot, 'generated');

const SCHEMAS = [
  ['device-profile.schema.json', 'device-profile', 'DeviceProfile'],
  ['label-document.schema.json', 'label-document', 'LabelDocument'],
  ['media-profile.schema.json', 'media-profile', 'MediaProfile'],
];

function banner(file) {
  return [
    '/* eslint-disable */',
    '/**',
    ' * Generated from schemas/' + file + ' by scripts/generate-schema-types.js.',
    ' * Do not edit by hand: run npm run build:types instead.',
    ' */',
    '',
  ].join('\n');
}

function stable(value) {
  if (Array.isArray(value)) {
    return value.map(stable);
  }
  if (value && typeof value === 'object') {
    const sorted = {};
    for (const key of Object.keys(value).sort()) {
      sorted[key] = stable(value[key]);
    }
    return sorted;
  }
  return value;
}

function readSchemas() {
  return SCHEMAS.map(([file]) => ({
    file,
    schema: JSON.parse(fs.readFileSync(path.join(schemaDir, file), 'utf8')),
  }));
}

// The schemas duplicate shared $defs so each file stands alone; those copies are
// required to be byte-for-byte equivalent (after key ordering). Generated types
// that disagree would let Node accept documents the other bindings reject.
function assertSharedDefinitionsAgree(schemas) {
  const seen = new Map();
  for (const { file, schema } of schemas) {
    for (const [name, definition] of Object.entries(schema.$defs || {})) {
      const serialized = JSON.stringify(stable(definition));
      const previous = seen.get(name);
      if (previous && previous.serialized !== serialized) {
        throw new Error(
          '$defs/' +
            name +
            ' differs between schemas/' +
            previous.file +
            ' and schemas/' +
            file +
            '; keep the shared definitions identical',
        );
      }
      if (!previous) {
        seen.set(name, { file, serialized });
      }
    }
  }
}

async function generate(schema, file, typeName) {
  return compile(schema, typeName, {
    bannerComment: banner(file),
    additionalProperties: false,
    declareExternallyReferenced: true,
    style: { singleQuote: true },
  });
}

async function main() {
  const schemas = readSchemas();
  assertSharedDefinitionsAgree(schemas);
  fs.mkdirSync(outputDir, { recursive: true });
  for (const [index, [file, moduleName, typeName]] of SCHEMAS.entries()) {
    const outputFile = path.join(outputDir, moduleName + '.d.ts');
    const types = await generate(schemas[index].schema, file, typeName);
    const previous = fs.existsSync(outputFile)
      ? fs.readFileSync(outputFile, 'utf8')
      : null;
    if (previous === types) {
      console.log('unchanged ' + path.relative(nodeRoot, outputFile));
    } else {
      fs.writeFileSync(outputFile, types);
      console.log('wrote ' + path.relative(nodeRoot, outputFile));
    }
  }
}

main().catch((error) => {
  console.error('schema type generation failed:', error);
  process.exit(1);
});
