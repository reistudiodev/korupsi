export const PRICES: Record<string, number> = {
  apple: 120,
  bread: 350,
  coffee: 900,
};

export function priceOf(sku: string): number {
  const p = PRICES[sku];
  if (p === undefined) throw new Error(`unknown sku: ${sku}`);
  return p;
}
