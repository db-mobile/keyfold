// The connection manager, clicked through as a user would, against a fake
// backend. Elements are found by role and label only.

import { render, screen, waitFor, within } from "@solidjs/testing-library";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { OrphanIndex, ProfileInput, StoredProfile } from "./api";
import Connections from "./Connections";
import DialogHost from "./dialog";
import ToastHost from "./ui/Toast";
import { fakeApi } from "./test/fakeApi";
import { storedProfile } from "./test/fixtures";

const MB = 1 << 20;

/// A backend that keeps stored connections in a list, as `profiles.json` does.
function manager(initial: StoredProfile[] = [], orphans: OrphanIndex[] = []) {
  let stored = [...initial];
  let left = [...orphans];
  const api = fakeApi({
    profilesList: () => Promise.resolve([...stored]),
    indexesOrphans: () => Promise.resolve([...left]),
    profileSave: vi.fn((input: ProfileInput, password: string | null) => {
      const before = stored.find((p) => p.id === input.id);
      const saved = { ...input, id: input.id ?? "new-id", passwordSaved: password ? true : password === "" ? false : (before?.passwordSaved ?? false), sshSecretSaved: false, sentinelSecretSaved: false };
      stored = [...stored.filter((p) => p.id !== saved.id), { ...saved, indexBytes: before?.indexBytes ?? 0 }];
      return Promise.resolve(saved);
    }),
    profileMove: vi.fn((id: string, up: boolean) => {
      // as the store does: swap with the nearest connection of the same group
      const at = stored.findIndex((p) => p.id === id);
      const same = stored.map((p, i) => (p.group === stored[at].group ? i : -1)).filter((i) => i >= 0);
      const other = same[same.indexOf(at) + (up ? -1 : 1)];
      if (other !== undefined) {
        const next = [...stored];
        [next[at], next[other]] = [next[other], next[at]];
        stored = next;
      }
      return Promise.resolve();
    }),
    profileDuplicate: vi.fn((id: string) => {
      const at = stored.findIndex((p) => p.id === id);
      const copy = { ...stored[at], id: `${id}-copy`, name: `${stored[at].name} (copy)`, indexBytes: 0 };
      stored = [...stored.slice(0, at + 1), copy, ...stored.slice(at + 1)];
      return Promise.resolve(copy);
    }),
    profileDelete: vi.fn((id: string) => {
      stored = stored.filter((p) => p.id !== id);
      return Promise.resolve();
    }),
    profileClearIndex: vi.fn((id: string) => {
      stored = stored.map((p) => (p.id === id ? { ...p, indexBytes: 0 } : p));
      return Promise.resolve();
    }),
    indexOrphanClear: vi.fn((name: string) => {
      left = left.filter((o) => o.name !== name);
      return Promise.resolve();
    }),
    profileFromUrl: vi.fn(() => Promise.resolve({ name: "cache.internal", host: "cache.internal", port: 6380, socket: null, db: 2, username: "app", password: "s3cret", tls: true, tlsInsecure: false })),
  });
  const onConnect = vi.fn(() => Promise.resolve());
  const onConnectProfile = vi.fn(() => Promise.resolve());
  const onPreferences = vi.fn();
  const user = userEvent.setup();
  render(() => (
    <>
      <Connections onConnect={onConnect} onConnectProfile={onConnectProfile} error={null} onPreferences={onPreferences} />
      <DialogHost />
      <ToastHost />
    </>
  ));
  return { api, user, onConnect, onConnectProfile, onPreferences };
}

const editor = () => screen.findByRole("dialog");
const field = (dialog: HTMLElement, label: string | RegExp) => within(dialog).getByLabelText(label);
/// Go to one of the editor's pages: Connection, TLS, SSH tunnel, Index and scan.
const openPage = (user: ReturnType<typeof userEvent.setup>, dialog: HTMLElement, name: string | RegExp) => user.click(within(dialog).getByRole("tab", { name }));
const openMenu = async (user: ReturnType<typeof userEvent.setup>, name: string) => {
  await user.click(await screen.findByRole("button", { name: `More for ${name}` }));
  return screen.getByRole("menu");
};

