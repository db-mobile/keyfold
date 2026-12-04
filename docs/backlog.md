# Backlog: open items from build-order steps one to eight

Collected on 2026-10-26 after step eight, the last item of the build order
in `CONCEPT.md` section 12. Nothing here is decided; concept amendments
happen only on request (section 11 is closed). Each item names the step
that left it open and what it would take.

## Concept-level findings to record or decide

| Item | Origin | What is known |
|---|---|---|
| Index is several files per logical db (`db0.sqlite` plus `db0.nodes{i}.sqlite`), not one | step one | CONCEPT 3.4 says one SQLite file per logical db; the node shards exist because SQLite has one writer per file and the shard threads are what make ingestion keep up. Amend 3.4 or accept as implementation detail |
| Schema version 3 adds `keys.fts_rowid` | step seven | CONCEPT 3.1 lists the `keys` columns without it; the column lets a key's trigram row be deleted without a 6 ms lookup. Amend 3.1 |
| Trigram build is a scan-time or on-demand cost of 6.2 s per 1M keys (132 s at 10M) and 1.6 times the index size | step six and seven | CONCEPT 3.3 says "2 to 3 times the index size, slower scans"; the measured numbers could replace the estimate |
| Webview RSS baseline exceeds the 150 MB target | step two | WebKitGTK alone sits at about 159 MB on the empty connect form, 204 MB with a 1M-key list; CONCEPT 9 sets 150 MB. Either the target moves or the budget is defined above the webview baseline |
| Full scan of 10M keys: 63 to 68 s, peak RSS about 600 MB | step one | CONCEPT 9 targets under 60 s and under 300 MB during the scan. Known levers: build the tree once at the end of a first scan into an empty index, overlap key inserts fully with shard work, pack arena entries tighter |
| Prod default profile: normal (CONCEPT 4) or polite (CONCEPT 8, `CLAUDE.md`) | step eight | The code follows polite; polite means replicas only unless the target is set to primary |
| Node tag on index rows | step eight | CONCEPT 4 mentions a node tag; the owning node is derived from the slot and the current topology instead, because a stored tag goes stale on every reshard |
| Flush confirmation uses the connection label | step seven | CONCEPT 8 says "type the database name"; logical databases have no name, so the typed text is the connection's label |
| Credentials go to the keychain through the `keyring` crate, not a Tauri plugin | connection manager | CONCEPT 3.4 says "OS keychain via a Tauri plugin"; there is no official plugin, and the community ones wrap this crate. The backend calls it directly, so the webview never reads a password. Amend the wording or accept |
| Product name | all | Must not contain "Redis"; working name is Keyfold, not yet checked against trademarks and domains |

## Connection profiles and settings (CONCEPT 3.4)

- Stored connections exist (`src-tauri/src/profiles.rs`): `profiles.json`
  in the app data dir, a UUID per profile as index folder and keychain
  entry, index size, "clear index", delete. Still open from 3.4: a
  configurable cache root.
- User-only permissions (CONCEPT 3.4) are set on Unix since 2026-11-22:
  0700 on the app's data, index and temp-index directories, 0600 on index
  files, `profiles.json` and both `known_hosts` files, from creation on
  (`crates/core/src/private.rs`). Still open: nothing is done on Windows,
  where the profile directory's ACL is relied on; to be checked with the
  Windows build.
- A quick connect by URL stores no connection and keeps its `host_port_db`
  index folder; the connection manager lists those folders under "Other
  indexes" and clears them since 2026-11-22. Still open: a quick connect
  makes a folder per database (`Profile::with_db` changes the id), where a
  stored connection keeps one folder with a file per database.
- The delimiter of an index is detected once and kept: a database whose
  keys were replaced by ones with another delimiter shows a flat tree
  until its index is cleared (seen on 2026-11-22 with a test database).
- A stored connection whose password is missing from the keychain asks
  for it at connect since 2026-11-29, for that session; storing it again
  is done in the editor.
- Stored on the profile: tag, default db, TLS flags, scan profile and
  target (a header change is written back), the ephemeral-index override,
  and since 2026-12-04 the trigram switch, the live-updates switch and the
  fold rules, each written where it is changed and applied at every
  connect and database switch. Still open: the two switches are not in
  the editor and none of the three travels in an export; a connect by URL
  keeps none of them; with the trigram switch on, an ephemeral index (the
  prod default) builds its table at every connect; a connection whose
  live updates cannot start says so only in the switch's tooltip. Not
  exercised against a server: the path where the server publishes no key
  events at connect, and the settings after a database switch (the smoke
  run covers disconnect and connect).
- Groups (a name on the connection) and reordering within a group exist
  since 2026-11-29. Still open: drag and drop, folders as objects that can
  be collapsed or renamed in one place, moving a connection past another
  group's section (it changes groups in the editor).
