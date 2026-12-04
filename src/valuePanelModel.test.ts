import { createRoot } from "solid-js";
import { createStore } from "solid-js/store";
import { describe, expect, it, vi } from "vitest";
import type { DecodedValue, KeyInfo, MutateResult } from "./api";
import { parseDecoded } from "./api";
import { textKey } from "./keyRef";
import { fakeApi, settle } from "./test/fakeApi";
import { connection, entry, keyInfo, valuePage } from "./test/fixtures";
import { scrollBox } from "./test/scroll";
import { createValuePanelModel, type ValuePanelProps } from "./valuePanelModel";

const bytes = (text: string) => new TextEncoder().encode(text);
const result = (command: string): MutateResult => ({ command, exists: true, ttl: null, reply: "OK", indexAdded: 0, indexRemoved: 0, queued: false, tookMs: 1 });
const decoded = (over: Partial<DecodedValue> = {}): DecodedValue => ({ steps: ["gzip"], kind: "json", truncated: false, bytes: bytes('{"a":1}'), ...over });

async function open(info: KeyInfo, impl: Parameters<typeof fakeApi>[0] = {}) {
  const api = fakeApi({ valueInspect: () => Promise.resolve(info), ...impl });
  const el = scrollBox(600);
  const onSelect = vi.fn();
  const [props] = createStore<ValuePanelProps>({ conn: connection({ id: 4 }), selected: textKey("k"), onSelect });
  const m = createRoot(() => {
    const m = createValuePanelModel(props);
    m.setScrollEl(el);
    return m;
  });
  await settle(20);
  const rows = () => m.virtualItems().map((item) => m.rowAt(item));
  const lines = () => rows().map((r) => m.lineText(r));
  return { m, api, rows, lines };
}

describe("a JSON document", () => {
  const info = keyInfo({ keyType: "ReJSON-RL", viewer: "json", typeLabel: "JSON", kind: null, length: null, encoding: null });
  const doc = '{\n  "a": [\n    1\n  ]\n}';

  it("is read as the text the server formatted", async () => {
    const { m, api, lines } = await open(info, { valueJson: () => Promise.resolve(bytes(doc)) });
    expect(api.valueJson).toHaveBeenCalledWith(4, textKey("k"), null);
    expect(lines()).toEqual(doc.split("\n"));
    expect(m.typeName(info)).toBe("JSON");
    expect(m.showing(info)).toBe("22 B formatted");
    expect(m.isJson()).toBe(true);
    expect(m.isCollection()).toBe(false);
    expect(m.canEditString()).toBe(true);
  });

  it("reads one path and does not offer to edit it", async () => {
    const { m, api, lines } = await open(info, { valueJson: (_id, _key, path) => Promise.resolve(bytes(path ? "[\n  1\n]" : doc)) });
    m.setPath(" $.a[0] ");
    await settle(20);
    expect(api.valueJson).toHaveBeenLastCalledWith(4, textKey("k"), "$.a[0]");
    expect(lines()).toEqual(["[", "  1", "]"]);
    expect(m.showing(info)).toContain("matches of $.a[0]");
    expect(m.canEditString()).toBe(false);
  });

  it("says when a path matches nothing or is refused", async () => {
    const { m, rows } = await open(info, {
      valueJson: (_id, _key, path) => (path === "$.bad[" ? Promise.reject("ERR bad path") : Promise.resolve(path ? new Uint8Array() : bytes(doc))),
    });
    m.setPath("$.none");
    await settle(20);
    expect(rows()).toEqual([]);
    expect(m.showing(info)).toBe("Nothing at this path");
    m.setPath("$.bad[");
    await settle(20);
    expect(m.error()).toBe("ERR bad path");
    expect(m.loading()).toBe(false);
  });

  it("saves the whole document with JSON.SET", async () => {
    const { m, api } = await open(info, { valueJson: () => Promise.resolve(bytes(doc)), mutate: () => Promise.resolve(result("JSON.SET")) });
    m.editString();
    expect(m.fieldA()).toBe(doc);
    m.setFieldA('{"a":[1,2]}');
    await m.save();
    expect(api.mutate).toHaveBeenCalledWith(4, textKey("k"), { op: "jsonSet", value: '{"a":[1,2]}' }, true);
    expect(m.editor()).toBeNull();
  });

  it("does not send text that is not JSON", async () => {
    const { m, api } = await open(info, { valueJson: () => Promise.resolve(bytes(doc)) });
    m.editString();
    m.setFieldA("{a:");
    await m.save();
    expect(api.mutate).not.toHaveBeenCalled();
    expect(m.error()).toMatch(/^Not valid JSON/);
    expect(m.editor()).not.toBeNull();
  });
});