describe("an empty manager", () => {
  it("invites to add a connection and opens the editor with the defaults", async () => {
    const { user } = manager();
    expect(await screen.findByText("No connections yet")).toBeInTheDocument();
    await user.click(screen.getAllByRole("button", { name: "New connection" })[0]);

    const dialog = await editor();
    expect(within(dialog).getByRole("heading", { name: "New connection" })).toBeInTheDocument();
    expect(field(dialog, "Name")).toHaveValue("");
    expect(field(dialog, "Host")).toHaveValue("127.0.0.1");
    expect(field(dialog, "Port")).toHaveValue(6379);
    expect(field(dialog, "Database")).toHaveValue(0);
    expect(field(dialog, /^Environment/)).toHaveValue("dev");

    // the first page is the connection alone; the rest is one click away
    const tabs = within(dialog).getAllByRole("tab");
    expect(tabs.map((t) => t.textContent)).toEqual(["Connection", "TLS", "SSH tunnel", "Index and scan"]);
    expect(tabs[0]).toHaveAttribute("aria-selected", "true");
    expect(within(dialog).getByRole("tabpanel", { name: "Connection" })).toBeInTheDocument();
    for (const elsewhere of ["SSH host", "CA file", /^Scan from/]) expect(within(dialog).queryByLabelText(elsewhere)).not.toBeInTheDocument();
    await openPage(user, dialog, "SSH tunnel");
    expect(within(dialog).queryByLabelText("Host")).not.toBeInTheDocument();
    expect(field(dialog, "SSH host")).toBeDisabled();
    await openPage(user, dialog, "Index and scan");
    expect(field(dialog, /^Scan from/)).toHaveValue("auto");
  });

  it("marks the pages whose feature is on and keeps what was typed on a page that was left", async () => {
    const { api, user } = manager();
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await user.type(field(dialog, "Name"), "Orders");
    await openPage(user, dialog, "TLS");
    await user.click(within(dialog).getByRole("switch", { name: "TLS" }));
    await user.type(field(dialog, "CA file"), "~/ca.pem");
    expect(within(dialog).getByRole("tab", { name: "TLS, on" })).toHaveAttribute("aria-selected", "true");
    await openPage(user, dialog, "SSH tunnel");
    expect(within(dialog).getByRole("tab", { name: "SSH tunnel" })).toBeInTheDocument();
    await user.click(within(dialog).getByRole("switch", { name: /^SSH tunnel/ }));
    await user.type(field(dialog, "SSH host"), "bastion");
    expect(within(dialog).getByRole("tab", { name: "SSH tunnel, on" })).toBeInTheDocument();

    // back and forth: nothing typed is lost
    await openPage(user, dialog, "Connection");
    expect(field(dialog, "Name")).toHaveValue("Orders");
    await openPage(user, dialog, "TLS, on");
    expect(field(dialog, "CA file")).toHaveValue("~/ca.pem");
    await user.click(within(dialog).getByRole("switch", { name: "TLS" }));
    expect(within(dialog).getByRole("tab", { name: "TLS" })).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalledTimes(1));
    expect(api.profileSave.mock.calls[0][0]).toMatchObject({ name: "Orders", tls: false, ssh: { host: "bastion" } });
  });

  it("opens the page an error is about", async () => {
    const { api, user } = manager();
    api.profileSave.mockRejectedValueOnce("the SSH tunnel needs a user name").mockRejectedValueOnce("a connection needs a name");
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("the SSH tunnel needs a user name");
    expect(within(dialog).getByRole("tabpanel", { name: "SSH tunnel" })).toBeInTheDocument();
    // an error that names no page leaves the editor where it is
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("a connection needs a name");
    expect(within(dialog).getByRole("tabpanel", { name: "SSH tunnel" })).toBeInTheDocument();
  });
});

