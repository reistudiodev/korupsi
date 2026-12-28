import { test } from "node:test";
import assert from "node:assert/strict";
import { groupBy } from "./group-by.ts";

test("groups and keeps order", () => {
  const people = [{ n: "a", age: 30 }, { n: "b", age: 20 }, { n: "c", age: 30 }];
  assert.deepEqual(groupBy(people, (p) => p.age), { 30: [people[0], people[2]], 20: [people[1]] });
});

test("empty", () => {
  assert.deepEqual(groupBy([], (x: number) => x), {});
});
