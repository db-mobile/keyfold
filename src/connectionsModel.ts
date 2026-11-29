// State and actions of the connection manager (CONCEPT 3.4). The markup
// is in `Connections.tsx`. Passwords go to the OS keychain through the
// backend; the webview only ever sends one, it never reads one back.

import { createSignal, onMount } from "solid-js";
import { api, fmtBytes, fmtCount, type IndexMode, type OrphanIndex, type ProfileInput, type ScanProfile, type ScanTarget, type SentinelSettings, type SshSettings, type StoredProfile, type TestResult } from "./api";
import { ask } from "./dialogModel";
import { trusting } from "./hostKeyModel";
import { toast } from "./ui/toastModel";

export type Draft = ProfileInput & { passwordSaved: boolean; sshSecretSaved: boolean; sentinelSecretSaved: boolean };
export type SavedProfile = Omit<StoredProfile, "indexBytes">;

export interface ConnectionsProps {
  onConnect: (url: string, tag: string, profile: ScanProfile | null, target: ScanTarget, indexMode: IndexMode | null, ssh: string | null) => Promise<void>;
  onConnectProfile: (id: string) => Promise<void>;
  error: string | null;
  onPreferences: () => void;
}

/// The pages of the editor.
export type EditorPage = "connection" | "tls" | "ssh" | "index";

/// Where what an error is about can be changed, when the message says.
const pageOf = (message: string): EditorPage | null => {
  if (/\bssh\b|key file|jump host/i.test(message)) return "ssh";
  if (/certificate|client key|CA file|\bTLS\b/i.test(message)) return "tls";
  if (/socket|sentinel/i.test(message)) return "connection";
  return null;
};

/// The connections of one group, in their stored order.
export interface Section {
  title: string;
  profiles: StoredProfile[];
}

export interface EditorProps {
  draft: Draft;
  /// The group names in use, offered as completions.
  groups: string[];
  onClose: () => void;
  onSaved: (p: SavedProfile, connect: boolean) => Promise<void>;
}

export interface QuickConnectProps {
  onConnect: ConnectionsProps["onConnect"];
}

const blank = (): Draft => ({
  id: null,
  name: "",
  group: null,
  host: "127.0.0.1",
  port: 6379,
  socket: null,
  sentinel: null,
  db: 0,
  username: null,
  tls: false,
  tlsInsecure: false,
  tlsFiles: { ca: null, cert: null, key: null },
  tag: "dev",
  scanProfile: null,
  scanTarget: "auto",
  ephemeralIndex: null,
  indexMode: null,
  ssh: null,
  passwordSaved: false,
  sshSecretSaved: false,
  sentinelSecretSaved: false,
});

/// A key's passphrase and a password can be stored; the agent and a
/// keyboard-interactive login have nothing to store.
const keepsSecret = (ssh: SshSettings) => ssh.auth === "key" || ssh.auth === "password";
/// A test's answer in one line: "Valkey 9.1.2, standalone primary, 3,204,118 keys, 1 replica, 14 ms".
const testLine = (t: TestResult) => {
  const server = t.server.charAt(0).toUpperCase() + t.server.slice(1);
  const role = t.role === "master" ? "primary" : t.role === "slave" ? "replica" : t.role;
  const parts = [`${server} ${t.version}`.trim(), `${t.mode} ${role}`];
  if (t.dbsize !== null) parts.push(`${fmtCount(t.dbsize)} ${t.dbsize === 1 ? "key" : "keys"}`);
  if (t.replicas > 0) parts.push(`${t.replicas} ${t.replicas === 1 ? "replica" : "replicas"}`);
  parts.push(`${t.millis} ms`);
  return parts.join(", ");
};
const blankSentinel = (): SentinelSettings => ({ master: "", nodes: [], username: null });
const blankSsh = (): SshSettings => ({ host: "", port: null, user: "", auth: "agent", keyPath: null, certPath: null, useConfig: true, jump: null });

