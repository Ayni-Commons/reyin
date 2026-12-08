// Checks the pre-paint address parser in index.html against the table that the Rust parser
// test also reads (queries.json). Run by the Rust test `the_page_script_agrees_with_the_parser`
// as `node prepaint_check.js <index.html> <queries.json>`; exits non-zero on any disagreement.
'use strict';
const fs = require('fs');
const [page, table] = process.argv.slice(2).map((p) => fs.readFileSync(p, 'utf8'));
const start = page.indexOf('function captureTheme(search) {');
if (start < 0) throw new Error('captureTheme not found in index.html');
let depth = 0, end = -1;
for (let i = page.indexOf('{', start); i < page.length; i++) {
  if (page[i] === '{') depth++;
  if (page[i] === '}' && --depth === 0) { end = i + 1; break; }
}
if (end < 0) throw new Error('captureTheme is not closed');
const captureTheme = new Function(page.slice(start, end) + '; return captureTheme;')();
let bad = 0;
for (const { query, expect } of JSON.parse(table)) {
  // The table holds the query without its `?`; a page's `search` has exactly one in front.
  const got = captureTheme('?' + query);
  if (got !== expect) {
    bad++;
    console.error(`mismatch for ${JSON.stringify(query)}: got ${JSON.stringify(got)}, want ${JSON.stringify(expect)}`);
  }
}
if (bad) process.exit(1);
console.log('ok');
