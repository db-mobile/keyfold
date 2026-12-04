// Typed wrappers around the backend command surface. Every call is windowed:
// the webview never asks for more than 200 rows at once.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export const WINDOW = 200;

export interface IndexInfo {
  keys: number;
  status: "idle" | "running" | "complete";
  generation: number;
  scannedAt: number | null;
  /// When the whole keyspace was last scanned to the end.
  fullAt: number | null;
  /// Subtrees with a completed scan of their own.
  subtrees: number;
  ephemeral: boolean;
  path: string;
}

/// How much of the keyspace a connection indexes (CONCEPT 7): everything,
/// the subtrees that were opened, or nothing.
export type IndexMode = "full" | "onDemand" | "none";

export type ScanProfile = "fast" | "normal" | "polite";
export type ScanTarget = "auto" | "primary" | "replica";
export type LivePhase = "off" | "connecting" | "live" | "reconnecting" | "stopped";

export interface NodeInfo {
  addr: string;
  role: "primary" | "replica";
  online: boolean;
}

export interface ClusterInfo {
  shards: number;
  nodes: number;
  unassignedSlots: number;
}

export interface LiveStatus {
  session: number;
  phase: LivePhase;
  nodesLive: number;
  nodes: number;
  events: number;
  appliedAdded: number;
  appliedRemoved: number;
  error: string | null;
}

export interface NotifySetting {
  value: string | null;
  enabled: boolean | null;
}

export interface Connection {
  id: number;
  label: string;
  /// dev, staging or prod; prod confirms every write.
  tag: "dev" | "staging" | "prod";
  server: string;
  version: string;
  mode: string;
  role: string;
  protocol: number;
  db: number;
  /// Summed over the primaries of a cluster.
  dbsize: number | null;
  usedMemory: number | null;
  /// Commands the server's ACL refused in this session, e.g. `unlink`, `memory|usage`.
  denied: string[];
  /// The server has a JSON type.
  json: boolean;
  index: IndexInfo;
  indexMode: IndexMode;
  /// The mode was chosen by the database's size, not by the profile.
  indexModeAuto: boolean;
  scanning: boolean;
  /// Subtree scans waiting for the running one.
  scanQueue: number;
  /// A console command may have changed keys the index has not seen.
  indexStale: boolean;
  /// The server and its replicas, or every cluster node.
  nodes: NodeInfo[];
  cluster: ClusterInfo | null;
  note: string | null;
  scanProfile: ScanProfile;
  scanTarget: ScanTarget;
  scanNotes: string[];
  live: LiveStatus;
  notify: NotifySetting | null;
}

/// The SSH bastion a stored connection is reached through (CONCEPT 8).
/// Its password or key passphrase is never part of it.
export interface SshSettings {
  /// A host name, or with `useConfig` an alias of `~/.ssh/config`.
  host: string;
  /// `null`: 22, or what the configuration file says.
  port: number | null;
  /// May be empty with `useConfig`.
  user: string;
  /// The running SSH agent, a private key file, a password, or
  /// keyboard-interactive (the server asks at every login).
  auth: "agent" | "key" | "password" | "interactive";
  keyPath: string | null;
  /// A certificate to present with the key; `<key>-cert.pub` is found on
  /// its own.
  certPath: string | null;
  /// Read `~/.ssh/config` for what the connection leaves out.
  useConfig: boolean;
  /// Hosts to go through first, as `ssh -J` takes them.
  jump: string | null;
}

/// What an import did.
export interface ImportReport {
  path: string;
  added: number;
  /// Entries of the file that were left out, and why.
  skipped: { name: string; reason: string }[];
}

/// What answered a connection test.
export interface TestResult {
  server: string;
  version: string;
  mode: string;
  role: string;
  protocol: number;
  dbsize: number | null;
  replicas: number;
  /// Until the connection stood.
  millis: number;
}

/// An SSH host whose key the user accepted.
export interface TrustedHost {
  host: string;
  port: number;
  /// `SHA256:...`
  fingerprint: string;
}

/// A question the backend asks while it connects, to be answered with
/// `connectAnswer`.
export interface ConnectPrompt {
  id: number;
  title: string;
  instructions: string;
  /// `echo: false` is a secret.
  fields: { label: string; echo: boolean }[];
}