describe("groups and order", () => {
  const three = () => [
    storedProfile({ id: "a", name: "Alpha" }),
    storedProfile({ id: "x", name: "Xenon", group: "Shop" }),
    storedProfile({ id: "b", name: "Beta" }),
    storedProfile({ id: "y", name: "Ytterbium", group: "Shop" }),
  ];
  const names = (list: HTMLElement) => within(list).getAllByRole("listitem").map((row) => row.getAttribute("aria-label"));

  it("lists each group as a section of its own, ungrouped connections first", async () => {
    manager(three());
    const plain = await screen.findByRole("list", { name: "Stored connections" });
    expect(names(plain)).toEqual(["Alpha", "Beta"]);
    expect(names(screen.getByRole("list", { name: "Shop" }))).toEqual(["Xenon", "Ytterbium"]);
  });

  it("moves a connection within its group from the menu", async () => {
    const { api, user } = manager(three());
    await screen.findByRole("list", { name: "Shop" });
    const menu = await openMenu(user, "Alpha");
    expect(within(menu).getByRole("menuitem", { name: "Move up" })).toBeDisabled();
    await user.click(within(menu).getByRole("menuitem", { name: "Move down" }));
    expect(api.profileMove).toHaveBeenCalledExactlyOnceWith("a", false);
    await waitFor(() => expect(names(screen.getByRole("list", { name: "Stored connections" }))).toEqual(["Beta", "Alpha"]));
    // the other group did not change, and Alpha is now the last of its own
    expect(names(screen.getByRole("list", { name: "Shop" }))).toEqual(["Xenon", "Ytterbium"]);
    expect(within(await openMenu(user, "Alpha")).getByRole("menuitem", { name: "Move down" })).toBeDisabled();
  });

  it("moves the focused connection with Alt and the arrow keys and keeps it focused", async () => {
    const { api, user } = manager(three());
    const shop = await screen.findByRole("list", { name: "Shop" });
    within(shop).getByRole("listitem", { name: "Ytterbium" }).focus();
    await user.keyboard("{Alt>}{ArrowUp}{/Alt}");
    await waitFor(() => expect(names(screen.getByRole("list", { name: "Shop" }))).toEqual(["Ytterbium", "Xenon"]));
    await waitFor(() => expect(screen.getByRole("listitem", { name: "Ytterbium" })).toHaveFocus());
    // at the top of its group nothing more happens, and plain arrows are left alone
    await user.keyboard("{Alt>}{ArrowUp}{/Alt}{ArrowDown}");
    expect(api.profileMove).toHaveBeenCalledTimes(1);
  });

  it("duplicates a connection and opens the editor on the copy", async () => {
    const { api, user } = manager([storedProfile({ id: "a", name: "Alpha", passwordSaved: true, indexBytes: 5 * MB }), storedProfile({ id: "b", name: "Beta" })]);
    await user.click(within(await openMenu(user, "Alpha")).getByRole("menuitem", { name: "Duplicate" }));
    const dialog = await editor();
    expect(api.profileDuplicate).toHaveBeenCalledExactlyOnceWith("a");
    expect(field(dialog, "Name")).toHaveValue("Alpha (copy)");
    // the copy is stored already: it is in the list behind the dialog, after its original and without an index
    expect(names(screen.getByRole("list", { name: "Stored connections" }))).toEqual(["Alpha", "Alpha (copy)", "Beta"]);
    await user.clear(field(dialog, "Name"));
    await user.type(field(dialog, "Name"), "Alpha staging");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalledTimes(1));
    const [input, password] = api.profileSave.mock.calls[0];
    expect([input.id, input.name, password]).toEqual(["a-copy", "Alpha staging", null]);
  });

  it("takes the group from the editor and offers the ones in use", async () => {
    const { api, user } = manager(three());
    await screen.findByRole("list", { name: "Shop" });
    await user.click(within(await openMenu(user, "Beta")).getByRole("menuitem", { name: "Edit…" }));
    const dialog = await editor();
    expect(field(dialog, "Group")).toHaveValue("");
    expect([...dialog.querySelectorAll("datalist option")].map((o) => o.getAttribute("value"))).toEqual(["Shop"]);
    await user.type(field(dialog, "Group"), "Shop");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalledTimes(1));
    expect(api.profileSave.mock.calls[0][0].group).toBe("Shop");
    await waitFor(() => expect(names(screen.getByRole("list", { name: "Shop" }))).toEqual(["Xenon", "Ytterbium", "Beta"]));
    expect(names(screen.getByRole("list", { name: "Stored connections" }))).toEqual(["Alpha"]);
  });
});

