import { describe, expect, it } from "vitest";
import type { Entry } from "./api";
import { appendScanned } from "./valuePage";

const entry = (field: string, fieldRaw: string | null = null): Entry => ({ field, fieldRaw, value: "", valueRaw: null, score: null });

describe("pages of a scan", () => {
  it("keeps the first of an entry the server returned twice", () => {
    const loaded = [entry("a"), entry("b")];
    const joined = appendScanned(loaded, [entry("b"), entry("c"), entry("c"), entry("a")]);
    expect(joined.map((e) => e.field)).toEqual(["a", "b", "c"]);
    expect(loaded).toHaveLength(2);
  });

  it("tells binary names apart by their bytes", () => {
    const joined = appendScanned([entry("\\xff", "ff")], [entry("\\xff", "fe"), entry("\\xff", "ff")]);
    expect(joined.map((e) => e.fieldRaw)).toEqual(["ff", "fe"]);
  });
});
