/** Joining the pages of a collection as the value panel loads them. */

import type { Entry } from "./api";

/** The bytes that identify an entry: its field or member. */
const identity = (e: Entry) => e.fieldRaw ?? e.field;

/**
 * `loaded` followed by the entries of `page` that are not in it yet.
 * A scan (`HSCAN`, `SSCAN`, `ZSCAN`) may return an entry more than once.
 */
export function appendScanned(loaded: Entry[], page: Entry[]): Entry[] {
  const seen = new Set(loaded.map(identity));
  const out = [...loaded];
  for (const e of page) {
    const id = identity(e);
    if (seen.has(id)) continue;
    seen.add(id);
    out.push(e);
  }
  return out;
}
