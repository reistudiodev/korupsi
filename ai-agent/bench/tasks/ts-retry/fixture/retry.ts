/**
 * Calls `fn` until it resolves, at most `attempts` times, waiting `delayMs`
 * between tries (doubling after each failure). Rejects with the last error.
 */
export async function retry<T>(fn: () => Promise<T>, attempts: number, delayMs: number): Promise<T> {
  throw new Error("not implemented");
}
