import { priceOf } from "./prices.ts";

export type Line = { sku: string; qty: number };

export function total(lines: Line[], codes: string[] = []): number {
  for (const c of codes) if (c !== "BULK" && c !== "SAVE5") throw new Error(`unknown code: ${c}`);
  const bulk = codes.includes("BULK");
  let sum = lines.reduce((s, l) => {
    const line = priceOf(l.sku) * l.qty;
    return s + (bulk && l.qty >= 10 ? Math.floor(line * 0.9) : line);
  }, 0);
  if (codes.includes("SAVE5")) sum = Math.max(0, sum - 500);
  return sum;
}