describe("a type with facts", () => {
  const info = keyInfo({ keyType: "bloomfltr", viewer: "facts", typeLabel: "Bloom filter", kind: null, length: null });

  it("shows the info command's rows and offers no edits", async () => {
    const facts = valuePage({ entries: [entry("Capacity", "100"), entry("Size", "384")] });
    const { m, api, rows } = await open(info, { valueFacts: () => Promise.resolve(facts) });
    expect(api.valueFacts).toHaveBeenCalledWith(4, textKey("k"), "bloomfltr");
    expect(rows().map((r) => [m.entry(r).field, m.entry(r).value])).toEqual([
      ["Capacity", "100"],
      ["Size", "384"],
    ]);
    expect(m.showing(info)).toBe("2 facts");
    expect(m.typeName(info)).toBe("Bloom filter");
    expect(m.isCollection()).toBe(false);
    expect(m.rowRemovable()).toBe(false);
    expect(m.rowEditable()).toBe(false);
    expect(m.filterable()).toBe(false);
    expect(m.canEditString()).toBe(false);
  });
});

describe("a time series", () => {
  const info = keyInfo({ keyType: "TSDB-TYPE", viewer: "series", typeLabel: "time series", kind: null, length: 450 });
  const samples = (from: number, n: number) => Array.from({ length: n }, (_, i) => entry(String(from - i * 10), "1.5"));

  it("pages its samples from the newest down", async () => {
    const { m, api } = await open(info, {
      valuePage: (_id, _key, _type, cursor) =>
        Promise.resolve(cursor ? valuePage({ entries: samples(2490, 5) }) : valuePage({ entries: samples(4490, 200), next: "2500", done: false })),
    });
    expect(api.valuePage).toHaveBeenCalledWith(4, textKey("k"), "TSDB-TYPE", null, null);
    expect(m.showing(info)).toBe("Showing 200 of 450 samples");
    expect(m.isSeries()).toBe(true);
    expect(m.rowRemovable()).toBe(false);
  });

  it("switches to its facts and back", async () => {
    const { m, api } = await open(info, {
      valuePage: () => Promise.resolve(valuePage({ entries: samples(40, 5) })),
      valueFacts: () => Promise.resolve(valuePage({ entries: [entry("totalSamples", "5"), entry("retentionTime", "0"), entry("labels", "[[room, a]]")] })),
    });
    m.showSeriesInfo();
    await settle(20);
    expect(api.valueFacts).toHaveBeenCalledWith(4, textKey("k"), "TSDB-TYPE");
    expect(m.showing(info)).toBe("3 facts");
    m.showSamples();
    await settle(20);
    expect(api.valuePage).toHaveBeenCalledTimes(2);
    expect(m.showing(info)).toBe("Showing 5 of 450 samples");
  });
});

