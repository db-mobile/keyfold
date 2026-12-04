import { createRoot } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { textKey } from "./keyRef";
import { createNewKeyDialogModel } from "./newKeyDialogModel";
import { fakeApi, settle } from "./test/fakeApi";
import { connection } from "./test/fixtures";

function dialog(json: boolean, impl: Parameters<typeof fakeApi>[0] = {}) {
  const api = fakeApi(impl);
  const onClose = vi.fn();
  const onCreated = vi.fn();
  const m = createRoot(() => createNewKeyDialogModel({ conn: connection({ id: 3, json }), onClose, onCreated }));
  return { m, api, onClose, onCreated };
}

describe("a new JSON key", () => {
  it("is offered where the server has the type", () => {
    expect(dialog(true).m.hasJson()).toBe(true);
    expect(dialog(false).m.hasJson()).toBe(false);
  });

  it("is created with JSON.SET once the document is valid", async () => {
    const reply = { command: "JSON.SET", exists: true, ttl: null, reply: "OK", indexAdded: 1, indexRemoved: 0, queued: false, tookMs: 1 };
    const { m, api, onCreated, onClose } = dialog(true, { mutate: () => Promise.resolve(reply) });
    m.setName("doc:1");
    m.setType("json");
    expect(m.valueLabel()).toBe("Document");
    m.setA('{"a":');
    expect(m.ready()).toBe(false);
    m.setA('{"a":1}');
    expect(m.ready()).toBe(true);
    m.create();
    await settle(20);
    expect(api.mutate).toHaveBeenCalledWith(3, textKey("doc:1"), { op: "jsonSet", value: '{"a":1}' }, true);
    expect(onCreated).toHaveBeenCalledWith("doc:1");
    expect(onClose).toHaveBeenCalled();
  });
});
