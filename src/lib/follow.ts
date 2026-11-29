// Macros tied to an app follow its window: their screen positions are kept
// as they were made, and the backend says how far the window has moved since.
// Anything picked on screen now is stored the same way.
import { getContext, setContext } from "svelte";

const KEY = Symbol("follow");

export interface Follow {
  /** [dx, dy] to add to stored positions to get where they are on screen now. */
  offset: () => Promise<[number, number]>;
}

export const provideFollow = (f: Follow) => setContext(KEY, f);
export const useFollow = () => getContext<Follow | undefined>(KEY);

export async function followOffset(f: Follow | undefined): Promise<[number, number]> {
  if (!f) return [0, 0];
  try {
    return await f.offset();
  } catch {
    return [0, 0];
  }
}
