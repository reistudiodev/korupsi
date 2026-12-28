const NUMERALS: [number, string][] = [
  [1000, "M"], [500, "D"], [100, "C"], [50, "L"], [10, "X"], [5, "V"], [1, "I"],
];

/** 1–3999 as a Roman numeral. */
export function toRoman(n: number): string {
  let out = "";
  for (const [value, letters] of NUMERALS) {
    while (n >= value) {
      out += letters;
      n -= value;
    }
  }
  return out;
}