/// An SSH host key that is not on record yet, as a connect reports it.
export interface HostKey {
  host: string;
  port: number;
  fingerprint: string;
  openssh: string;
}

/// PEM files of a TLS connection, as paths; `null` is "none".
export interface TlsFiles {
  /// Certificates to trust instead of the system's.
  ca: string | null;
  /// The client certificate and its unencrypted key, given together.
  cert: string | null;
  key: string | null;
}

/// The sentinels that know where the primary is. Their password is in the
/// keychain, like the server's.
export interface SentinelSettings {
  /// The name the sentinels watch the primary under.
  master: string;
  /// `host:port` each, asked in this order.
  nodes: string[];
  username: string | null;
}

/// What the connection editor sends; `id: null` creates a profile.
export interface ProfileInput {
  id: string | null;
  name: string;
  /// The section of the connection list it is shown in; `null` is the
  /// unnamed first one.
  group: string | null;
  host: string;
  port: number;
  /// The path of a Unix socket to connect to instead of host and port.
  socket: string | null;
  /// Sentinels to ask for the primary instead of host and port.
  sentinel: SentinelSettings | null;
  /// The database a connect opens.
  db: number;
  username: string | null;
  tls: boolean;
  tlsInsecure: boolean;
  tlsFiles: TlsFiles;
  tag: "dev" | "staging" | "prod";
  /// `null` follows the tag.
  scanProfile: ScanProfile | null;
  scanTarget: ScanTarget;
  /// `null` follows the tag (ephemeral on prod).
  ephemeralIndex: boolean | null;
  /// `null` decides by the database's size.
  indexMode: IndexMode | null;
  /// `null`: the server is reached directly.
  ssh: SshSettings | null;
}

/// A stored connection (CONCEPT 3.4). The password is never part of it.
export interface StoredProfile extends ProfileInput {
  id: string;
  /// A password for it is in the OS keychain.
  passwordSaved: boolean;
  /// The bastion's password or key passphrase is in the OS keychain.
  sshSecretSaved: boolean;
  /// The sentinels' password is in the OS keychain.
  sentinelSecretSaved: boolean;
  /// Size of its index folder on disk.
  indexBytes: number;
}

export interface UrlParts {
  name: string;
  host: string;
  port: number;
  socket: string | null;
  db: number;
  username: string | null;
  password: string | null;
  tls: boolean;
  tlsInsecure: boolean;
}

/// The logical databases of the server, for the header's selector.
export interface Databases {
  current: number;
  /// Databases `0..count` can be selected.
  count: number;
  /// `count` comes from the server's configuration, not the default of 16.
  configured: boolean;
  /// The non-empty databases with their key counts.
  used: { db: number; keys: number }[];
}

export type ScanPhase = "starting" | "scanning" | "paused" | "finishing" | "complete" | "stopped" | "failed";

export interface ScanProgress {
  session: number;
  job: "full" | "sample" | "subtree";
  /// The prefix of a subtree scan.
  subtree: KeyRef | null;
  /// How far the scan is, 0 to 1, when that can be told.
  fraction: number | null;
  /// `fraction` is estimated from the walk, not counted.
  estimate: boolean;
  /// Subtree scans waiting for this one.
  scanQueue: number;
  phase: ScanPhase;
  generation: number;
  resumed: boolean;
  partial: boolean;
  dbsize: number | null;
  scanned: number;
  indexedNew: number;
  calls: number;
  count: number;
  lastRttMs: number;
  elapsedMs: number;
  queued: number;
  pruned: number;
  indexKeys: number;
  error: string | null;
  nodes: NodeProgress[];
  /// Highest backoff level over the nodes (normal profile).
  backoff: number;
  scanNotes: string[];
}

export interface NodeProgress {
  label: string;
  role: "primary" | "replica";
  dbsize: number | null;
  scanned: number;
  calls: number;
  count: number;
  done: boolean;
  backoff: number;
  error: string | null;
}

/// A key name: `text` alone when it is UTF-8, else an escaped text for
/// display plus the exact bytes as hex (see `keyRef.ts`).
export interface KeyRef {
  text: string;
  raw: string | null;
}

export interface Row {
  name: string;
  /// Exact bytes as hex when the name is not UTF-8.
  raw: string | null;
  keyType: string | null;
  ttl: number | null;
  mem: number | null;
}

