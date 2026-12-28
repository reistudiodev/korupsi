import { test } from "node:test";
import assert from "node:assert/strict";
import { retry } from "./retry.ts";

test("returns after failures", async () => {
  let calls = 0;
  const value = await retry(async () => {
    calls++;
    if (calls < 3) throw new Error("flaky");
    return "ok";
  }, 5, 1);
  assert.equal(value, "ok");
  assert.equal(calls, 3);
});

test("gives up with the last error", async () => {
  let calls = 0;
  await assert.rejects(retry(async () => { calls++; throw new Error(`fail ${calls}`); }, 3, 1), /fail 3/);
  assert.equal(calls, 3);
});

test("waits and doubles", async () => {
  const start = Date.now();
  await assert.rejects(retry(async () => { throw new Error("x"); }, 3, 40));
  assert.ok(Date.now() - start >= 110, "should wait 40 + 80 ms");
});