describe("export and import", () => {
  const headerMenu = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(await screen.findByRole("button", { name: "Import and export" }));
    return screen.getByRole("menu");
  };

  it("exports one connection or all of them, and nothing while there is none", async () => {
    const { api, user } = manager([storedProfile({ id: "a", name: "Alpha" }), storedProfile({ id: "b", name: "Beta" })]);
    api.profilesExport.mockResolvedValueOnce("/home/me/keyfold-connections.json").mockResolvedValueOnce(null);
    await screen.findByRole("list", { name: "Stored connections" });
    await user.click(within(await headerMenu(user)).getByRole("menuitem", { name: "Export all…" }));
    expect(api.profilesExport).toHaveBeenLastCalledWith(null);
    expect(await screen.findByText(/^Exported 2 connections to \/home\/me\/keyfold-connections\.json, without passwords/)).toBeInTheDocument();

    // one connection; the dialog is closed this time, and nothing is said
    await user.click(within(await openMenu(user, "Beta")).getByRole("menuitem", { name: "Export…" }));
    expect(api.profilesExport).toHaveBeenLastCalledWith(["b"]);
    expect(screen.queryByText(/^Exported 1 connection /)).not.toBeInTheDocument();
  });

  it("offers no export of an empty list", async () => {
    const { user } = manager();
    expect(within(await headerMenu(user)).getByRole("menuitem", { name: "Export all…" })).toBeDisabled();
    expect(within(screen.getByRole("menu")).getByRole("menuitem", { name: "Import…" })).toBeEnabled();
  });

  it("lists what an import added and keeps what it left out on screen", async () => {
    const { api, user } = manager([storedProfile({ id: "a", name: "Alpha" })]);
    // what the backend holds once the file is read
    api.profilesList.mockImplementation(() => Promise.resolve([storedProfile({ id: "a", name: "Alpha" }), storedProfile({ id: "n", name: "Orders", group: "Shop" })]));
    api.profilesImport.mockResolvedValueOnce({ path: "/tmp/team.json", added: 1, skipped: [{ name: "Legacy", reason: "unknown tag \"qa\"" }] }).mockResolvedValueOnce(null);
    await user.click(within(await headerMenu(user)).getByRole("menuitem", { name: "Import…" }));
    expect(await screen.findByRole("list", { name: "Shop" })).toHaveTextContent("Orders");
    expect(await screen.findByText(/^Imported 1 connection;/)).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent('Not imported: 1 connection from /tmp/team.json: Legacy (unknown tag "qa")');

    // a closed dialog changes nothing, not even the message
    await user.click(within(await headerMenu(user)).getByRole("menuitem", { name: "Import…" }));
    await waitFor(() => expect(api.profilesImport).toHaveBeenCalledTimes(2));
    expect(screen.getByRole("alert")).toHaveTextContent("Legacy");
  });

  it("says why a file could not be imported", async () => {
    const { api, user } = manager();
    api.profilesImport.mockRejectedValueOnce("the file was written by a newer version of the app (format 2)");
    await user.click(within(await headerMenu(user)).getByRole("menuitem", { name: "Import…" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("newer version");
  });
});

describe("the editor", () => {
  it("saves what was typed and sends no password when none was typed", async () => {
    const { api, user, onConnectProfile } = manager();
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();

    await user.type(field(dialog, "Name"), "Orders");
    await user.clear(field(dialog, "Host"));
    await user.type(field(dialog, "Host"), "orders.internal");
    await user.clear(field(dialog, "Port"));
    await user.type(field(dialog, "Port"), "6400");
    await user.selectOptions(field(dialog, /^Environment/), "prod");
    await openPage(user, dialog, "Index and scan");
    await user.selectOptions(field(dialog, /^Scan from/), "replica");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(api.profileSave).toHaveBeenCalledTimes(1);
    const [input, password, sshSecret] = api.profileSave.mock.calls[0];
    expect(input).toEqual({
      id: null,
      name: "Orders",
      group: null,
      host: "orders.internal",
      port: 6400,
      socket: null,
      sentinel: null,
      db: 0,
      username: null,
      tls: false,
      tlsInsecure: false,
      tlsFiles: { ca: null, cert: null, key: null },
      tag: "prod",
      scanProfile: null,
      scanTarget: "replica",
      ephemeralIndex: null,
      indexMode: null,
      ssh: null,
    });
    expect([password, sshSecret]).toEqual([null, null]);
    expect(onConnectProfile).not.toHaveBeenCalled();

    // the list shows the new connection
    expect(await screen.findByText("Orders")).toBeInTheDocument();
    expect(screen.getByText("orders.internal:6400/0")).toBeInTheDocument();
  });

  it("fills the fields from a URL, password included", async () => {
    const { api, user } = manager();
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    const fill = within(dialog).getByRole("button", { name: "Fill" });
    expect(fill).toBeDisabled();

    await user.type(field(dialog, "Fill from a URL"), "rediss://app:s3cret@cache.internal:6380/2");
    await user.click(fill);
    await waitFor(() => expect(field(dialog, "Host")).toHaveValue("cache.internal"));
    expect(api.profileFromUrl).toHaveBeenCalledWith("rediss://app:s3cret@cache.internal:6380/2");
    expect(field(dialog, "Name")).toHaveValue("cache.internal");
    expect(field(dialog, "Port")).toHaveValue(6380);
    expect(field(dialog, "Database")).toHaveValue(2);
    expect(field(dialog, "Username")).toHaveValue("app");
    expect(field(dialog, "Password")).toHaveValue("s3cret");
    expect(field(dialog, "Fill from a URL")).toHaveValue("");
    // a rediss:// URL switched TLS on, which the switcher shows without leaving the page
    expect(within(dialog).getByRole("tab", { name: "TLS, on" })).toBeInTheDocument();

    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalled());
    expect(api.profileSave.mock.calls[0][1]).toBe("s3cret");
  });

  it("connects after saving when asked to", async () => {
    const { user, onConnectProfile } = manager();
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await user.type(field(dialog, "Name"), "Orders");
    await user.click(within(dialog).getByRole("button", { name: "Save and connect" }));
    await waitFor(() => expect(onConnectProfile).toHaveBeenCalledWith("new-id"));
  });

  it("stays open with the error when the backend refuses the save", async () => {
    const { api, user } = manager();
    api.profileSave.mockRejectedValueOnce("a connection needs a name");
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await user.type(field(dialog, "Host"), "x");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent("a connection needs a name");
    expect(field(dialog, "Host")).toHaveValue("127.0.0.1x");
    expect(within(dialog).getByRole("button", { name: "Save" })).toBeEnabled();
  });

  it("discards the draft on Cancel", async () => {
    const { api, user } = manager();
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await user.type(field(dialog, "Name"), "Orders");
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(api.profileSave).not.toHaveBeenCalled();
  });

  it("edits a stored connection under its id and keeps its password unless told otherwise", async () => {
    const { api, user } = manager([storedProfile({ name: "Cache", passwordSaved: true })]);
    await user.click(within(await openMenu(user, "Cache")).getByRole("menuitem", { name: "Edit…" }));
    const dialog = await editor();
    expect(within(dialog).getByRole("heading", { name: "Edit Cache" })).toBeInTheDocument();
    expect(field(dialog, "Host")).toHaveValue("cache.internal");
    expect(field(dialog, "Password")).toHaveAttribute("placeholder", "Unchanged, in the OS keychain");

    await user.clear(field(dialog, "Name"));
    await user.type(field(dialog, "Name"), "Cache (old)");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalled());
    const [input, password] = api.profileSave.mock.calls[0];
    expect(input).toMatchObject({ id: "11111111-1111-4111-8111-111111111111", name: "Cache (old)" });
    expect(input).not.toHaveProperty("passwordSaved");
    expect(password).toBeNull();
  });

  it("removes the stored password only when that is ticked", async () => {
    const { api, user } = manager([storedProfile({ passwordSaved: true })]);
    await user.click(within(await openMenu(user, "Cache")).getByRole("menuitem", { name: "Edit…" }));
    const dialog = await editor();
    await user.click(within(dialog).getByRole("checkbox", { name: "Remove the stored password from the keychain" }));
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalled());
    expect(api.profileSave.mock.calls[0][1]).toBe("");
  });

  it("connects over a socket without TLS or a tunnel", async () => {
    const { api, user } = manager();
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await user.type(field(dialog, "Name"), "Local");
    await openPage(user, dialog, "TLS");
    await user.click(within(dialog).getByRole("switch", { name: "TLS" }));
    await openPage(user, dialog, "Connection");
    await user.selectOptions(field(dialog, "Connect over"), "socket");
    expect(within(dialog).queryByLabelText("Host")).not.toBeInTheDocument();
    // TLS went off with the choice of a socket, and neither it nor the tunnel can be switched on
    await openPage(user, dialog, "TLS");
    expect(within(dialog).getByRole("switch", { name: "TLS" })).toBeDisabled();
    expect(within(dialog).getByRole("switch", { name: "TLS" })).not.toBeChecked();
    await openPage(user, dialog, "SSH tunnel");
    expect(within(dialog).getByRole("switch", { name: /^SSH tunnel/ })).toBeDisabled();

    // an empty path is caught before anything is sent
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    expect(await within(dialog).findByText("Enter the path of the socket.")).toBeInTheDocument();
    expect(api.profileSave).not.toHaveBeenCalled();

    // the empty path is on the first page, and the editor went back to it
    await user.type(field(dialog, "Socket"), "/run/valkey/valkey.sock");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalledTimes(1));
    expect(api.profileSave.mock.calls[0][0]).toMatchObject({ socket: "/run/valkey/valkey.sock", tls: false, ssh: null });
    expect(await screen.findByText("/run/valkey/valkey.sock/0")).toBeInTheDocument();

    // back to TCP: the host that was there is still there
    await user.click(within(await openMenu(user, "Local")).getByRole("menuitem", { name: "Edit…" }));
    const again = await editor();
    await user.selectOptions(field(again, "Connect over"), "tcp");
    expect(field(again, "Host")).toHaveValue("127.0.0.1");
  });

  it("names sentinels and the primary instead of a host", async () => {
    const { api, user } = manager();
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await user.type(field(dialog, "Name"), "Orders");
    expect(within(dialog).queryByLabelText("Primary name")).not.toBeInTheDocument();
    await user.selectOptions(field(dialog, "Connect over"), "sentinel");
    expect(within(dialog).queryByLabelText("Host")).not.toBeInTheDocument();
    await user.type(field(dialog, "Sentinels"), "s1.internal:26379, s2.internal:26379 s3.internal");
    await user.type(field(dialog, "Primary name"), "orders");
    await user.type(field(dialog, "Sentinel password"), "watchers");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalledTimes(1));
    const [input, password, sshSecret, sentinelSecret] = api.profileSave.mock.calls[0];
    expect(input.sentinel).toEqual({ master: "orders", nodes: ["s1.internal:26379", "s2.internal:26379", "s3.internal"], username: null });
    expect([input.socket, password, sshSecret, sentinelSecret]).toEqual([null, null, null, "watchers"]);
    expect(await screen.findByText("orders (sentinel)/0")).toBeInTheDocument();

    // TLS and the tunnel stay available, and TCP brings the sentinels back when chosen again
    await user.click(within(await openMenu(user, "Orders")).getByRole("menuitem", { name: "Edit…" }));
    const again = await editor();
    expect(field(again, "Sentinels")).toHaveValue("s1.internal:26379, s2.internal:26379, s3.internal");
    await openPage(user, again, "TLS");
    expect(within(again).getByRole("switch", { name: "TLS" })).toBeEnabled();
    await openPage(user, again, "Connection");
    await user.selectOptions(field(again, "Connect over"), "tcp");
    await user.selectOptions(field(again, "Connect over"), "sentinel");
    expect(field(again, "Primary name")).toHaveValue("orders");
  });

  it("tests what the fields hold without saving, and says who answered", async () => {
    const { api, user } = manager([storedProfile({ id: "a", name: "Alpha", passwordSaved: true })]);
    api.profileTest
      .mockResolvedValueOnce({ server: "valkey", version: "9.1.2", mode: "standalone", role: "master", protocol: 3, dbsize: 3204118, replicas: 1, millis: 14 })
      .mockRejectedValueOnce("server replied WRONGPASS: invalid username-password pair");
    await user.click(within(await openMenu(user, "Alpha")).getByRole("menuitem", { name: "Edit…" }));
    const dialog = await editor();
    await user.clear(field(dialog, "Host"));
    await user.type(field(dialog, "Host"), "other.internal");
    await user.click(within(dialog).getByRole("button", { name: "Test" }));
    expect(await within(dialog).findByRole("status")).toHaveTextContent("Valkey 9.1.2, standalone primary, 3,204,118 keys, 1 replica, 14 ms");
    // the unsaved host, and the stored password left to the backend
    const [input, password, sshSecret, sentinelSecret] = api.profileTest.mock.calls[0];
    expect([input.id, input.host, password, sshSecret, sentinelSecret]).toEqual(["a", "other.internal", null, null, null]);
    expect(api.profileSave).not.toHaveBeenCalled();

    // a change makes the result stale; a typed password is what the next test uses
    await user.type(field(dialog, "Password"), "guess");
    await user.type(field(dialog, "Username"), "app");
    expect(within(dialog).queryByRole("status")).not.toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Test" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("WRONGPASS");
    expect(api.profileTest.mock.calls[1][1]).toBe("guess");
    expect(within(dialog).queryByRole("status")).not.toBeInTheDocument();
    // the editor is still open and nothing was stored
    expect(within(dialog).getByRole("button", { name: "Save" })).toBeEnabled();
    expect(api.profileSave).not.toHaveBeenCalled();
  });

  it("asks about an unknown SSH host key during a test and tries again", async () => {
    const { api, user } = manager();
    const key = { host: "bastion.example", port: 22, fingerprint: "SHA256:abcdef", openssh: "ssh-ed25519 AAAA" };
    api.sshTrust.mockResolvedValue(undefined);
    api.profileTest
      .mockRejectedValueOnce(`ssh-host-key-unknown ${JSON.stringify(key)}`)
      .mockResolvedValueOnce({ server: "redis", version: "8.0.1", mode: "cluster", role: "master", protocol: 3, dbsize: null, replicas: 0, millis: 230 });
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await user.click(within(dialog).getByRole("button", { name: "Test" }));
    const question = await screen.findByRole("alertdialog");
    expect(question).toHaveTextContent("SHA256:abcdef");
    await user.click(within(question).getByRole("button", { name: "Trust and connect" }));
    expect(await within(dialog).findByRole("status")).toHaveTextContent("Redis 8.0.1, cluster primary, 230 ms");
    expect(api.sshTrust).toHaveBeenCalledExactlyOnceWith(key);
    expect(api.profileTest).toHaveBeenCalledTimes(2);
  });

  it("fills a path from the file dialog and leaves it alone when the dialog is closed", async () => {
    const { api, user } = manager();
    api.chooseFile.mockResolvedValueOnce("/etc/ssl/private-ca.pem").mockResolvedValueOnce(null).mockResolvedValueOnce("/home/me/.ssh/id_work");
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await openPage(user, dialog, "TLS");
    expect(within(dialog).getByRole("button", { name: "Choose the ca file" })).toBeDisabled();
    await user.click(within(dialog).getByRole("switch", { name: "TLS" }));
    await user.click(within(dialog).getByRole("button", { name: "Choose the ca file" }));
    await waitFor(() => expect(field(dialog, "CA file")).toHaveValue("/etc/ssl/private-ca.pem"));
    expect(api.chooseFile).toHaveBeenLastCalledWith("CA file");
    // closed without a choice
    await user.click(within(dialog).getByRole("button", { name: "Choose the ca file" }));
    await waitFor(() => expect(api.chooseFile).toHaveBeenCalledTimes(2));
    expect(field(dialog, "CA file")).toHaveValue("/etc/ssl/private-ca.pem");

    await openPage(user, dialog, "SSH tunnel");
    await user.click(within(dialog).getByRole("switch", { name: /^SSH tunnel/ }));
    expect(within(dialog).getByRole("button", { name: "Choose the key file" })).toBeDisabled();
    await user.selectOptions(field(dialog, "Log in with"), "key");
    await user.click(within(dialog).getByRole("button", { name: "Choose the key file" }));
    await waitFor(() => expect(field(dialog, "Key file")).toHaveValue("/home/me/.ssh/id_work"));
  });

  it("takes the certificate files only with TLS", async () => {
    const { api, user } = manager();
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await openPage(user, dialog, "TLS");
    expect(field(dialog, "CA file")).toBeDisabled();
    await user.click(within(dialog).getByRole("switch", { name: "TLS" }));
    await user.type(field(dialog, "CA file"), "~/ca.pem");
    await user.type(field(dialog, "Client certificate"), "~/client.pem");
    await user.type(field(dialog, "Client key"), "~/client.key");
    await user.clear(field(dialog, "CA file"));
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalledTimes(1));
    expect(api.profileSave.mock.calls[0][0].tlsFiles).toEqual({ ca: null, cert: "~/client.pem", key: "~/client.key" });
  });

  it("sends the tunnel only while it is switched on", async () => {
    const { api, user } = manager();
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await openPage(user, dialog, "SSH tunnel");
    await user.click(within(dialog).getByRole("switch", { name: /^SSH tunnel/ }));
    await user.type(field(dialog, "SSH host"), "bastion.example");
    await user.type(field(dialog, "SSH user"), "ops");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalledTimes(1));
    expect(api.profileSave.mock.calls[0][0].ssh).toEqual({ host: "bastion.example", port: null, user: "ops", auth: "agent", keyPath: null, certPath: null, useConfig: true, jump: null });
  });

  it("takes an alias, jump hosts and a certificate for the tunnel", async () => {
    const { api, user } = manager();
    await user.click((await screen.findAllByRole("button", { name: "New connection" }))[0]);
    const dialog = await editor();
    await user.type(field(dialog, "Name"), "Prod");
    await openPage(user, dialog, "SSH tunnel");
    await user.click(within(dialog).getByRole("switch", { name: /^SSH tunnel/ }));
    await user.type(field(dialog, "SSH host"), "prod-bastion");
    await user.type(field(dialog, "SSH port"), "2222");
    await user.clear(field(dialog, "SSH port"));
    await user.type(field(dialog, "Jump hosts"), "ops@gate, inner-gate:2200");
    expect(field(dialog, "Certificate")).toBeDisabled();
    await user.selectOptions(field(dialog, "Log in with"), "key");
    await user.type(field(dialog, "Key file"), "~/.ssh/id_ed25519");
    await user.type(field(dialog, "Certificate"), "~/.ssh/prod-cert.pub");
    // no user: the configuration file is asked, so that is allowed
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalledTimes(1));
    expect(api.profileSave.mock.calls[0][0].ssh).toEqual({
      host: "prod-bastion",
      port: null,
      user: "",
      auth: "key",
      keyPath: "~/.ssh/id_ed25519",
      certPath: "~/.ssh/prod-cert.pub",
      useConfig: true,
      jump: "ops@gate, inner-gate:2200",
    });

    await user.click(within(await openMenu(user, "Prod")).getByRole("menuitem", { name: "Edit…" }));
    const again = await editor();
    await openPage(user, again, "SSH tunnel, on");
    await user.click(within(again).getByRole("checkbox", { name: /^Read ~\/\.ssh\/config/ }));
    await user.selectOptions(field(again, "Log in with"), "interactive");
    await user.click(within(again).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.profileSave).toHaveBeenCalledTimes(2));
    expect(api.profileSave.mock.calls[1][0].ssh).toMatchObject({ useConfig: false, auth: "interactive" });
  });
});

