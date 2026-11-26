# TODO

Derived from comparing this extension (v0.3.0, server pin `271.3588.0`) against
[`zcg/intellij-lsp-zed`](https://github.com/zcg/intellij-lsp-zed) v0.3.4 (server
pin `263.7084.0`). Ordered by priority, not by size. Each item names the file to
touch and how you know it is done.

Legend: **[P0]** correctness / broken promise · **[P1]** cheap parity ·
**[P2]** real work · **[P3]** deliberate non-goals (write down, don't build).

---

## P0 — promises the extension can't keep today

- [ ] **[P0] Make the Windows story explicit.**
  `native/src/dap.rs` and `native/src/control.rs` are Unix-socket only (the `dap`
  module is already `#[cfg(unix)]` and answers with an explicit error on other
  platforms), and `.github/workflows/release.yml` builds just mac/linux (4
  targets), yet `src/language_servers/util.rs::target_triple()` still returns
  `*-pc-windows-msvc` names.
  *Done when:* `get_dap_binary` fails early with a readable "debugging is
  unsupported on Windows" message, and the Windows arms of `target_triple()` are
  either removed or annotated as unsupported. Mention it in the README
  requirements section too.

- [x] **[P0] Fix the hardcoded trace path.**
  `native/src/dap.rs::trace_path` uses `env::temp_dir()` instead of a literal
  `/tmp`, and `trace()` prints the log path on every message, so a failing
  session names the file it wrote.

- [ ] **[P0] Test the version/tag invariant.**
  `src/lib.rs` tests do not cover "release tag == `CARGO_PKG_VERSION` ==
  `extension.toml` version", although the native binaries are fetched from
  `v<version>`. `.github/workflows/release.yml` checks it at release time only.
  *Done when:* a plain `cargo test` fails if the three disagree (read
  `extension.toml` via `include_str!`).

---

## P1 — cheap parity with intellij-lsp-zed

- [ ] **[P1] Settings compatibility aliases.**
  Accept `intellij.additionalJvmArgs` as an alias for `vm_options` and
  `intellij.jdkForSymbolResolution` as an alias for `java_home` (serde `alias`),
  so a user migrating from INTELLIJ LSP keeps one settings block. The
  `buildTool` / `intellij.buildTool` pair already works this way.
  *Done when:* both spellings are covered by a unit test in `src/lib.rs`.

- [ ] **[P1] Manual server escape hatches.**
  `src/language_servers/intellij_server.rs:131::language_server_binary_path`
  only ever downloads the pinned build into one fixed directory.
  Add:
  - `server_path` — point at an already-extracted `intellij-server`
    (validate the file name; the sandbox cannot inspect outside the workdir),
  - `server_version` — override the pin,
  - reuse of any already-extracted directory whose version is `>=` the pin
    (mirror `find_installed_server` / `compare_versions` from
    intellij-lsp-zed) instead of re-downloading.
  *Done when:* all three are documented in the README settings table and the
  stale-version pruning in `util::remove_outdated_versions` still runs.

- [ ] **[P1] Inlay-hint short-circuit.**
  intellij-lsp-zed answers `textDocument/inlayHint` locally (the server always
  fails these, which spams the log). You already have the frame machinery in the
  proxy.
  *Done when:* `native/src/main.rs` (next to `is_location_request`, line 274)
  replies `{"result": []}` to inlay-hint requests and forwards everything else
  byte-for-byte; a test pins the pass-through case.

- [ ] **[P1] Add a settings reference table to the README.**
  Settings are currently prose-only and scattered across four sections.
  *Done when:* one table covers `java_home`, `vm_options`, `proxy_path`,
  `eula_hash`, `intellij.projects`, `intellij.buildTool` (+ the P1 aliases), and
  states that an empty `intellij.buildTool` means "detection off".

---

## P2 — parity features that need real work

- [ ] **[P2] Rewrite DAP source URIs.**
  The adapter pumps server → Zed raw (`native/src/dap.rs`, the `dap.read` loop),
  whereas intellij-lsp-zed rewrites `file://` paths in `stackTrace` frames in
  its own `dap.rs`.
  *First:* verify against a real 271 session whether IntelliJ still emits the
  form Zed cannot open (Variables pane / stack navigation).
  *Done when:* if it does, the reverse direction becomes frame-aware (reuse
  `read_message_frame`) and rewrites only `stackTrace`/`scopes`, with a unit
  test for "other frames untouched".

- [ ] **[P2] Integrity check for the ~370 MB server download.**
  `sha2` is already a dependency and there is no verification today (neither
  does the other extension — it stores `sha256` in `server-artifacts.json` and
  never reads it).
  *Done when:* either a pinned per-platform `sha256` of the extracted
  `bin/intellij-server` is verified after extraction, or the README states
  explicitly that the download is unverified and why (`download_file` cannot
  hash the archive).

- [ ] **[P2] Server-pin auto-update workflow.**
  intellij-lsp-zed has `.github/workflows/auto-update.yml`; your pin is manual.
  *Done when:* a scheduled workflow opens a PR that bumps `SERVER_VERSION`
  (`intellij_server.rs:44`), `extension.toml` and `Cargo.toml` together and
  re-derives the EULA fallback hash (`EULA_SHA256_16`).
  Detection exists: `scripts/check-server-version.py` (exit 0 current, 1 stale,
  2 check failed; ~1.5 s, no credentials). There is no version listing on
  download.jetbrains.com to query, so it reads the *newest* build out of the
  marketplace wrapper that ships it: a zip is readable from its tail, so ranged
  reads of the CDN-hosted VSIX (end-of-central-directory → central directory →
  `extension/server/build.txt` / `EULA.txt`) name the build and the `--eula`
  hash in a few KB instead of a 400 MB download. It also range-probes the
  pinned *and* the new asset URLs and prints the exact `SERVER_VERSION` /
  `EULA_SHA256_16` values to write. (An earlier version of the script watched
  the Kotlin/kotlin-lsp release tags as a build proxy — inherited from
  intellij-lsp-zed, which pins from that stream; it lagged the real product and
  is gone.) Left: the workflow wrapper that runs it on a schedule and opens the
  bump PR.

- [ ] **[P2] Widen `src/lib.rs` tests.**
  6 tests here vs 41 in the other extension's `src/lib.rs`.
  *Done when:* the pure parts of `language_server_command` (env assembly, arg
  vector, EULA-gating order) are extracted and tested without a `Worktree`, the
  way `workspace_init_options` and `path_to_file_uri` already are.

---

## P3 — deliberate non-goals, worth writing down instead of building

- [ ] **[P3] Document why you don't ship `languages/java` + `languages/kotlin`.**
  The README explains the gutter-button trade-off (around line 247); add one
  explicit line that shipping own grammars/runnables — intellij-lsp-zed's
  approach, which buys a gutter Debug button and gradle tasks — is rejected on
  purpose, and why. Prevents re-litigating it.

- [ ] **[P3] State the telemetry asymmetry.**
  The other extension exposes `intellij.dataSharing` / `intellij.region`
  (mirroring JetBrains' VS Code client). You hardcode
  `INTELLIJ_DATA_SHARING=none`. Keep it, but say it in the README rather than
  only in a code comment: accepting the EULA and sending usage data are separate
  axes, and this extension only ever does the first.

- [x] **[P3] One native binary, two modes (done in 0.4.0).**
  `native/` builds `intellij-native`: `<bin> <server> …` is the LSP proxy,
  `<bin> dap <worktree>` is the debug adapter. Merging killed the duplicated
  `fnv64`/socket-path copies that only tests kept in sync, and cut the release
  to one archive entry and CI to one crate. **Do not "finish" this by merging
  the two processes:** the adapter is spawned by Zed with the worktree as cwd and
  must ask the process that owns the live LSP connection to start the debug
  endpoint, so it cannot run inside the proxy.

---

## Verification

```sh
# extension (wasm)
cargo test
cargo clippy --release --target wasm32-wasip1 --all-targets -- -D warnings
cargo build --release --target wasm32-wasip1

# native binary (its own workspace)
cargo test --manifest-path native/Cargo.toml
```

Any change to `native/` only reaches Zed once the release exists:
bump `Cargo.toml` + `extension.toml` to the same version, then push the tag
`v<version>` so CI attaches the archives (see the README section
"Shipping native changes").
