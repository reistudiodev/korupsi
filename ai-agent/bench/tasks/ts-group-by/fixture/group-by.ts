/** Groups items by the key `keyOf` returns, keeping their order. */
export function groupBy<T, K extends string | number>(items: T[], keyOf: (item: T) => K): Record<K, T[]> {
  throw new Error("not implemented");
}
