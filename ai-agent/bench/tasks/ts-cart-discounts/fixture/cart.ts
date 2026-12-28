import { priceOf } from "./prices.ts";

export type Line = { sku: string; qty: number };

/** Total in cents. */
export function total(lines: Line[]): number {
  return lines.reduce((sum, l) => sum + priceOf(l.sku) * l.qty, 0);
}