export interface ListWindow {
  total: number;
  exact: boolean;
  rows: Row[];
}

export interface KeyMeta {
  exists: boolean;
  keyType: string | null;
  ttl: number | null;
  mem: number | null;
}

export interface Classes {
  uuid: number;
  ulid: number;
  hex: number;
  numeric: number;
  date: number;
  opaque: number;
  email: number;
  literal: number;
}

export interface TreeNode {
  segment: string;
  raw: string | null;
  prefix: string;
  prefixRaw: string | null;
  /// The key this node stands for, when it is one (`leaf`).
  key: KeyRef | null;
  /// When a completed scan last saw every key under this node (unix
  /// seconds); null when the index knows the subtree only in part.
  scannedAt: number | null;
  /// A scan that will make this subtree fresh runs or waits.
  scan: "idle" | "queued" | "running";
  leaf: boolean;
  count: number;
  segNum: number | null;
  children: number;
  classes: Classes;
}

export interface TreeAfter {
  segment: string;
  raw: string | null;
  count: number;
  segNum: number | null;
}

export interface TreeWindow {
  nodes: TreeNode[];
  exact: boolean;
}

export interface TreeRoot {
  children: number;
  classes: Classes;
  delimiter: string;
  keys: number;
  exact: boolean;
  /// When the whole keyspace was last scanned to the end.
  scannedAt: number | null;
  /// The levels the user always or never wants folded.
  rules: { prefix: string; prefixRaw: string | null; rule: Exclude<FoldRule, "none"> }[];
}

export type TreeSort = "name" | "count" | "numeric";

export interface ChildFilter {
  segNumMin?: number;
  segNumMax?: number;
  segMin?: string;
  segMinRaw?: string | null;
  segMax?: string;
  segMaxRaw?: string | null;
  class?: string;
  excludeClasses?: string[];
}

export interface Bucket {
  label: string;
  segNumMin: number | null;
  segNumMax: number | null;
  segMin: string | null;
  segMinRaw: string | null;
  segMax: string | null;
  segMaxRaw: string | null;
  count: number;
}

export interface FoldEntry {
  segment: string;
  raw: string | null;
  parents: number;
  keys: number;
  leaves: number;
  coverage: number;
}

export interface Fold {
  class: string;
  label: string;
  members: number;
  share: number;
  range: [number, number] | null;
  samples: string[];
  summary: FoldEntry[];
  summaryDistinct: number;
  membersWithChildren: number;
  buckets: Bucket[];
}

export interface FoldInfo {
  distinct: number;
  evidence: string;
  folded: boolean;
  folds: Fold[];
  literals: TreeNode[];
  computedMs: number;
  cached: boolean;
}

export type FoldRule = "force" | "forbid" | "none";

export interface KeyInfo {
  exists: boolean;
  keyType: string;
  viewer: "string" | "hash" | "set" | "zset" | "list" | "stream" | "json" | "facts" | "series" | "raw";
  /// What the type registry calls the type, when it knows it.
  typeLabel: string | null;
  ttl: number | null;
  mem: number | null;
  encoding: string | null;
  length: number | null;
  kind: "json" | "text" | "gzip" | "msgpack" | "binary" | "empty" | null;
  previewComplete: boolean;
  previewBytes: number;
}

export interface Entry {
  field: string;
  fieldRaw: string | null;
  value: string;
  valueRaw: string | null;
  score: number | null;
}

export interface ValuePage {
  entries: Entry[];
  cursor: number;
  next: string | null;
  done: boolean;
}

export type ValueCursor = { kind: "scan"; value: number } | { kind: "rank"; value: number } | { kind: "streamId"; value: string };

/// A gzip or msgpack string after decoding.
export interface DecodedValue {
  /// The encodings undone, outermost first.
  steps: string[];
  kind: NonNullable<KeyInfo["kind"]>;
  /// The output was cut at the size limit.
  truncated: boolean;
  bytes: Uint8Array;
}

/// Split the reply of `value_decoded`: one line of JSON, then the bytes.
export function parseDecoded(reply: Uint8Array): DecodedValue {
  const end = reply.indexOf(10);
  const head = JSON.parse(new TextDecoder().decode(reply.subarray(0, end))) as Omit<DecodedValue, "bytes">;
  return { ...head, bytes: reply.subarray(end + 1) };
}