describe("a gzip or msgpack string", () => {
  const packed = new Uint8Array([0x1f, 0x8b, 8, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
  const info = keyInfo({ kind: "gzip", length: packed.length, previewBytes: packed.length });

  it("is decoded for reading and never for editing", async () => {
    const { m, api, lines, rows } = await open(info, { valueChunk: () => Promise.resolve(packed), valueDecoded: () => Promise.resolve(decoded()) });
    expect(api.valueDecoded).toHaveBeenCalledWith(4, textKey("k"));
    expect(lines()).toEqual(["{", '  "a": 1', "}"]);
    expect(m.showing(info)).toBe("Showing 20 B of 20 B, gzip, decoded 7 B of JSON");
    expect(m.canEditString()).toBe(false);
    m.showRaw();
    expect(rows().map((r) => m.rowIs(r, "hex"))).toEqual([true, true]);
    expect(m.hex(rows()[0])).toMatch(/^1f 8b 08 00/);
    expect(m.showing(info)).toBe("Showing 20 B of 20 B, gzip");
    m.showDecoded();
    expect(lines()[0]).toBe("{");
  });

  it("names both steps and a cut", async () => {
    const d = decoded({ steps: ["gzip", "msgpack"], truncated: true });
    const { m } = await open(info, { valueChunk: () => Promise.resolve(packed), valueDecoded: () => Promise.resolve(d) });
    expect(m.showing(info)).toBe("Showing 20 B of 20 B, gzip, decoded 7 B of JSON (gzip, then msgpack), cut at 32.0 MB");
  });

  it("shows decoded binary as a hex dump", async () => {
    const d = decoded({ kind: "binary", bytes: new Uint8Array([0, 1, 255]) });
    const { m, rows } = await open(info, { valueChunk: () => Promise.resolve(packed), valueDecoded: () => Promise.resolve(d) });
    expect(m.hex(rows()[0])).toBe("00 01 ff");
  });

  it("waits to be asked above 1 MB", async () => {
    const big = keyInfo({ kind: "msgpack", length: 3 << 20, previewComplete: false });
    const { m, api, lines } = await open(big, { valueChunk: () => Promise.resolve(packed), valueDecoded: vi.fn(() => Promise.resolve(decoded())) });
    expect(api.valueDecoded).not.toHaveBeenCalled();
    expect(m.canDecode()).toBe(true);
    expect(m.isDecoded()).toBe(false);
    expect(m.decodeLabel()).toBe("Decode msgpack (3.0 MB)");
    m.decode();
    await settle(20);
    expect(m.isDecoded()).toBe(true);
    expect(lines()[0]).toBe("{");
  });

  it("keeps the hex dump when decoding fails", async () => {
    const { m, rows } = await open(info, { valueChunk: () => Promise.resolve(packed), valueDecoded: () => Promise.reject("the value could not be decoded") });
    expect(m.error()).toBe("the value could not be decoded");
    expect(m.isDecoded()).toBe(false);
    expect(m.rowIs(rows()[0], "hex")).toBe(true);
  });

  it("is not offered for text", async () => {
    const { m } = await open(keyInfo(), { valueChunk: () => Promise.resolve(bytes("hello")) });
    expect(m.canDecode()).toBe(false);
    expect(m.canEditString()).toBe(true);
  });
});

describe("the reply of value_decoded", () => {
  it("is one line of JSON and then the bytes", () => {
    const reply = bytes('{"steps":["gzip"],"kind":"text","truncated":false}\nline one\nline two');
    const d = parseDecoded(reply);
    expect(d.steps).toEqual(["gzip"]);
    expect(d.kind).toBe("text");
    expect(new TextDecoder().decode(d.bytes)).toBe("line one\nline two");
  });
});

describe("a type without a viewer", () => {
  it("falls back to the dump", async () => {
    const info = keyInfo({ keyType: "someday-TYPE", viewer: "raw", typeLabel: null, kind: null, length: null });
    const { m, api, lines } = await open(info, { valueDump: () => Promise.resolve({ length: 31, peekHex: "0a0b" }) });
    expect(api.valueDump).toHaveBeenCalled();
    expect(lines()).toEqual(["DUMP: 31 B serialized", "peek: 0a0b"]);
    expect(m.typeName(info)).toBe("someday-TYPE");
    expect(m.showing(info)).toBe("No viewer for this type");
  });
});