- Stored connections can be duplicated, tested from the editor, exported
  and imported since 2026-11-29. Still open: import from other clients
  (RedisInsight, Another Redis Desktop Manager); an export that carries
  secrets under a passphrase; choosing several connections for one
  export. The test command with a real server is covered by the smoke run
  only, and only for Valkey 9 (the image the smoke test uses). The export
  and import commands are tested up to the file; the dialogs that pick it
  open on the desktop and were not clicked.
- Global settings: fold thresholds (step four), auto-index threshold
  (currently 20M keys in `session.rs`).

## Scan engine and index

- Performance levers from step one (see the table above).
- Count and numeric sorts over a level with millions of children sort the
  whole level, about 300 ms at 3.5M (steps one and three); a secondary
  index was deferred.
- Tree refresh during a scan is pull based (the webview refetches the
  windows on screen); the backend delta push in the concept's conventions
  needs the backend to track which windows are expanded (step three).
- Caching lazily fetched metadata (`TYPE`, `TTL`, `MEMORY USAGE`) into the
  index (step two); `SCAN TYPE` typed views are supported by the engine
  but not offered in the UI.
- Re-routing a running cluster scan after a failover: the node's task
  fails and a rescan picks up the new topology (step eight).
- Index modes (CONCEPT 7) are built since 2026-11-22. Still open: a session
  in mode "none" opens empty index files in the temp directory instead of
  none at all; the sample of an on-demand index runs once (no "sample
  more"); stale subtrees are not refreshed on reconnect, only on "Rescan
  this subtree"; the share walked by a subtree scan is an estimate from
  `COUNT`, not read from the cursor; the no-index list has no `SCAN TYPE`
  filter although the pager takes one.
- The value panel follows live changes of the open key since 2026-11-22
  (`value:changed`, at most every 2 s, never while an editor is open).
  Still open: a key with more than one page loaded only gets its facts
  refreshed, not its rows, unless its type or length changed; without live
  updates there is only the reload button.

## Tree and folding (CONCEPT 5.1, 5.6)

- Custom id-class regexes, affix stripping ("left-most literal part"),
  regex filters inside a fold, folding of search results and of the flat
  list (step four).
- Fold rules (always, never) are set from the tree's menu and kept with
  the connection since 2026-12-04. Still open: renaming a level
  (`{userId}`, CONCEPT 5.6); rules by path pattern, as the concept words
  it, where the code keys them by a level's exact prefix; a list of the
  rules of a connection and a way to clear them in one place; a mark in
  the tree on a level that has a rule.
- `fold_stats` persistence (the table exists; results are cached per
  session with 5 % drift invalidation).
- Keys with non-UTF-8 names are opened, edited and deleted by their exact
  bytes since 2026-11-22. Still open: typing such a name or pattern (new
  key, rename target, jump palette, search box, fold filter box; all take
  text literally), and the value panel's field filter, which is text.

## Flat list and search (CONCEPT 5.2, 5.3)

- Sorting by other columns and column filters (step two).
- Verifying regex results on the server (step six; only globs and
  substrings have a server pattern).
- The trigram setting and its "offer after 500 ms" prompt are built, and
  the setting is kept on the stored connection since 2026-12-04 (see
  profiles).

## Values (CONCEPT 6)

- Module types have viewers since 2026-12-04 (JSON, Bloom and cuckoo
  filters, top-k, count-min, t-digest, vector sets, time series), and gzip
  and msgpack strings are decoded for reading. Still open: editing one
  path of a JSON document (only the whole document, up to 1 MB, is
  edited); a JSON document above 32 MB opens by path only and its
  formatted text is held whole in the backend and the webview; writes to
  the facts types and to time series (adding an item or a sample); the
  members of a vector set, the items of a top-k, membership checks of a
  filter; a time-series chart, range or aggregation; protobuf detection
  (CONCEPT 6 names it); zstd, lz4 and snappy, which have no detection
  either; deeper nesting than gzip around msgpack; the denied-command
  handling of the native types is not repeated for module commands (the
  server's error is shown). Search indexes are not keys and have no
  `TYPE`: listing them (`FT._LIST`, `FT.INFO`) would be a view of its own,
  not a value viewer.
- On a cluster the 32 MB guard of a JSON document is skipped when the key
  lives on another node than the one asked first (the memory question
  does not follow the redirect; the read does).
- The module tests run on the primary only: the cluster, TLS and sentinel
  servers of the test setup load no modules.
- Editing binary values (step seven). An existing binary field or member
  is addressed by its bytes; its value is still edited as lossy text.

## Writes and safety (CONCEPT 7, 8)

- Type conversion of a key (CONCEPT 7 lists it; its semantics are not
  defined).
- Pattern delete while a scan runs (the scan owns the writer; the offer is
  hidden meanwhile).
- Undo.
- The command console exists since 2026-11-22 (request/reply only). Still
  open: `MONITOR` and pub/sub as streams, transactions and `SELECT` with
  tracked state, fan-out of a command to every node, completion and
  command help, a persisted history, cancelling a slow command.
- A reply still crosses from the server to the backend whole before it is
  cut for display: `SMEMBERS` on a set of millions costs backend memory.
- A command the ACL refuses is remembered for the session since
  2026-11-22 (`Denials`, filled by every connection), shown in the header
  popover, and a refused `UNLINK` is done again as `DEL`. Still open: the
  UI does not hide or grey out actions whose command is denied, and
  `MEMORY USAGE` is still sent in the metadata pipelines after a denial
  (its reply is ignored).

## Live updates (CONCEPT 7)

- A per-node view of key-event throughput and the cost it adds to the
  server.
- Expiry and memory caches are cleared, not refreshed, when an event
  arrives for a key on screen.

## Shell and tooling

- Screenshots of the headless app fail on this desktop (X `get_image`);
  smokes rely on the backend log.
- Sentinel discovery is built since 2026-11-29. Still open: after a
  failover the session's capability snapshot is stale (the header shows
  the old role and replica list, and a replica-first scan may pick the node
  that is now the primary) until the connection is opened again; a running
  scan is not re-routed; the editor has no "find the primaries these
  sentinels watch" (`SENTINEL MASTERS`); quick connect by URL has no
  sentinel form; the subscription's move to a new primary has no test,
  because the demoted node of the test pair stays reachable.
- Unix sockets are built since 2026-11-29. Still open: a socket on the far
  side of an SSH tunnel (russh has `direct-streamlocal`; the tunnel's
  resolver hook only covers TCP).
- TLS takes a CA file and a client certificate since 2026-11-29. Still
  open: a server name that differs from the host connected to (the client
  crate has no override), an encrypted client key, and a cluster whose
  nodes need different certificates.
- SSH tunnels exist since 2026-11-22 for stored connections; certificates,
  keyboard-interactive logins and questions at connect time since
  2026-11-29, `~/.ssh/config` and jump hosts, a tunnel for quick connect,
  file choosers and the list of trusted hosts on the same day. Still open:
  the SSH agent on Windows; a certificate held by the SSH agent; the
  index of a quick connect through a bastion is named by the server's
  address alone, so two networks with the same private address share one;
  the file chooser has no test (it opens the desktop's dialog) and was not
  clicked by hand. Of `~/.ssh/config`: `Match`
  blocks other than `Match all`, `ProxyCommand`, `IdentitiesOnly`,
  `UserKnownHostsFile` and `HostKeyAlias` are not honoured, and tokens
  other than `%h`, `%d` and `~` are not expanded. A jump host has no login
  settings of its own in the editor: it logs in as `ssh` would. With
  several unknown host keys in a chain, each retry logs in to the earlier
  hops again, and asks their questions again.
- macOS and Windows builds are set up since 2026-11-30, as Resonance has
  them: a universal `.dmg`, NSIS installers for x64 and arm64, and a CI job
  that compiles the shell on both systems. The compile job passed on both
  at its first run (2026-11-30), and the release jobs (universal binary,
  arm64 cross-compile, `.dmg` and NSIS bundling) passed with the 0.3.0 tag
  on the same day. The installers themselves were not opened.
- Still open for those systems: code signing and notarisation (Resonance
  has none either); tests and the smoke run are Linux only; a packaged CLI;
  on Windows no SSH agent, no user-only file permissions and no Unix
  sockets; `minimumSystemVersion` 10.13 is Resonance's value and unchecked
  against what the frontend needs (CSS `color-mix`, for one); the app has
  never been looked at with a macOS or Windows title bar, font or scrollbar;
  shortcuts are shown as Ctrl+K and Ctrl+` on macOS too (Cmd works).
- Still open from Resonance's release workflow: the Tauri updater with
  signed artifacts and `latest.json`, and the AUR, Homebrew and winget
  packages.
- Frontend tests exist since 2026-11-22 (`npm test`, see ARCHITECTURE,
  "Tests"). `valuePanelModel.ts` has tests for the module viewers and the
  decoded view since 2026-12-04, not for the native types, the editors or
  live following; `newKeyDialogModel.ts` has them for the JSON type only.
  Still open: no tests for `appModel.ts`, the jump palette's keyboard handling, the
  header's live toggle and the shared pieces in `src/ui/`; the virtualised
  lists are tested through their models only (jsdom has no layout), so
  nothing checks what is painted.
- `scripts/smoke.sh` starts the built app against a real server and reads
  the backend log (stored connection, database switch). Still open: it is
  Linux only, covers two of the `KEYFOLD_AUTO*` hooks, and its CI step
  (Xvfb) has not run on GitHub yet.
- The lists mark a scroll as unsettled in a listener that runs after the
  virtualizer's, so the first scroll event of a movement can still issue
  one request (seen in the tests of `searchResultsModel.ts`); the comment
  in `keyListModel.ts` says a fling never issues requests.