export interface DumpInfo {
  length: number;
  peekHex: string;
}

export type SearchMode = "glob" | "substring" | "regex";

/// What the console answered to one typed line (CONCEPT section 8).
export interface ConsoleReply {
  /// `refused`: not sent, the lines say why. `confirm`: not sent yet.
  status: "ok" | "error" | "refused" | "confirm";
  /// The reply in redis-cli style, already cut to a bound.
  lines: string[];
  truncated: boolean;
  /// The node that answered.
  node: string | null;
  tookMs: number;
  confirm: { level: "write" | "danger" | "typed"; text: string; expect: string | null } | null;
  /// What the command meant for the index.
  indexNote: string | null;
}

/// One page of key names read with plain SCAN, without an index.
export interface KeysPage {
  keys: KeyRef[];
  /// Every node was walked to the end.
  done: boolean;
  calls: number;
  /// Keys handed out since the walk began.
  returned: number;
  /// About how many keys the server has walked since the walk began.
  examined: number;
  node: string | null;
  nodeAt: number;
  nodes: number;
  mode: "glob" | "substring" | null;
  tookMs: number;
}

export interface SearchRow {
  name: string;
  raw: string | null;
  ttl: number | null;
  mem: number | null;
}

export interface SearchPage {
  mode: SearchMode;
  rows: SearchRow[];
  done: boolean;
  cancelled: boolean;
  viaFts: boolean;
  fts: boolean;
  ftsApplicable: boolean;
  examined: number;
  tookMs: number;
  verifiable: boolean;
}

export interface VerifyReport {
  calls: number;
  examined: number;
  matched: number;
  added: number;
  removed: number;
  complete: boolean;
  truncated: boolean;
  tookMs: number;
}

export interface FtsProgress {
  session: number;
  phase: "building" | "ready" | "dropping" | "dropped" | "cancelled" | "failed";
  done: number;
  total: number;
  error: string | null;
}

export const PREVIEW_BYTES = 65536;
export const CHUNK_BYTES = 1 << 20;
/// Largest string the viewer will hold in full (CONCEPT: the webview never holds more than it shows).
export const MAX_FULL_BYTES = 32 << 20;

export type MutationOp =
  | { op: "delete" }
  | { op: "rename"; to: string }
  | { op: "expire"; seconds: number }
  | { op: "persist" }
  | { op: "setString"; value: string; keepTtl: boolean }
  | { op: "jsonSet"; value: string }
  | { op: "hashSet"; field: string; fieldRaw?: string | null; value: string }
  | { op: "hashDel"; field: string; fieldRaw?: string | null }
  | { op: "setAdd"; member: string }
  | { op: "setRem"; member: string; memberRaw?: string | null }
  | { op: "zAdd"; member: string; memberRaw?: string | null; score: number }
  | { op: "zRem"; member: string; memberRaw?: string | null }
  | { op: "listPush"; value: string; head: boolean }
  | { op: "listSet"; index: number; value: string }
  | { op: "listRem"; index: number }
  | { op: "streamAdd"; fields: [string, string][] }
  | { op: "streamDel"; id: string };

export interface MutateResult {
  command: string;
  exists: boolean;
  ttl: number | null;
  reply: string;
  indexAdded: number;
  indexRemoved: number;
  queued: boolean;
  tookMs: number;
}

/// What a pattern delete removes: the matches of a typed `query`, or, when
/// it was started on a tree node, every key under exactly that `prefix`
/// (`query` is then the text shown).
export interface DeleteTarget {
  query: string;
  prefix: KeyRef | null;
}

export interface DeletePreview {
  mode: SearchMode;
  count: number;
  sample: string[];
  tookMs: number;
}

export interface DeleteProgress {
  session: number;
  query: string;
  phase: "counting" | "deleting" | "paused" | "complete" | "cancelled" | "failed";
  total: number | null;
  matched: number;
  deleted: number;
  removed: number;
  calls: number;
  elapsedMs: number;
  error: string | null;
}

export interface IndexChanged {
  session: number;
  reason: "mutate" | "delete" | "flush" | "live";
  added: number;
  removed: number;
}

