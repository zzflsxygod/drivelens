#!/usr/bin/env node
// SPDX-License-Identifier: AGPL-3.0-or-later
// Guard for the hard rule "TeslaMate data is read-only" (specs/api-storage STOR-007, STOR-023, STOR-050):
// non-test code in api/src may only write to, or create objects in, the `drivelens` schema.
// `#[cfg(test)] mod … { … }` blocks are skipped: the db_* tests build a throwaway TeslaMate subset on purpose.
// A hit means: put the object in the drivelens schema, or (if it really is test-only) move it into a test module.
import { readdirSync, readFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const src = join(dirname(fileURLToPath(import.meta.url)), "..", "api", "src");

/** Blank out `#[cfg(test)] mod name { … }` blocks (brace counting), keeping line numbers. */
function stripTestModules(text) {
  const re = /#\[cfg\(test\)\]\s*mod\s+\w+\s*\{/g;
  let out = text, m;
  while ((m = re.exec(text))) {
    let depth = 1, i = m.index + m[0].length;
    while (i < text.length && depth > 0) {
      if (text[i] === "{") depth++;
      else if (text[i] === "}") depth--;
      i++;
    }
    out = out.slice(0, m.index) + text.slice(m.index, i).replace(/[^\n]/g, " ") + out.slice(i);
    re.lastIndex = i;
  }
  return out;
}

// Uppercase only: SQL in this codebase is written in uppercase, Rust identifiers and comments are not.
const WRITE = new RegExp(
  String.raw`\b(INSERT\s+INTO|DELETE\s+FROM|TRUNCATE(?:\s+TABLE)?|ALTER\s+(?:TABLE|VIEW|SEQUENCE)(?:\s+IF\s+EXISTS)?` +
  String.raw`|DROP\s+(?:TABLE|INDEX|VIEW|SCHEMA|SEQUENCE|FUNCTION)(?:\s+IF\s+EXISTS)?` +
  String.raw`|CREATE\s+(?:UNIQUE\s+)?INDEX(?:\s+IF\s+NOT\s+EXISTS)?\s+\w+\s+ON` +
  String.raw`|CREATE\s+(?:OR\s+REPLACE\s+)?(?:TABLE|VIEW|SCHEMA|SEQUENCE|FUNCTION|TRIGGER)(?:\s+IF\s+NOT\s+EXISTS)?` +
  String.raw`|(?<!DO\s)UPDATE(?=\s+[\w."]+\s+SET\b))\s+("?[\w.]+"?)`,
  "g",
);

const hits = [];
for (const f of readdirSync(src).filter((f) => f.endsWith(".rs")).sort()) {
  const text = stripTestModules(readFileSync(join(src, f), "utf8"));
  for (const m of text.matchAll(WRITE)) {
    const target = m[2].replace(/"/g, "");
    if (/^drivelens(\.|$)/.test(target)) continue;
    const line = text.slice(0, m.index).split("\n").length;
    hits.push(`api/src/${f}:${line}: ${m[1].replace(/\s+/g, " ")} ${target}`);
  }
}
if (hits.length) {
  console.error("✗ TeslaMate data is read-only: non-test code writes outside the drivelens schema:");
  for (const h of hits) console.error("  - " + h);
  process.exit(1);
}
console.log("✓ api/src writes only to the drivelens schema (test modules excluded)");
