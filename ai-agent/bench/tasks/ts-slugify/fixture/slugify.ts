/**
 * Turns a title into a URL slug: lowercase ASCII words joined by "-".
 * Accents are folded ("é" → "e"), everything else that isn't a letter or
 * digit separates words, and there are no leading, trailing or doubled "-".
 */
export function slugify(title: string): string {
  throw new Error("not implemented");
}
