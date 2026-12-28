import { test } from "node:test";
import assert from "node:assert/strict";
import { toRoman } from "./roman.ts";

test("simple", () => {
  assert.equal(toRoman(3), "III");
  assert.equal(toRoman(58), "LVIII");
});

test("subtractive forms", () => {
  assert.equal(toRoman(4), "IV");
  assert.equal(toRoman(9), "IX");
  assert.equal(toRoman(40), "XL");
  assert.equal(toRoman(1994), "MCMXCIV");
  assert.equal(toRoman(3999), "MMMCMXCIX");
});