export function createConnectionsModel(props: ConnectionsProps) {
  const [profiles, setProfiles] = createSignal<StoredProfile[]>([]);
  const [listError, setListError] = createSignal<string | null>(null);
  const [editing, setEditing] = createSignal<Draft | null>(null);
  const [busy, setBusy] = createSignal<string | null>(null);

  const [orphans, setOrphans] = createSignal<OrphanIndex[]>([]);

  const reload = () =>
    Promise.all([api.profilesList(), api.indexesOrphans()])
      .then(([p, o]) => {
        setProfiles(p);
        setOrphans(o);
        void api.log("info", `connections: ${p.length} stored, ${o.length} other indexes (${fmtBytes(o.reduce((n, x) => n + x.bytes, 0))})`);
        setListError(null);
      })
      .catch((e) => setListError(String(e)));
  onMount(reload);

  /// Run an action on the list, then read the list again. Why the action
  /// failed stays on screen: the reload would otherwise clear it.
  const change = async (action: Promise<void>) => {
    const failed = await action.then(
      () => null,
      (e) => String(e),
    );
    await reload();
    if (failed !== null) setListError(failed);
  };

  /// Ungrouped connections first, then each group where it first appears.
  const sections = (): Section[] => {
    const named = new Map<string, StoredProfile[]>();
    const plain: StoredProfile[] = [];
    for (const p of profiles()) {
      if (p.group === null) plain.push(p);
      else named.set(p.group, [...(named.get(p.group) ?? []), p]);
    }
    const out: Section[] = plain.length > 0 ? [{ title: "Stored connections", profiles: plain }] : [];
    for (const [title, list] of named) out.push({ title, profiles: list });
    return out;
  };
  const peers = (p: StoredProfile) => profiles().filter((o) => o.group === p.group);
  const canMove = (p: StoredProfile, up: boolean) => {
    const list = peers(p);
    return list.length > 1 && list[up ? 0 : list.length - 1].id !== p.id;
  };

  /// The rows on screen by connection id, to give the focus back to a row
  /// that was moved: the reload replaces every row.
  const rows = new Map<string, HTMLElement>();
  const move = async (p: StoredProfile, up: boolean, refocus: boolean) => {
    if (busy() || !canMove(p, up)) return;
    await change(api.profileMove(p.id, up));
    if (refocus) queueMicrotask(() => rows.get(p.id)?.focus());
  };

  const count = (n: number) => `${n} ${n === 1 ? "connection" : "connections"}`;

  /// Write connections to a file the user picks. The file holds no secret.
  const exportTo = async (ids: string[] | null) => {
    if (busy()) return;
    try {
      const path = await api.profilesExport(ids);
      if (path !== null) toast(`Exported ${count(ids?.length ?? profiles().length)} to ${path}, without passwords`, "success");
    } catch (e) {
      setListError(String(e));
    }
  };

  /// Add the connections of a file the user picks. What the file holds
  /// and this version cannot use stays on screen with the reason.
  const importFrom = async () => {
    if (busy()) return;
    try {
      const report = await api.profilesImport();
      if (report === null) return;
      await reload();
      if (report.added > 0) toast(`Imported ${count(report.added)}; their passwords are asked for or entered in the editor`, "success");
      if (report.skipped.length > 0) {
        const left = report.skipped.map((s) => `${s.name} (${s.reason})`).join("; ");
        setListError(`${report.added === 0 ? "Nothing was imported" : `Not imported: ${count(report.skipped.length)}`} from ${report.path}: ${left}`);
      } else if (report.added === 0) {
        setListError(`${report.path} holds no connections.`);
      }
    } catch (e) {
      setListError(String(e));
    }
  };

  const connect = async (p: Pick<StoredProfile, "id">) => {
    if (busy()) return;
    setBusy(p.id);
    try {
      await props.onConnectProfile(p.id);
    } finally {
      setBusy(null);
    }
  };

  const remove = async (p: StoredProfile) => {
    const ok = await ask({
      title: `Delete ${p.name}?`,
      body: `Removes the stored connection${p.passwordSaved ? ", its password in the OS keychain" : ""} and its index${
        p.indexBytes ? ` (${fmtBytes(p.indexBytes)})` : ""
      }. Nothing on the server changes.`,
      confirm: "Delete",
      danger: true,
    });
    if (!ok) return;
    await change(api.profileDelete(p.id));
  };

  const clearIndex = async (p: StoredProfile) => {
    const ok = await ask({
      title: `Clear the index of ${p.name}?`,
      body: `Deletes ${fmtBytes(p.indexBytes)} on disk. The next connect scans the keyspace again.`,
      confirm: "Clear index",
    });
    if (!ok) return;
    await change(api.profileClearIndex(p.id));
  };

  const clearOrphan = async (o: OrphanIndex) => {
    const ok = await ask({
      title: `Clear the index ${o.name}?`,
      body: `Deletes ${fmtBytes(o.bytes)} on disk. A later connect to that server scans the keyspace again.`,
      confirm: "Clear index",
    });
    if (!ok) return;
    await change(api.indexOrphanClear(o.name));
  };

  return {
    profiles,
    sections,
    groups: () => [...new Set(profiles().flatMap((p) => (p.group === null ? [] : [p.group])))],
    canMoveUp: (p: StoredProfile) => canMove(p, true),
    canMoveDown: (p: StoredProfile) => canMove(p, false),
    moveUp: (p: StoredProfile) => void move(p, true, false),
    moveDown: (p: StoredProfile) => void move(p, false, false),
    rowRef: (p: StoredProfile) => (el: HTMLElement) => rows.set(p.id, el),
    /// Alt+Up and Alt+Down move the focused connection within its group.
    onRowKey: (p: StoredProfile, e: KeyboardEvent) => {
      if (!e.altKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown") || e.target !== e.currentTarget) return;
      e.preventDefault();
      void move(p, e.key === "ArrowUp", true);
    },
    orphans,
    clearOrphan: (o: OrphanIndex) => void clearOrphan(o),
    orphanSize: (o: OrphanIndex) => fmtBytes(o.bytes),
    listError,
    editing,
    /// Nothing else may start while a connect runs.
    locked: () => busy() !== null,
    connecting: (p: StoredProfile) => busy() === p.id,
    connect: (p: StoredProfile) => void connect(p),
    remove: (p: StoredProfile) => void remove(p),
    none: () => profiles().length === 0,
    exportAll: () => void exportTo(null),
    exportOne: (p: StoredProfile) => void exportTo([p.id]),
    importFile: () => void importFrom(),
    /// The copy exists at once; the editor opens on it for what should differ.
    duplicate: (p: StoredProfile) =>
      void change(
        api.profileDuplicate(p.id).then((copy) => {
          setEditing({ ...copy });
        }),
      ),
    clearIndex: (p: StoredProfile) => void clearIndex(p),
    create: () => setEditing(blank()),
    edit: (p: StoredProfile) => setEditing({ ...p }),
    closeEditor: () => setEditing(null),
    saved: async (saved: SavedProfile, thenConnect: boolean) => {
      setEditing(null);
      await reload();
      if (thenConnect) await connect(saved);
    },
    where: (p: StoredProfile) =>
      `${p.username ? `${p.username}@` : ""}${p.socket ?? (p.sentinel ? `${p.sentinel.master} (sentinel)` : `${p.host}:${p.port}`)}/${p.db}${p.tls ? ", TLS" : ""}${p.ssh ? `, via ${p.ssh.user}@${p.ssh.host}` : ""}`,
    indexLabel: (p: StoredProfile) => (p.indexBytes ? `Index ${fmtBytes(p.indexBytes)}` : "No index"),
  };
}

export function createEditorModel(props: EditorProps) {
  const [d, setD] = createSignal<Draft>({ ...props.draft });
  const [password, setPassword] = createSignal("");
  const [forget, setForget] = createSignal(false);
  const [sshSecret, setSshSecret] = createSignal("");
  const [forgetSsh, setForgetSsh] = createSignal(false);
  /// What the tunnel fields held before it was switched off, to bring back.
  let sshDraft: SshSettings = props.draft.ssh ?? blankSsh();
  const setSsh = (patch: Partial<SshSettings>) => {
    sshDraft = { ...(d().ssh ?? sshDraft), ...patch };
    set({ ssh: sshDraft });
  };
  const [sentinelSecret, setSentinelSecret] = createSignal("");
  const [forgetSentinel, setForgetSentinel] = createSignal(false);
  /// What the sentinel fields held before another way to connect was chosen.
  let sentinelDraft: SentinelSettings = props.draft.sentinel ?? blankSentinel();
  /// The list as typed; the draft holds it split.
  const [sentinelNodes, setSentinelNodes] = createSignal(sentinelDraft.nodes.join(", "));
  const setSentinel = (patch: Partial<SentinelSettings>) => {
    sentinelDraft = { ...(d().sentinel ?? sentinelDraft), ...patch };
    set({ sentinel: sentinelDraft });
  };
  const [url, setUrl] = createSignal("");
  const [error, setError] = createSignal<string | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [page, setPage] = createSignal<EditorPage>("connection");
  /// Show why something failed, on the page where it can be put right.
  const fail = (e: unknown) => {
    const message = String(e);
    setError(message);
    const where = pageOf(message);
    if (where) setPage(where);
  };
  /// The outcome of the last test, until a field changes.
  const [tested, setTested] = createSignal<string | null>(null);
  const [testing, setTesting] = createSignal(false);
  const set = (patch: Partial<Draft>) => {
    setTested(null);
    setD({ ...d(), ...patch });
  };

  const choose = (title: string, take: (path: string) => void) =>
    void api
      .chooseFile(title)
      .then((path) => path !== null && take(path))
      .catch((e) => setError(String(e)));

  const fill = async () => {
    setError(null);
    try {
      const u = await api.profileFromUrl(url());
      if (u.socket !== null) set({ socket: u.socket, sentinel: null, tls: false, tlsInsecure: false, ssh: null });
      else set({ host: u.host, port: u.port, socket: null, sentinel: null, tls: u.tls, tlsInsecure: u.tlsInsecure });
      set({ db: u.db, username: u.username, name: d().name || u.name });
      if (u.password) {
        setPassword(u.password);
        setForget(false);
      }
      setUrl("");
    } catch (e) {
      setError(String(e));
    }
  };

  /// What a save or a test sends: the draft without what the backend
  /// derives, and for each secret null to keep the keychain's or "" to
  /// remove it.
  const toSend = () => {
    const { passwordSaved: _saved, sshSecretSaved: _sshSaved, sentinelSecretSaved: _sentinelSaved, ...input } = d();
    const pw = password() !== "" ? password() : forget() ? "" : null;
    const ssh = sshSecret() !== "" ? sshSecret() : forgetSsh() ? "" : null;
    const sentinel = sentinelSecret() !== "" ? sentinelSecret() : forgetSentinel() ? "" : null;
    return [input, pw, ssh, sentinel] as const;
  };
  const incomplete = () => {
    if (d().socket !== null && d().socket!.trim() === "") {
      fail("Enter the path of the socket.");
      return true;
    }
    return false;
  };

  const save = async (thenConnect: boolean) => {
    setError(null);
    if (incomplete()) return;
    setBusy(true);
    try {
      const saved = await api.profileSave(...toSend());
      await props.onSaved(saved, thenConnect);
    } catch (e) {
      fail(e);
    } finally {
      setBusy(false);
    }
  };

  /// Connect with what the fields hold now, saved or not, and say who answered.
  const test = async () => {
    setError(null);
    setTested(null);
    if (incomplete()) return;
    setBusy(true);
    setTesting(true);
    try {
      setTested(testLine(await trusting(() => api.profileTest(...toSend()))));
    } catch (e) {
      fail(e);
    } finally {
      setBusy(false);
      setTesting(false);
    }
  };

  return {
    d,
    password,
    forget,
    url,
    error,
    busy,
    title: () => (d().id ? `Edit ${props.draft.name}` : "New connection"),
    // the pages; one whose feature is switched on says so in the switcher
    pages: (): { id: EditorPage; label: string; on: boolean; spoken: string }[] => [
      { id: "connection", label: "Connection", on: false, spoken: "Connection" },
      { id: "tls", label: "TLS", on: d().tls, spoken: d().tls ? "TLS, on" : "TLS" },
      { id: "ssh", label: "SSH tunnel", on: d().ssh !== null, spoken: d().ssh !== null ? "SSH tunnel, on" : "SSH tunnel" },
      { id: "index", label: "Index and scan", on: false, spoken: "Index and scan" },
    ],
    shows: (id: EditorPage) => page() === id,
    setPage,
    pageLabel: () => ({ connection: "Connection", tls: "TLS", ssh: "SSH tunnel", index: "Index and scan" })[page()],
    canFill: () => url().trim() !== "",
    /// The stored password can only be removed while no new one is typed.
    canForget: () => d().passwordSaved && password() === "",
    passwordHint: () => (d().passwordSaved ? "Unchanged, in the OS keychain" : "None"),
    tlsInsecure: () => d().tls && d().tlsInsecure,
    // a socket is a file on this machine: TLS and the tunnel are off and locked
    over: () => (d().socket !== null ? "socket" : d().sentinel !== null ? "sentinel" : "tcp"),
    overSocket: () => d().socket !== null,
    overSentinel: () => d().socket === null && d().sentinel !== null,
    overTcp: () => d().socket === null && d().sentinel === null,
    setOver: (over: string) =>
      set(
        over === "socket"
          ? { socket: "", sentinel: null, tls: false, tlsInsecure: false, ssh: null }
          : { socket: null, sentinel: over === "sentinel" ? sentinelDraft : null },
      ),
    // sentinels: the server's host and port stay in the draft for a switch back
    sentinel: () => d().sentinel ?? sentinelDraft,
    sentinelNodes,
    sentinelSecret,
    forgetSentinel,
    setSentinelNodes: (text: string) => {
      setSentinelNodes(text);
      setSentinel({ nodes: text.split(/[\s,]+/).filter((n) => n !== "") });
    },
    setSentinelMaster: (master: string) => setSentinel({ master }),
    setSentinelUser: (username: string) => setSentinel({ username: username || null }),
    setSentinelSecret,
    setForgetSentinel,
    sentinelSecretHint: () => (d().sentinelSecretSaved ? "Unchanged, in the OS keychain" : "None"),
    canForgetSentinel: () => d().sentinelSecretSaved && sentinelSecret() === "" && d().socket === null && d().sentinel !== null,
    setSocket: (socket: string) => set({ socket }),
    ephemeral: () => (d().ephemeralIndex === null ? "" : d().ephemeralIndex ? "on" : "off"),
    scanProfile: () => d().scanProfile ?? "",
    indexMode: () => d().indexMode ?? "",

    // the SSH tunnel: its fields stay in place while it is off, so the dialog keeps its size
    sshOn: () => d().ssh !== null,
    sshOff: () => d().ssh === null,
    ssh: () => d().ssh ?? sshDraft,
    sshSecret,
    forgetSsh,
    setSshOn: (on: boolean) => set({ ssh: on ? sshDraft : null }),
    setSshHost: (host: string) => setSsh({ host }),
    setSshPort: (port: string) => setSsh({ port: port.trim() === "" ? null : Number(port) }),
    setSshCertPath: (certPath: string) => setSsh({ certPath: certPath || null }),
    setSshJump: (jump: string) => setSsh({ jump: jump || null }),
    // the desktop's file dialog fills a path field; closing it changes nothing
    chooseTlsCa: () => choose("CA file", (ca) => set({ tlsFiles: { ...d().tlsFiles, ca } })),
    chooseTlsCert: () => choose("Client certificate", (cert) => set({ tlsFiles: { ...d().tlsFiles, cert } })),
    chooseTlsKey: () => choose("Client key", (key) => set({ tlsFiles: { ...d().tlsFiles, key } })),
    chooseSshKey: () => choose("SSH key file", (keyPath) => setSsh({ keyPath })),
    chooseSshCert: () => choose("SSH certificate", (certPath) => setSsh({ certPath })),
    setSshUseConfig: (useConfig: boolean) => setSsh({ useConfig }),
    // what the configuration file can fill in is said in the empty field
    sshPortHint: () => ((d().ssh ?? sshDraft).useConfig ? "Config, 22" : "22"),
    sshUserHint: () => ((d().ssh ?? sshDraft).useConfig ? "Config, or yours" : ""),
    sshHostHint: () => ((d().ssh ?? sshDraft).useConfig ? "Host or alias" : "bastion.example"),
    sshJumpHint: () => ((d().ssh ?? sshDraft).useConfig ? "From the configuration" : "user@host:port, …"),
    setSshUser: (user: string) => setSsh({ user }),
    setSshAuth: (auth: string) => setSsh({ auth: auth as SshSettings["auth"] }),
    setSshKeyPath: (keyPath: string) => setSsh({ keyPath: keyPath || null }),
    setSshSecret,
    setForgetSsh,
    sshUsesKey: () => (d().ssh ?? sshDraft).auth === "key",
    sshNeedsSecret: () => d().ssh !== null && keepsSecret(d().ssh ?? sshDraft),
    sshSecretLabel: () => ((d().ssh ?? sshDraft).auth === "key" ? "Key passphrase" : "SSH password"),
    // a secret that is not stored is asked for when the tunnel logs in
    sshSecretHint: () => (d().sshSecretSaved ? "Unchanged, in the OS keychain" : (d().ssh ?? sshDraft).auth === "key" ? "Asked for if the key has one" : "Asked for at login"),
    canForgetSsh: () => d().sshSecretSaved && sshSecret() === "" && d().ssh !== null && keepsSecret(d().ssh ?? sshDraft),
    setIndexMode: (value: string) => set({ indexMode: (value || null) as IndexMode | null }),
    setUrl,
    setPassword,
    setForget,
    setName: (name: string) => set({ name }),
    group: () => d().group ?? "",
    setGroup: (group: string) => set({ group: group || null }),
    setHost: (host: string) => set({ host }),
    setPort: (port: string) => set({ port: Number(port) }),
    setDb: (db: string) => set({ db: Number(db) }),
    setUsername: (username: string) => set({ username: username || null }),
    setTls: (tls: boolean) => set({ tls, tlsInsecure: tls && d().tlsInsecure }),
    setTlsInsecure: (tlsInsecure: boolean) => set({ tlsInsecure }),
    // the paths stay in the draft while TLS is off; the backend drops them on save
    tlsOff: () => !d().tls,
    setTlsCa: (ca: string) => set({ tlsFiles: { ...d().tlsFiles, ca: ca || null } }),
    setTlsCert: (cert: string) => set({ tlsFiles: { ...d().tlsFiles, cert: cert || null } }),
    setTlsKey: (key: string) => set({ tlsFiles: { ...d().tlsFiles, key: key || null } }),
    setTag: (tag: string) => set({ tag: tag as Draft["tag"] }),
    setEphemeral: (value: string) => set({ ephemeralIndex: value === "" ? null : value === "on" }),
    setScanProfile: (value: string) => set({ scanProfile: (value || null) as ScanProfile | null }),
    setScanTarget: (value: string) => set({ scanTarget: value as ScanTarget }),
    fill: () => void fill(),
    tested,
    testLabel: () => (testing() ? "Testing…" : "Test"),
    test: () => void test(),
    save: () => void save(false),
    saveAndConnect: () => void save(true),
    focusLater: (el: HTMLElement) => setTimeout(() => el.focus()),
  };
}

export function createQuickConnectModel(props: QuickConnectProps) {
  const [url, setUrl] = createSignal("redis://127.0.0.1:6379/0");
  const [tag, setTag] = createSignal("dev");
  const [profile, setProfile] = createSignal<ScanProfile | "">("");
  const [target, setTarget] = createSignal<ScanTarget>("auto");
  const [indexMode, setIndexMode] = createSignal<IndexMode | "">("");
  const [ssh, setSsh] = createSignal("");
  const [busy, setBusy] = createSignal(false);

  const submit = async (e: Event) => {
    e.preventDefault();
    setBusy(true);
    try {
      await props.onConnect(url(), tag(), profile() || null, target(), indexMode() || null, ssh().trim() || null);
    } finally {
      setBusy(false);
    }
  };

  return {
    url,
    tag,
    profile,
    target,
    indexMode,
    busy,
    ssh,
    setSsh,
    setUrl,
    setTag,
    setIndexMode: (value: string) => setIndexMode(value as IndexMode | ""),
    setProfile: (value: string) => setProfile(value as ScanProfile | ""),
    setTarget: (value: string) => setTarget(value as ScanTarget),
    submit,
  };
}
