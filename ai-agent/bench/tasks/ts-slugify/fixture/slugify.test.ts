import { test } from "node:test";
import assert from "node:assert/strict";
import { slugify } from "./slugify.ts";

test("lowercases and joins words", () => {
  assert.equal(slugify("Hello World"), "hello-world");
});

test("folds accents", () => {
  assert.equal(slugify("Crème Brûlée à la carte"), "creme-brulee-a-la-carte");
});

test("collapses separators and trims", () => {
  assert.equal(slugify("  --Rust & Swift: 2026!--  "), "rust-swift-2026");
});

test("empty when nothing is left", () => {
  assert.equal(slugify("!!!"), "");
});
