import { test } from "node:test";
import assert from "node:assert/strict";
import { parseCsv } from "./csv.ts";

test("plain rows", () => {
  assert.deepEqual(parseCsv("a,b\n1,2\n"), [["a", "b"], ["1", "2"]]);
});

test("quoted fields", () => {
  assert.deepEqual(parseCsv('name,quote\r\n"Doe, Jane","She said ""hi""\nthen left"'), [
    ["name", "quote"],
    ["Doe, Jane", 'She said "hi"\nthen left'],
  ]);
});

test("empty fields", () => {
  assert.deepEqual(parseCsv("a,,c\n,"), [["a", "", "c"], ["", ""]]);
});
