import { test } from "node:test";
import assert from "node:assert/strict";
import { total } from "./cart.ts";

test("plain total", () => {
  assert.equal(total([{ sku: "apple", qty: 2 }, { sku: "bread", qty: 1 }]), 590);
});

// Discount codes, applied in this order:
//   "BULK"   every line with qty >= 10 is 10% off (that line, rounded down)
//   "SAVE5"  5.00 off the order, never below 0
// Unknown codes throw `unknown code: X`.
test("bulk discount per line", () => {
  assert.equal(total([{ sku: "apple", qty: 10 }, { sku: "bread", qty: 1 }], ["BULK"]), 1080 + 350);
});

test("fixed discount, never negative", () => {
  assert.equal(total([{ sku: "coffee", qty: 1 }], ["SAVE5"]), 400);
  assert.equal(total([{ sku: "apple", qty: 1 }], ["SAVE5"]), 0);
});

test("both, bulk first", () => {
  assert.equal(total([{ sku: "apple", qty: 10 }], ["SAVE5", "BULK"]), 1080 - 500);
});

test("unknown code", () => {
  assert.throws(() => total([], ["FREE"]), /unknown code: FREE/);
});