export interface MemoryStats {
  backendRss: number;
  webviewRss: number;
  processes: string[];
}

export interface StartupOptions {
  autoconnect: string | null;
  autoconnectSsh: string | null;
  tag: string;
  autoexpand: string | null;
  autosort: string | null;
  autoselect: KeyRef[];
  autosearch: string[];
  autofts: boolean;
  automutate: string | null;
  autodelete: string | null;
  autolive: boolean;
  autoscanopts: string | null;
  automode: string | null;
  autoconsole: string[];
  autoswitchdb: number | null;
  autoprofile: string | null;
  autoprofileSsh: string | null;
  autoanswer: string | null;
}

/// An index folder without a stored connection, named after `host_port_db`.
export interface OrphanIndex {
  name: string;
  bytes: number;
}

export const api = {
  log: (level: "info" | "warn" | "error", message: string) => invoke<void>("app_log", { level, message }).catch(() => {}),
  startupOptions: () => invoke<StartupOptions>("startup_options"),
  /// `ssh`: `[user@]host[:port]` or an alias of `~/.ssh/config` to go through.
  connect: (url: string, tag: string, profile: ScanProfile | null = null, target: ScanTarget | null = null, indexMode: string | null = null, ssh: string | null = null) =>
    invoke<Connection>("connect", { url, tag, profile, target, indexMode, ssh }),
  profilesList: () => invoke<StoredProfile[]>("profiles_list"),
  /// Index folders no stored connection owns (connects by URL leave them).
  indexesOrphans: () => invoke<OrphanIndex[]>("indexes_orphans"),
  indexOrphanClear: (name: string) => invoke<void>("index_orphan_clear", { name }),
  /// `password`: null keeps the stored one, "" removes it.
  /// `sshSecret` follows the same three answers as `password`.
  profileSave: (profile: ProfileInput, password: string | null, sshSecret: string | null = null, sentinelSecret: string | null = null) =>
    invoke<Omit<StoredProfile, "indexBytes">>("profile_save", { profile, password, sshSecret, sentinelSecret }),
  /// Record an SSH host key the user read and accepted.
  sshTrust: (key: HostKey) => invoke<void>("ssh_trust", { key }),
  /// The SSH hosts the app trusts on the user's word.
  sshKnownHosts: () => invoke<TrustedHost[]>("ssh_known_hosts"),
  /// Forget one: its key is asked about again at the next connect.
  sshForget: (host: string, port: number) => invoke<void>("ssh_forget", { host, port }),
  /// The desktop's file dialog; `null` when it was closed without a choice.
  chooseFile: (title: string) => invoke<string | null>("choose_file", { title }),
  /// Answer a `connect:prompt`: the fields in order, or `null` to decline.
  connectAnswer: (id: number, answers: string[] | null) => invoke<void>("connect_answer", { id, answers }),
  onConnectPrompt: (handler: (p: ConnectPrompt) => void): Promise<UnlistenFn> => listen<ConnectPrompt>("connect:prompt", (e) => handler(e.payload)),
  /// The backend stopped waiting for the question with this id.
  onConnectPromptClosed: (handler: (id: number) => void): Promise<UnlistenFn> => listen<number>("connect:prompt-closed", (e) => handler(e.payload)),
  profileDelete: (id: string) => invoke<void>("profile_delete", { id }),
  /// Ask where to save and write these connections (all when `ids` is
  /// null) without any secret; the path, or `null` when the dialog was closed.
  profilesExport: (ids: string[] | null) => invoke<string | null>("profiles_export", { ids }),
  /// Ask for an export file and add its connections; `null` when the dialog was closed.
  profilesImport: () => invoke<ImportReport | null>("profiles_import"),
  /// Try what the editor holds without saving it; the secrets follow the
  /// same rule as `profileSave` (null: the keychain's, "": none).
  profileTest: (profile: ProfileInput, password: string | null, sshSecret: string | null = null, sentinelSecret: string | null = null) =>
    invoke<TestResult>("profile_test", { profile, password, sshSecret, sentinelSecret }),
  /// A copy with a new name, directly after the original; its secrets are
  /// copied in the keychain.
  profileDuplicate: (id: string) => invoke<Omit<StoredProfile, "indexBytes">>("profile_duplicate", { id }),
  /// One place up or down among the connections of its group.
  profileMove: (id: string, up: boolean) => invoke<void>("profile_move", { id, up }),
  profileClearIndex: (id: string) => invoke<void>("profile_clear_index", { id }),
  profileFromUrl: (url: string) => invoke<UrlParts>("profile_from_url", { url }),
  connectProfile: (profileId: string) => invoke<Connection>("connect_profile", { profileId }),
  disconnect: (id: number) => invoke<void>("disconnect", { id }),
  databases: (id: number) => invoke<Databases>("databases", { id }),
  /// Replaces the session: the returned connection has a new id.
  switchDb: (id: number, db: number) => invoke<Connection>("switch_db", { id, db }),
  /// Scan everything. On an on-demand index this needs `confirmed`.
  scanStart: (id: number, confirmed = false) => invoke<void>("scan_start", { id, confirmed }),
  /// Scan the subtree under a prefix, now or after the scans in line.
  scanSubtree: (id: number, prefix: KeyRef, confirmed: boolean) =>
    invoke<"started" | "queued" | "covered">("scan_subtree", { id, prefix, confirmed }),
  /// Stop the running scan and drop the waiting subtree scans.
  scanCancel: (id: number) => invoke<void>("scan_cancel", { id }),
  /// Replaces the session: the returned connection has a new id.
  setIndexMode: (id: number, mode: IndexMode | null) => invoke<Connection>("set_index_mode", { id, mode }),
  /// One typed line through the console. `confirmed` answers a confirmation
  /// an earlier call with the same line asked for.
  consoleRun: (id: number, line: string, node: string | null, confirmed: string | null) =>
    invoke<ConsoleReply>("console_run", { id, line, node, confirmed }),
  /// The next page of a walk without an index; `restart` begins a new one.
  keysPage: (id: number, pattern: string | null, restart: boolean) => invoke<KeysPage>("keys_page", { id, pattern, restart }),
  scanPause: (id: number) => invoke<void>("scan_pause", { id }),
  scanResume: (id: number) => invoke<void>("scan_resume", { id }),
  listRows: (id: number, offset: number, limit = WINDOW) => invoke<ListWindow>("list_rows", { id, offset, limit }),
  keyMeta: (id: number, names: KeyRef[]) => invoke<KeyMeta[]>("key_meta", { id, names }),
  memoryStats: () => invoke<MemoryStats>("memory_stats"),
  treeRoot: (id: number) => invoke<TreeRoot>("tree_root", { id }),
  treeChildren: (
    id: number,
    prefix: string,
    prefixRaw: string | null,
    after: TreeAfter | null,
    sort: TreeSort,
    filter: ChildFilter | null = null,
    limit = WINDOW,
  ) => invoke<TreeWindow>("tree_children", { id, prefix, prefixRaw, after, limit, sort, filter }),
  treeCount: (id: number, prefix: string, prefixRaw: string | null, filter: ChildFilter) =>
    invoke<number>("tree_count", { id, prefix, prefixRaw, filter }),
  treeFold: (id: number, prefix: string, prefixRaw: string | null) => invoke<FoldInfo>("tree_fold", { id, prefix, prefixRaw }),
  treeFoldRule: (id: number, prefix: string, prefixRaw: string | null, rule: FoldRule) =>
    invoke<void>("tree_fold_rule", { id, prefix, prefixRaw, rule }),
  valueInspect: (id: number, key: KeyRef) => invoke<KeyInfo>("value_inspect", { id, key }),
  valuePage: (id: number, key: KeyRef, keyType: string, cursor: ValueCursor | null, filter: string | null, limit = WINDOW) =>
    invoke<ValuePage>("value_page", { id, key, keyType, cursor, limit, filter }),
  valueChunk: (id: number, key: KeyRef, offset: number, len: number) =>
    invoke<ArrayBuffer>("value_chunk", { id, key, offset, len }).then((b) => new Uint8Array(b)),
  valueDump: (id: number, key: KeyRef) => invoke<DumpInfo>("value_dump", { id, key }),
  valueFacts: (id: number, key: KeyRef, keyType: string) => invoke<ValuePage>("value_facts", { id, key, keyType }),
  valueJson: (id: number, key: KeyRef, path: string | null) =>
    invoke<ArrayBuffer>("value_json", { id, key, path }).then((b) => new Uint8Array(b)),
  valueDecoded: (id: number, key: KeyRef) => invoke<ArrayBuffer>("value_decoded", { id, key }).then((b) => parseDecoded(new Uint8Array(b))),
  search: (id: number, query: string, after: string | null, afterRaw: string | null, fresh: boolean, limit = WINDOW) =>
    invoke<SearchPage>("search", { id, query, after, afterRaw, limit, fresh }),
  searchCount: (id: number, query: string) => invoke<number | null>("search_count", { id, query }),
  searchCancel: (id: number) => invoke<void>("search_cancel", { id }).catch(() => {}),
  searchFts: (id: number, enable: boolean) => invoke<void>("search_fts", { id, enable }),
  searchVerify: (id: number, query: string) => invoke<VerifyReport>("search_verify", { id, query }),
  onFtsProgress: (handler: (p: FtsProgress) => void): Promise<UnlistenFn> =>
    listen<FtsProgress>("search:fts", (e) => handler(e.payload)),
  mutate: (id: number, key: KeyRef, op: MutationOp, confirmed: boolean) =>
    invoke<MutateResult>("mutate", { id, key, op, confirmed }),
  deletePreview: (id: number, target: DeleteTarget) => invoke<DeletePreview>("delete_preview", { id, query: target.query, prefix: target.prefix }),
  deleteStart: (id: number, target: DeleteTarget, confirmed: boolean) =>
    invoke<void>("delete_start", { id, query: target.query, prefix: target.prefix, confirmed }),
  deletePause: (id: number) => invoke<void>("delete_pause", { id }),
  deleteResume: (id: number) => invoke<void>("delete_resume", { id }),
  deleteCancel: (id: number) => invoke<void>("delete_cancel", { id }),
  flush: (id: number, all: boolean, confirm: string) => invoke<void>("flush", { id, all, confirm }),
  connectionInfo: (id: number) => invoke<Connection>("connection_info", { id }),
  scanOptions: (id: number, profile: ScanProfile, target: ScanTarget) => invoke<void>("scan_options", { id, profile, target }),
  notifySetting: (id: number) => invoke<NotifySetting>("notify_setting", { id }),
  notifyEnable: (id: number, confirmed: boolean) => invoke<string>("notify_enable", { id, confirmed }),
  liveSet: (id: number, on: boolean) => invoke<LiveStatus>("live_set", { id, on }),
  liveStatus: (id: number) => invoke<LiveStatus>("live_status", { id }),
  onLiveStatus: (handler: (p: LiveStatus) => void): Promise<UnlistenFn> =>
    listen<LiveStatus>("live:status", (e) => handler(e.payload)),
  onDeleteProgress: (handler: (p: DeleteProgress) => void): Promise<UnlistenFn> =>
    listen<DeleteProgress>("delete:progress", (e) => handler(e.payload)),
  /// A live event arrived for the key the value panel shows; the payload is the session.
  onValueChanged: (handler: (session: number) => void): Promise<UnlistenFn> => listen<number>("value:changed", (e) => handler(e.payload)),
  onIndexChanged: (handler: (p: IndexChanged) => void): Promise<UnlistenFn> =>
    listen<IndexChanged>("index:changed", (e) => handler(e.payload)),
  onScanProgress: (handler: (p: ScanProgress) => void): Promise<UnlistenFn> =>
    listen<ScanProgress>("scan:progress", (e) => handler(e.payload)),
};

export function fmtCount(n: number): string {
  return n.toLocaleString("en-US");
}

export function fmtBytes(b: number | null): string {
  if (b === null) return "";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = b;
  let u = 0;
  while (v >= 1024 && u < units.length - 1) {
    v /= 1024;
    u++;
  }
  return u === 0 ? `${b} B` : `${v.toFixed(1)} ${units[u]}`;
}

export function fmtTtl(ttl: number | null): string {
  if (ttl === null) return "";
  if (ttl < 60) return `${ttl}s`;
  if (ttl < 3600) return `${Math.round(ttl / 60)}m`;
  if (ttl < 86400) return `${Math.round(ttl / 3600)}h`;
  return `${Math.round(ttl / 86400)}d`;
}
