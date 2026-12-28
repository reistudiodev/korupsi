export async function retry<T>(fn: () => Promise<T>, attempts: number, delayMs: number): Promise<T> {
  let wait = delayMs;
  for (let i = 1; ; i++) {
    try {
      return await fn();
    } catch (e) {
      if (i >= attempts) throw e;
      await new Promise((r) => setTimeout(r, wait));
      wait *= 2;
    }
  }
}
