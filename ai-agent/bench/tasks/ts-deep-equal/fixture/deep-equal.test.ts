import { test } from "node:test";
import assert from "node:assert/strict";
import { deepEqual } from "./deep-equal.ts";

test("equal structures", () => {
  assert.equal(deepEqual({ a: [1, { b: 2 }] }, { a: [1, { b: 2 }] }), true);
  assert.equal(deepEqual([], []), true);
});

test("NaN equals NaN", () => {
  assert.equal(deepEqual(NaN, NaN), true);
  assert.equal(deepEqual({ x: NaN }, { x: NaN }), true);
});

test("arrays are not objects", () => {
  assert.equal(deepEqual([1, 2], { 0: 1, 1: 2 }), false);
  assert.equal(deepEqual({}, []), false);
});

test("different keys with same count", () => {
  assert.equal(deepEqual({ a: undefined }, { b: undefined }), false);
});
