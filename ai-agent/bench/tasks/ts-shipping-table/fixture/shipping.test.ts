import { test } from "node:test";
import assert from "node:assert/strict";
import { shippingCost } from "./shipping.ts";

test("per zone", () => {
  assert.equal(shippingCost("local", 1), 150);
  assert.equal(shippingCost("domestic", 2.1), 900);
  assert.equal(shippingCost("asia", 0.5), 900);
  assert.equal(shippingCost("europe", 3), 3600);
  assert.equal(shippingCost("americas", 1), 1400);
});

test("unknown zone", () => {
  assert.throws(() => shippingCost("moon", 1), /unknown zone: moon/);
});