describe("stored connections", () => {
  const two = () => [storedProfile({ indexBytes: 12 * MB }), storedProfile({ id: "22222222-2222-4222-8222-222222222222", name: "Sessions", host: "10.0.0.5", username: "app", tls: true, tag: "prod" })];

  it("lists each one with where it points and the size of its index", async () => {
    manager(two());
    expect(await screen.findByText("cache.internal:6379/0")).toBeInTheDocument();
    expect(screen.getByText("Index 12.0 MB")).toBeInTheDocument();
    expect(screen.getByText("app@10.0.0.5:6379/0, TLS")).toBeInTheDocument();
    expect(screen.getByText("No index")).toBeInTheDocument();
  });

  it("connects one and holds every other action while that runs", async () => {
    const { user, onConnectProfile } = manager(two());
    let finish = () => {};
    onConnectProfile.mockImplementationOnce(() => new Promise<void>((resolve) => (finish = resolve)));
    await screen.findByText("Cache");
    // the rows come first; the last Connect button is the one of "Connect by URL"
    await user.click(screen.getAllByRole("button", { name: "Connect" })[0]);

    expect(onConnectProfile).toHaveBeenCalledWith("11111111-1111-4111-8111-111111111111");
    expect(screen.getByRole("button", { name: "Connecting…" })).toBeDisabled();
    expect(screen.getAllByRole("button", { name: "Connect" })[0]).toBeDisabled();
    expect(screen.getByRole("button", { name: "More for Cache" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "More for Sessions" })).toBeDisabled();

    finish();
    await waitFor(() => expect(screen.getByRole("button", { name: "More for Cache" })).toBeEnabled());
  });

  it("deletes only after the confirmation", async () => {
    const { api, user } = manager(two());
    await user.click(within(await openMenu(user, "Cache")).getByRole("menuitem", { name: "Delete…" }));
    let confirm = await screen.findByRole("alertdialog");
    expect(within(confirm).getByRole("heading", { name: "Delete Cache?" })).toBeInTheDocument();
    expect(confirm).toHaveTextContent("its index (12.0 MB)");
    await user.click(within(confirm).getByRole("button", { name: "Cancel" }));
    expect(api.profileDelete).not.toHaveBeenCalled();
    expect(screen.getByText("Cache")).toBeInTheDocument();

    await user.click(within(await openMenu(user, "Cache")).getByRole("menuitem", { name: "Delete…" }));
    confirm = await screen.findByRole("alertdialog");
    await user.click(within(confirm).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(screen.queryByText("Cache")).not.toBeInTheDocument());
    expect(api.profileDelete).toHaveBeenCalledWith("11111111-1111-4111-8111-111111111111");
    expect(screen.getByText("Sessions")).toBeInTheDocument();
  });

  it("shows why a delete was refused", async () => {
    const { api, user } = manager(two());
    api.profileDelete.mockRejectedValueOnce("disconnect before you delete this connection");
    await user.click(within(await openMenu(user, "Cache")).getByRole("menuitem", { name: "Delete…" }));
    await user.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Delete" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("disconnect before you delete this connection");
    expect(screen.getByText("Cache")).toBeInTheDocument();
  });

  it("shows why an index could not be cleared", async () => {
    const { api, user } = manager(two());
    api.profileClearIndex.mockRejectedValueOnce("permission denied");
    await user.click(within(await openMenu(user, "Cache")).getByRole("menuitem", { name: "Clear index…" }));
    await user.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Clear index" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("permission denied");
  });

  it("clears an index after the confirmation, and offers that only where there is one", async () => {
    const { api, user } = manager(two());
    const without = await openMenu(user, "Sessions");
    expect(within(without).getByRole("menuitem", { name: "Clear index…" })).toBeDisabled();
    await user.keyboard("{Escape}");

    await user.click(within(await openMenu(user, "Cache")).getByRole("menuitem", { name: "Clear index…" }));
    let confirm = await screen.findByRole("alertdialog");
    await user.click(within(confirm).getByRole("button", { name: "Cancel" }));
    expect(api.profileClearIndex).not.toHaveBeenCalled();

    await user.click(within(await openMenu(user, "Cache")).getByRole("menuitem", { name: "Clear index…" }));
    confirm = await screen.findByRole("alertdialog");
    expect(confirm).toHaveTextContent("Deletes 12.0 MB on disk");
    await user.click(within(confirm).getByRole("button", { name: "Clear index" }));
    await waitFor(() => expect(screen.queryByText("Index 12.0 MB")).not.toBeInTheDocument());
    expect(api.profileClearIndex).toHaveBeenCalledWith("11111111-1111-4111-8111-111111111111");
  });

  it("lists and clears the indexes left by connects by URL", async () => {
    const { api, user } = manager([], [{ name: "127.0.0.1_6379_0", bytes: 3 * MB }]);
    expect(await screen.findByText("127.0.0.1_6379_0")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Clear index…" }));
    await user.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Clear index" }));
    await waitFor(() => expect(screen.queryByText("127.0.0.1_6379_0")).not.toBeInTheDocument());
    expect(api.indexOrphanClear).toHaveBeenCalledWith("127.0.0.1_6379_0");
  });

  it("says so when the list cannot be read", async () => {
    const api = fakeApi({ profilesList: () => Promise.reject("profiles.json is from a newer version"), indexesOrphans: () => Promise.resolve([]) });
    render(() => <Connections onConnect={vi.fn()} onConnectProfile={vi.fn()} error={null} onPreferences={vi.fn()} />);
    expect(await screen.findByRole("alert")).toHaveTextContent("profiles.json is from a newer version");
    expect(api.profilesList).toHaveBeenCalledTimes(1);
  });
});

describe("connect by URL", () => {
  it("passes the URL and the chosen options on, storing nothing", async () => {
    const { api, user, onConnect } = manager();
    const url = await screen.findByLabelText("Server URL");
    expect(url).toHaveValue("redis://127.0.0.1:6379/0");
    await user.clear(url);
    await user.type(url, "valkey://10.0.0.5:7000/3");
    await user.selectOptions(screen.getByRole("combobox", { name: "Environment" }), "prod");
    await user.selectOptions(screen.getByRole("combobox", { name: "Index" }), "onDemand");
    await user.selectOptions(screen.getByRole("combobox", { name: "Scan speed" }), "polite");
    await user.selectOptions(screen.getByRole("combobox", { name: "Scan from" }), "primary");
    await user.type(screen.getByLabelText(/^Through SSH/), " ops@bastion ");
    await user.click(screen.getByRole("button", { name: "Connect" }));

    expect(onConnect).toHaveBeenCalledWith("valkey://10.0.0.5:7000/3", "prod", "polite", "primary", "onDemand", "ops@bastion");
    expect(api.profileSave).not.toHaveBeenCalled();
  });

  it("leaves the options to the environment and the size by default", async () => {
    const { user, onConnect } = manager();
    await user.click(await screen.findByRole("button", { name: "Connect" }));
    expect(onConnect).toHaveBeenCalledWith("redis://127.0.0.1:6379/0", "dev", null, "auto", null, null);
  });

  it("shows that a connect runs and cannot be started twice", async () => {
    const { user, onConnect } = manager();
    let finish = () => {};
    onConnect.mockImplementationOnce(() => new Promise<void>((resolve) => (finish = resolve)));
    await user.click(await screen.findByRole("button", { name: "Connect" }));
    expect(screen.getByRole("button", { name: "Connecting…" })).toBeDisabled();
    finish();
    expect(await screen.findByRole("button", { name: "Connect" })).toBeEnabled();
  });
});
