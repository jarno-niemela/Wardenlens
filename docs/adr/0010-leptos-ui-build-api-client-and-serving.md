# 0010. Leptos UI: build, API client and serving model

- Status: proposed
- Date: 2026-11-29
- Ticket: #276 (epic #17)
- Referenced by ADR 0015 (#372): section 5 (HSTS behind `tailscale serve` is sent by Wardenlens, unconditionally on the proxy listener; ADR 0015 section 1).
- Amended by ADR 0022 (#948): section 5 (the header `Permissions-Policy`); ADR 0022 section 9.
- Amended by #391 (2026-12-31): sections 2 (both path spellings, asset order), 3 (where asset sources live), 5 (what an asset abort
  ends), 7 (keywords of check 7) and 9 (bundle id, stale tab), and the downstream table.

Cameras are referred to by inventory id only; examples use `192.0.2.x` or `*.invalid` and synthetic names (ARCH-7).
Facts about crates were read from the crates.io API and `cargo info` on 2026-11-29; facts about the browser come from
the headless-Chrome run in "Measurements". Anything not measured says so. This ADR points to other ADRs by section
and does not restate them.

## Context

Epic #17 adds a web UI served by the same binary (plan decision D5: Leptos, Rust compiled to WebAssembly) and the
requirement R1: **the UI uses only the versioned API**, with no UI-only code path. Several decisions are cross-cutting
and every UI task (#283, #284, #285, #286, #287, #288, #289, #297 and the page tasks) depends on them: how the UI is
rendered and built, whether it is a workspace member, how its pure code is tested on the host, where the built files
live and how `serve` serves them, which security headers apply, how the UI talks to the API so R1 can be checked, and
what Leptos adds to the supply chain.

Constraints, all existing: `scripts/gate` must run without network and must not download tools (it runs
`cargo ... --locked`, and `cargo deny` when installed); the workspace forbids `unsafe` and panics (ERR-1) and denies
clippy `all`; the API is served by the hand-written HTTP/1 accept loop of ADR 0004 section 9 (`wiring/http.rs`);
files are opened only through `wardenlens-fsutil` `RootDir` (ADR 0005 section 3); when this spike started this host
had only the `x86_64-unknown-linux-gnu` target and no `wasm-bindgen-cli`; both have since been installed (Owner
actions); Chrome 158 is at `/usr/bin/google-chrome`.

### Owner rulings for epic #17 (2026-11-28, binding, quoted)

1. UI login amends ADR 0004 section 9: sessions, Argon2id, admin/viewer roles, CSRF, throttling, optional rustls TLS;
   tokens keep working. (Decided in ADR 0009, #275. This ADR only fixes what the UI needs from it: section 9 below.)
2. Vendor cloud accounts amend ADR 0002 section 4: any vendor cloud account the user opts into, with a generic
   vendor-account model and credentials in the vault. (Decided in the vendor-account ADR. Effect here: the browser
   never contacts a vendor cloud; the server does, so no cloud origin ever enters the CSP, `connect-src` stays
   `'self'`.)
3. Live video: fMP4 over WebSocket for internet clients, and HTTP streaming on the local network. (Decided in
   ADR 0008, which owns only the video route, framing and limits. The shared WebSocket plumbing is owned by ADR 0007
   section 9 (this ADR's section 8). Effect here: the CSP admits both transports, section 5.)

4. **TLS everywhere off localhost (2026-11-29):** "HTTP only with TLS, do not allow plain unprotected HTTP connections
   on anything that leaves localhost." Any non-loopback listener is TLS (in-process rustls, owned by ADR 0009); plain
   HTTP is allowed on loopback only. Effect here: off localhost the UI and API are served over `https` and `wss`, HTTP/2
   is available there, and everything in this ADR that mentions a "LAN" transport means TLS (sections 5 and 8).
   The requirement covers the HTTP listener only (API, UI, HTTP live, WebSocket upgrades); other protocols are
   unaffected. WebRTC stays in scope as a planned live transport (spike #341): WebRTC media does not use `connect-src`,
   and the CSP of section 5 is written for the HTTP and WebSocket transports, so #341 will amend the CSP if it needs
   a directive (for example for signalling) that the set in section 5 does not cover.

### Owner approval (2026-11-29)

The owner approved: Leptos 0.8 with client-side rendering; the axum `ws` feature (ADR 0007 section 9); and the two
per-crate licence exceptions of section 10 (`xxhash-rust` `BSL-1.0`, `base16` `CC0-1.0`). Owner actions 1 and 2 are
done on this host (section "Owner actions").

## Options

### A. Rendering mode

1. **CSR (client-side rendering) only** (chosen). The server ships static files and the API; the browser runs the
   WebAssembly. Pro: the UI is a plain API client by construction (R1), no second rendering stack in the binary that
   holds the vault and the recorder, no UI-only endpoints. Con: first paint waits for the wasm download and
   instantiation (a few hundred ms on a LAN; not measured, see risks); no server-side HTML.
2. SSR plus hydration with `cargo-leptos`. Rejected. Leptos server functions (`#[server]`) are RPC endpoints that
   exist only for the UI: that is a UI-only code path, which R1 forbids and the OpenAPI contract test cannot see. SSR
   also puts the Leptos server runtime and a second routing layer inside the process that records video, widens the
   dependency tree of the binary, and needs the `ssr`/`hydrate` feature split in the build. The only gain is
   first-paint time, which matters little for a LAN console used after login.

### B. Build tool

1. **`cargo build --target wasm32-unknown-unknown` plus a version-pinned `wasm-bindgen-cli`, driven by one script**
   (chosen). Pro: no tool is ever downloaded by the build; every tool version is checked against `Cargo.lock`; the
   script owns hashing and the manifest, which we need anyway. Con: two one-time installs (Owner actions).
2. `trunk`. Rejected. It downloads `wasm-bindgen` and `wasm-opt` on first use unless they are pre-installed, which
   breaks "the gate does not download tools", and it would still need our own post-processing for the hashed-name
   manifest and for the CSP (no inline script; trunk's generated bootstrap is not verified here, because trunk is not
   installed and installing is not allowed).
3. `cargo-leptos`. Rejected with A.2 (its value is the SSR build) and it is one more downloaded tool.
4. A `build.rs` in the server crate that runs the wasm build and embeds the result with `include_bytes!`. Rejected: it
   would make every native `cargo build`, `clippy` and `test` of the server need the wasm target and `wasm-bindgen-cli`
   (and a nested cargo that contends for the target-directory lock), rebuild the server for a CSS change, and make the
   UI impossible to ship as its own image layer.
5. `wasm-opt` (binaryen) in the pipeline. Not adopted: not installed, another downloaded tool, and the size is
   unmeasured. The script has no `wasm-opt` step; if the size budget (section 3) is exceeded the first remedy is
   `opt-level = "s"` in a package profile override.

### C. Where the built files live and how `serve` serves them

1. **A dist directory with content-hashed names and a manifest, read from `ui.assets_dir` once at start-up into memory
   (size-capped) and served only from that in-memory set** (chosen). Pro: native build independent of the wasm build;
   the image ships the bundle in its own layer; no filesystem access in the request path (no TOCTOU, no traversal
   surface: SEC-4); a half-updated directory can never produce a half-new UI (restart to update). Con: UI changes need
   a restart; the resident cost is the bundle size (capped at 32 MiB, section 4).
2. Embedded in the binary (`include_bytes!`). Rejected with B.4.
3. Served from the directory on demand per request. Rejected: reads in the request path, path-resolution attack
   surface, and a UI update could be seen half-applied.

### D. How the UI calls the API (R1 checkable)

1. **A small hand-written typed client in the UI crate with a single operation table, and a native contract test
   against the committed `docs/openapi.json`** (chosen, section 7).
2. A client generated from the OpenAPI document (a generator crate or tool). Rejected: the document is OpenAPI 3.1
   from utoipa and generator support for 3.1 is uneven; generated code is large (wasm size) and brings a new tool
   or a new proc-macro tree; and the generated client would still need a hand-written layer for the CSRF header and
   the 401 redirect (task #297).
3. Sharing `wardenlens-core` or `wardenlens-api` types with the UI. Rejected: `api` depends on tokio and axum (not
   wasm targets), and `core` pulls `secrecy` and the config parser; the UI crate depends on no workspace crate, so
   the vault and secret types can never be linked into the wasm and the API is the only coupling (R1).

### E. Workspace placement and host testing

1. **`crates/wardenlens-ui` is a workspace member; its pure modules compile and test on the host; browser-only code
   is behind `cfg(target_arch = "wasm32")`** (chosen). Pro: the existing gate steps (fmt, clippy, test, doc, deny)
   cover it with no new machinery; one `Cargo.lock`. `leptos` and `web-sys` are **wasm32-only target dependencies**
   (`[target.'cfg(target_arch = "wasm32")'.dependencies]`), so the host `cargo test --workspace` never compiles
   them; they are still in `Cargo.lock` and in `cargo deny` (all targets, section 10), and the components are checked by
   the wasm32 clippy step of the gate. Con: host tests cannot cover component code, only the pure modules.
2. A separate workspace excluded from the root (like `third_party`). Rejected: its own lockfile, `cargo deny` and
   gate wiring, and the host tests would not run in `cargo test --workspace`.
3. `wasm-bindgen-test` in a browser. Rejected here: needs a webdriver and a second browser harness. Browser behaviour
   is covered by the headless-Chrome e2e of ADR 0011 (#285).

### F. Leptos version

1. **Leptos 0.8.23** (chosen): newest stable, MIT, `rust-version` 1.88 (we have 1.100), published 2026-10-31.
2. Leptos 0.9.0-rc1 (same day). Rejected: a release candidate; 0.8 to 0.9 is its own migration ticket when 0.9 is
   stable.

## Decision

**Client-side rendered Leptos 0.8 built to WebAssembly by `scripts/ui-build` (cargo plus a `wasm-bindgen-cli` pinned to
the lockfile), emitted as a flat dist directory of content-hashed files plus `manifest.json`, loaded once from
`ui.assets_dir` into memory by `serve` and served publicly with a strict CSP and security headers on every response;
the UI is a workspace crate that depends on no other workspace crate and talks to the API through one hand-written
typed client checked against `docs/openapi.json`.**

### 1. Crate `wardenlens-ui`

- Location `crates/wardenlens-ui` (the `crates/*` glob makes it a member); `[lints] workspace = true`; depends on **no
  workspace crate** (no `wardenlens-core`, no `wardenlens-api`).
- Library plus a one-line binary. `src/lib.rs` holds the pure modules; `src/main.rs` is `fn main() {
  wardenlens_ui::run() }`. `run()` mounts the app on `wasm32` and is a documented no-op on the host. The binary form
  makes `wasm-bindgen` run `main` when the module is instantiated, so the crate needs no exported
  `#[wasm_bindgen]` function. `#[wasm_bindgen] extern "C" { ... }` **binding blocks are allowed** for browser APIs that
  `web-sys` lacks, for example `ManagedMediaSource` (the iPhone Safari live-video path, section 8); they compile under the
  workspace `unsafe_code = "forbid"` (M5, measured). `#[wasm_bindgen(inline_js = ...)]` and `module = ...` are
  **banned**: they emit JS snippets, which the manifest model cannot serve and step 4 refuses.
- Pure, host-tested modules (native `cargo test`): `routes` (section table and path parsing), `layout` (the grid
  computation of the plan's "Live grid"), `format` (durations, sizes, times), `api::{ops,types,client}` (section 7).
  Browser-only modules (`web`: fetch transport, `ResizeObserver`, `MediaSource`, `WebSocket`) are
  `#[cfg(target_arch = "wasm32")]`. Pure code obeys the workspace lints (`as_conversions`, `indexing_slicing`,
  `arithmetic_side_effects` are `warn` and the gate uses `-D warnings`): layout math uses `f64::from`, `try_from` and
  checked or saturating operations. A lint suppression in code compiled on **both** targets is written
  `#[cfg_attr(target_arch = "wasm32", expect(lint, reason = "..."))]` (or the code moves into a wasm-only module): a
  plain `#[expect]` is unfulfilled on the other target and fails `-D warnings`. The crate declares **no Cargo
  features**, so `--all-features` equals the default build.
- Dependencies (exact pins in the crate; `default-features = false` wherever the crate allows it):
  `leptos 0.8.23` with the **`csr` feature only** (wasm32-only target dependency, like `web-sys`); `leptos_router 0.8.17` (wasm32-only target dependency too; the pure `routes` module uses no router types, so the host build compiles none of the Leptos crates); `wasm-bindgen =0.2.130` (exact, like
  `rustix`; the CLI version in section 2 equals it); `wasm-bindgen-futures 0.4.80`; `js-sys 0.3.107`;
  `web-sys 0.3.107` with only the feature list the code uses (reviewed in each PR, SEC-8); `serde` and `serde_json`
  (already in the tree). Not enabled, ever: `ssr`, `hydrate`, `islands`, `nonce`, `rand`, `tracing`, `spin`, every
  `server_fn` codec feature, and `#[server]` functions (A.2). `leptos_meta` is not used (we own `index.html`).
  No HTTP client crate is a **direct** dependency (`gloo-net`, `reqwest`): the transport is `web_sys` `fetch` behind a
  trait (section 7). Leptos itself enables optional crates (for example through `server_fn`'s `browser` feature),
  which the lock will show (section 10).
- Versions above are the newest stable on 2026-11-29; if the resolver needs a different `wasm-bindgen` for Leptos the
  PR for #283 changes the pin **and** the CLI version in Owner actions together.

### 2. Build: `scripts/ui-build`

A bash script (shellcheck clean, run by CI's shellcheck without `-x`), run from the repository root. Inputs: none. Output:
`target/ui/dist/` (inside the ignored `/target`). It never touches the network: it runs with `CARGO_NET_OFFLINE=true`
exported.

Steps, in order; each failure prints one line starting `ui-build:` and exits with the code shown:

| step | check or action | exit |
|---|---|---|
| 0 | `mkdir -p target/ui; exec 9>target/ui/.lock; flock -n 9`: a second concurrent run exits with `ui-build: another build is running`; the script first enters its own root by the physical path, and still treats `$PWD` and `$(pwd -P)` as two spellings, so no step depends on that; either one shorter than 5 characters aborts (`ui-build: refusing a short build directory`); a `$PWD`, `$(pwd -P)`, `$HOME` or cargo home that **starts with one of the remap targets** (`/wl-build`, `/wl-home`, `/wl-cargo`) aborts, so a remapped path can never contain its own original prefix; a `$HOME` of fewer than 5 characters (`/`, a container user's `/`) requires `CARGO_HOME` to be set (else abort: `ui-build: set CARGO_HOME`, because `$HOME/.cargo` would be a short, ambiguous prefix) and skips only the `$HOME` parts of steps 3 and 7b with one notice line | 1 |
| 1 | `d=$(rustc --print target-libdir --target wasm32-unknown-unknown)`; the test is that the **directory `$d` exists and contains a `libstd-*.rlib`** (the command exits 0 even when the target is missing, so the exit code proves nothing); else print `ui-build: the wasm32-unknown-unknown target is missing; run: rustup target add --toolchain 1.100.0 wasm32-unknown-unknown` (the channel read from `rust-toolchain.toml`). Then the **offline dependency probe**: `cargo metadata --offline --locked --format-version 1 >/dev/null` (the whole graph, no `--filter-platform`). The wasm32-only dependencies (`leptos`, `web-sys`, ...) are never fetched by host builds, and a fetch restricted to `--target wasm32-unknown-unknown` skips the host-only build-script and proc-macro dependencies the wasm build still needs (M4), so without the probe `CARGO_NET_OFFLINE=true` would fail the build step with an opaque "failed to download" error; the probe fails first with `ui-build: the dependencies are not in the cargo cache; run: cargo fetch --locked` | 3 |
| 2 | `wasm-bindgen --version` must print `wasm-bindgen X` where `X` equals the `version` of the `[[package]] name = "wasm-bindgen"` entry in `Cargo.lock` (parsed with `awk`); a missing tool or a different version prints the exact `cargo install --locked wasm-bindgen-cli --version X` command | 2 |
| 3 | `CARGO_TARGET_DIR=target/ui-wasm CARGO_ENCODED_RUSTFLAGS=<flags joined by 0x1f> cargo build -p wardenlens-ui --target wasm32-unknown-unknown --release --locked`. The flags are `--remap-path-prefix=$HOME=/wl-home`, then `--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/wl-cargo`, then `--remap-path-prefix=$(pwd -P)=/wl-build`, then, only when it differs, `--remap-path-prefix=$PWD=/wl-build` (cargo and rustc see the physical path of a checkout reached through a symlink; rustc applies the **last** matching mapping, so the most specific prefix comes last; `CARGO_HOME` defaults to `$HOME/.cargo`, so an unset variable never yields an empty prefix, which would match every path). `CARGO_ENCODED_RUSTFLAGS` is used, not `RUSTFLAGS`, so a space in `$PWD` or `$HOME` cannot split a flag. A separate target directory so these flags never invalidate the host build. If a dependency needs a `--cfg` for the wasm backend (for example `getrandom`) it is added to this one list | 1 |
| 4 | `rm -rf target/ui/dist.tmp; mkdir target/ui/dist.tmp` (so a stale tree can never leak in; this one directory is the work area of steps 4 to 8): `wasm-bindgen --target web --no-typescript --out-dir target/ui/dist.tmp --out-name wardenlens_ui target/ui-wasm/wasm32-unknown-unknown/release/wardenlens-ui.wasm` (a `[[bin]]` artefact keeps the hyphen of the package name, unlike a library's underscore) (ES-module glue, no `eval`, no inline code). **The output set is a whitelist**: exactly `wardenlens_ui.js` and `wardenlens_ui_bg.wasm`; any other entry, in particular a `snippets/` directory (which wasm-bindgen writes when a dependency ships JS snippets and which the manifest model cannot serve), fails with `ui-build: unexpected wasm-bindgen output: <names>` | 1 |
| 5 | Name the files by content: `<stem>-<h>.<ext>` where `<h>` is the first 16 lowercase hex digits of the SHA-256 of the file. Order (acyclic): wasm, glue js, fonts and icons, then the css, then `boot.js`, then `index.html`: a file is hashed after every file whose name it contains, and the css names its fonts and icons as `/assets/<name>`, filled in from placeholders as in the index template. `boot.js` is generated: `import init from "/assets/<glue name>"; await init({ module_or_path: "/assets/<wasm name>" });` and is hashed after the other two, because it contains their names; the bundle id (section 9) is computed from the other files and written into the rendered `index.html` as `<meta name="wl-bundle" ...>`; `index.html` is rendered from the committed template `crates/wardenlens-ui/index.template.html` (inside `crates/`, so it is in the Docker build context, ruling R7) and contains the names of the css and `boot.js` | 1 |
| 6 | Pre-compress `js`, `wasm`, `css`, `svg` and `html` files of at least 1024 bytes with `gzip -9 -n`, keeping the `.gz` only when it is smaller | 1 |
| 7 | Verify, then write `manifest.json` (section 4, including `openapi_sha256` of `docs/openapi.json`): (a) for every `.gz`, `gunzip -c` equals the raw file byte for byte; (b) no `.wasm` or `.js` file contains the **directory-qualified** strings `"$PWD/"`, `"$HOME/"` or `"${CARGO_HOME:-$HOME/.cargo}/"`, tested with `LC_ALL=C grep -a -F -q -e <string> <file>` (`LC_ALL=C` so that bytes that are not valid UTF-8 are not treated as encoding errors, and `-a` so the file is always searched as text: without them the result depends on grep's binary-file heuristics, and a grep that skips or short-circuits binary files would turn the check into a no-op that can never fail on a `.wasm`; the strings are built from `$(pwd -P)` as well as `$PWD`, because cargo and rustc see the physical path when the checkout is reached through a symlink, and the remap of step 3 lists both spellings when they differ; the trailing `/` and the distinctive remap targets keep `/rustc/<hash>/library/...` and a container `WORKDIR /src` from matching; the Docker UI build stage uses the distinctive `WORKDIR /wardenlens-ui-build`, never `/src`). A tooling test in #283 builds **without** the remap and asserts step 7b fails (TEST-8); (c) the caps of section 4 on the built tree in bash: the number of manifest entries (at most 64, `index.html` included and `.gz` files not counted: the same count as the loader's) and **each file against 8 MiB first**, and only then the sum, which after those two checks is at most 1 GiB (64 files and their `.gz`) and cannot overflow bash's 64-bit arithmetic; the authoritative `checked_add` sum is Rust code, `UiAssets::new`, at load and in its #288 unit test (over a cap prints the file and its size, exit 4) | 1 (4 for caps) |
| 8 | The bundle is assembled in `target/ui/dist.tmp`, which step 4 starts by removing if it exists. Replace with: `rm -rf target/ui/dist.old; [ -d target/ui/dist ] && mv target/ui/dist target/ui/dist.old; mv -T target/ui/dist.tmp target/ui/dist; rm -rf target/ui/dist.old` (`mv -T`, so the rename can never nest the new directory inside an existing `dist`). The lock of step 0 serialises runs. A reader (`serve` loads at start-up only) sees at worst a missing directory for a few microseconds, which the loader treats as "UI refused", never a half bundle; a failure in any earlier step leaves the previous `dist` untouched | 1 |

`index.html` references assets by **absolute** path (`/assets/<name>`), because client routes are nested
(`/live/<id>`) and the CSP sets `base-uri 'none'`, so `<base>` cannot be used. Pre-compression is done once at build
time so `serve` needs no compression crate. The `.gz` variant is **not** covered by the "hash equals name" rule (that
holds for the raw bytes only); its trust basis is the build (step 7a proves it decompresses to the raw file) and the
manifest `sha256` that the loader verifies, and `serve` does not decompress at load. The bundle directory is operator
owned and read-only in the image, the same trust level as the binary; a hand-edited bundle could therefore serve
different bytes to gzip clients, which is accepted. The tool pin is the lockfile: the `wasm-bindgen` crate and the CLI must be
the same version (a mismatch is a hard error in `wasm-bindgen` itself, and the script reports it earlier and
clearer). Bit-for-bit reproducibility across machines is **not** claimed.

The gate (#284) runs `scripts/gate-ui` after the workspace test step: it checks the wasm32 target (naming `rustup target
add`), then `cargo clippy -p wardenlens-ui --target wasm32-unknown-unknown --all-targets --all-features --locked -- -D
warnings`, then the native contract test (`cargo test -p wardenlens-ui --all-features --locked --test contract`), then
`scripts/ui-build`, with `CARGO_NET_OFFLINE=true` and `RUSTUP_AUTO_INSTALL=0` (so the rustup proxy never downloads a
missing target). **A missing target or tool fails the gate** with
the messages above; there is no skip switch (a skip would let a broken UI merge, the failure mode ADR-level rules
elsewhere reject: "fail, never silently skip"). The `wasm32-unknown-unknown` target is listed in `rust-toolchain.toml`
(#283), **after** the Owner actions are done on every host that builds offline (see "Owner actions": the ordering
is load-bearing).

### 3. Bundle contents and size budget

Files: `index.html`, `boot-<h>.js`, `wardenlens_ui-<h>.js`, `wardenlens_ui_bg-<h>.wasm`, `app-<h>.css`, and static
icons or fonts, all in one flat directory. **Their sources live under `crates/wardenlens-ui/`** (`style/app.css` today; `icons/` and
`fonts/` when there are any), because the Docker UI stage copies `crates/` but not `docs/` or `scripts/` (ruling R7). A source is named
`<stem>.<ext>` with a stem of `[a-z0-9_]+`, so a font is `inter_regular.woff2`, not `Inter-Regular.woff2`: the hyphen separates the
hash (section 4), and step 7 refuses any other name. The UI ships no font or icon file today (`app.css` uses `system-ui`).

No inline script, no inline style, no `style=` attribute, no `on*=` attribute, no `javascript:` URL, no `<base>` in
`index.html`: a native unit test over the generated `index.html` asserts each (#283). The wasm size was not measured
for this ADR (see "Measurements"); #283 records the real raw and gzip sizes in its PR and sets the build's warning
budget to 1.5 times the measured size. Until then only the hard caps of section 4 apply.

**No JavaScript is authored or bundled (ruling R8).** The live and clip player is Rust code using `web-sys`
(`MediaSource`, `SourceBuffer`, `WebSocket`, `fetch`) inside the wasm; the only JavaScript in the bundle is the
wasm-bindgen glue and the generated `boot.js`. There is no JS toolchain, bundler or hand-written module, and the
step 4 whitelist refuses `snippets/`. A native test fails if the crate directory contains a hand-written `.js` file
(the e2e harness's throwaway JS test page lives in the e2e crate and never ships). The `web-sys` feature list therefore
includes the media and socket types the player needs; the list is reviewed in the PR that adds the player.

### 4. Manifest and caps (the exact schema `UiAssets` and the loader share)

`manifest.json`, UTF-8, at most **65,536 bytes**, strict parse (unknown field, wrong type or duplicate name = error):

```json
{
  "schema": 1,
  "index": "index.html",
  "openapi_sha256": "<64 hex>",
  "files": [
    { "name": "index.html", "size": 612, "sha256": "<64 lowercase hex>" },
    { "name": "app-0123456789abcdef.css", "size": 4096, "sha256": "<64 hex>",
      "gzip": { "size": 900, "sha256": "<64 hex>" } }
  ]
}
```

- `schema` must be `1`. `index` must be the string `index.html` and name exactly one entry. `openapi_sha256` is the
  SHA-256 of the committed `docs/openapi.json` the UI was built and contract-tested against. At start-up `serve`
  compares it with the SHA-256 of the canonical serialisation of its own served document (the same function the
  snapshot test of #280/#334 uses; today it lives in `tests/openapi_snapshot.rs`, so #288 first moves it into library
  code of `wardenlens-api`, without panics, as a follow-up of #280) and, on a difference, logs **one warning** ("UI built against another API
  version") and serves anyway; a stale UI is a fault to see, not a reason to stop.
- `name`: a flat file name, at most 96 bytes, matching `^[a-z0-9_]+-[0-9a-f]{16}\.(js|wasm|css|svg|png|ico|woff2)$`,
  except the index entry whose name is exactly `index.html`. No `/`, no `.`-only segment, no upper case, no NUL.
- For a hashed name the 16 hex digits must equal the first 16 digits of the entry's `sha256` (so `immutable`
  caching is true by construction for the raw file). Loading verifies `size` and `sha256` of every file read; a mismatch refuses the
  whole bundle.
- `gzip`, when present, describes the file `<name>.gz` in the same directory; present only for the compressible types
  of build step 6. The loader requires the `.gz` file exactly when `gzip` is present and verifies its `size` and
  `sha256`; it is **not** content-tied to the raw file at load (see section 2, after the table).
- **Caps (SEC-2), enforced by `UiAssets::new` (pure, api crate) and by the loader before reading:** manifest 64 KiB;
  at most **64** entries; each file (raw or gzip) at most **8 MiB** (8,388,608 bytes), **checked per entry from the
  manifest `size` fields before anything is summed or read**; the sum of every loaded byte (raw plus gzip) at most
  **32 MiB** (33,554,432 bytes), summed with `checked_add` so a hostile manifest cannot overflow it. Over any cap: the bundle is refused (section 6), never
  truncated.
- Content types come from a fixed server-side table keyed by extension, never from the manifest: `html`
  `text/html; charset=utf-8`; `js` `text/javascript; charset=utf-8`; `wasm` `application/wasm` (required by
  `WebAssembly.instantiateStreaming`; the measured policy relies on it); `css` `text/css; charset=utf-8`; `svg`
  `image/svg+xml`; `png` `image/png`; `ico` `image/vnd.microsoft.icon`; `woff2` `font/woff2`. An extension not in the
  table is refused at load.

### 5. Serving rules (task #288) and the loader (task #289)

Routing, evaluated on the raw request path (never decoded) **before any `?`**, `GET` and `HEAD` only (other methods on
these paths get `405` with `Allow: GET, HEAD`, but **only** when the path is an existing asset, `/`, or a pass-listed
client route while a UI is loaded; every other path, and every non-`/api/` path when no UI is loaded, is `404`
whatever the method); a `405` on a UI path also carries `Cache-Control: no-store`. A query string is ignored for matching and never echoed: `/assets/x?v=1`
is the same entry as `/assets/x`, and `/login?next=/live` is the `/login` client route. When no UI is loaded
(`ui.assets_dir` unset, or the bundle was refused at start-up, section 6) **every path outside `/api/` returns `404`
with the headers below, `/` included**; every `404` outside `/api/` also carries `Cache-Control: no-store`, so a
cached 404 cannot outlive the UI being installed; `/api/` is unchanged, and `GET /api/v1/health` reports the state (below).

| path | response |
|---|---|
| `/api/` prefix (exactly `/api/`, case sensitive) | the existing API, unchanged: bearer token required, unknown API path `401` without a token and `404` with one (ADR 0004 section 9) |
| `/assets/<name>` where `<name>` is a manifest entry other than the index | `200`, the file; `Cache-Control: public, max-age=31536000, immutable` |
| `/` and a **client route** | `200`, `index.html`; `Cache-Control: no-store` |
| everything else (including `/assets/index.html`, `/index.html`, `..`, `%`-encoded forms, trailing-slash variants, NUL, and every non-`/api/` path when no UI is loaded) | `404` |

- **Client-route pass-list (SEC-10), one source of truth.** The path is `/<root>` or `/<root>/<a>` or
  `/<root>/<a>/<b>` where `<root>` is a line of the committed file **`crates/wardenlens-api/ui-routes.txt`** (UTF-8, LF, one lowercase
  root per line, sorted, no blank lines, each matching `^[a-z]{1,16}$`, and never `api` or `assets`, which are server
  prefixes; initially `archive`, `cameras`, `live`, `login`, `recent`, `settings`), and
  each `<a>`, `<b>` matches `^[A-Za-z0-9._~:+-]{1,64}$` (`:` and `+` admit RFC 3339 times) and is not `.` or `..`.
  Anything containing `%`, `\`, a NUL, `//` or a trailing `/` fails. Both crates test against the same file: the api
  crate embeds it with `include_str!` for its constant and a native test asserts the constant equals the file's lines;
  the UI crate's native test (`CARGO_MANIFEST_DIR/../wardenlens-api/ui-routes.txt`) asserts its section table's roots equal
  the file's lines, so a root added on one side fails a native test, not only the e2e deep-link test of #285. The api-side test also checks
  the file itself: sorted, lowercase, no blank line, root pattern, neither forbidden root. The file lives under `crates/`
  because the api crate embeds it and the Docker build context admits only `crates/`, `cameras/` and `third_party/` as source
  directories (ruling R5; a file under `docs/` would break the image build). The same
  segment pattern is the only accepted shape of an API path parameter in the client (section 7).
- **The camera in the Archive address (tasks #780, #789).** `/archive/<id>` is the Archive page on camera `<id>`; `/archive`
  names no camera. The page follows its address: a history step or a link between two of these addresses changes the camera
  without a remount. **Which camera is shown, first match wins, and only a camera of the camera list can win:**
  1. the camera left **at this very address**: opening the recorded player leaves the camera, the day, the scroll and the
     address it was opened from (`archive_open::Return` in `ArchiveMemory`), and all of it applies only when the page is next
     mounted at exactly that address; left at any other address it is dropped;
  2. the camera the address names;
  3. the first camera of the list.

  The rule is one pure function, `archive_open::camera_at`. An address that names no camera of the list (an unknown id, or a second
  segment, which has no meaning yet) shows the first camera **and** the notice "Camera not found", with the name of the camera
  shown instead; the address stays as it is, so a reload says the same.
  *An id in the address is untrusted.* It must be one segment of the pattern above (at most 64 bytes). A `%` is never part of
  one, so there is nothing to decode: an escaped form is a `404` from the server and "Page not found" in the client, and is
  never decoded into an id. It is compared with the camera list before anything is asked for, so an unknown one never reaches
  an API request, and a well-formed one is repeated in the notice as a text node only.
  *Picking a camera* in the menu **replaces** the address with `/archive/<id>` (`replaceState`); it does not push. A menu
  driven with the arrow keys changes at every key, and a push would make each one a step that Back has to undo; so Back leaves the
  page at once, and a reload keeps the camera. The cost: Back does not return to the camera looked at before. The day, the selection
  and the scroll are not in the address (the day is #593): a change of address keeps the day, as a pick does, and a reload starts
  at today. The answer to a listing asked for the previous camera is dropped (`Feed::seq`).
- The UI paths and assets are **public** (no token, no cookie): they contain no data. This narrows the statement in
  ADR 0004 section 9 "Unauthenticated endpoints" (only health) and "unknown paths require a token": non-`/api/` paths
  never require authentication and unknown ones are `404`. Back-reference added there. The exact ADR 0004 sentences
  narrowed: "Only `GET /api/v1/health` (#60): `200` with the body `{"status":"ok"}`. There is no version, build or camera
  data in it. [...] Everything else, including `GET /api/v1/openapi.json`, requires a valid token". The UI routes are **not**
  part of the OpenAPI document (they are not API; the OpenAPI snapshot test keeps listing `/api/v1/...` only).
- **Health reports the UI state.** The health body becomes `{"status":"ok","ui":"served"|"absent"|"refused"}`:
  `absent` = `ui.assets_dir` unset, `refused` = set but the bundle was refused at load, `served` = loaded. A fixed
  three-value vocabulary, no path or reason; it is a **deliberate narrowing** of the ADR 0004 statement that the health
  body carries nothing but `status` (one fixed-vocabulary field, no version or build), and the only change to that body; #288 updates
  `docs/openapi.json` with it.
- **Content encoding.** If the entry has a `gzip` variant and the request's `Accept-Encoding` lists `gzip` (or `x-gzip`) **or `*`**, tokens compared case-insensitively,
  with a non-zero quality (an explicit `gzip;q=0` wins over `*`), serve the variant with `Content-Encoding: gzip`; every response of an entry that has a variant
  carries `Vary: Accept-Encoding`. `Content-Length` is always set. No `Range`, no `ETag` (hashed names and a tiny
  `index.html`). The `Accept-Encoding` parse is a pure function with a table test.
- **Headers on every response of the router**, UI and API alike (200, 3xx, 4xx, 5xx, 408, 413, streamed bodies and the
  `101` upgrade), applied by one outermost layer with *overriding* semantics so no handler can weaken them (the
  existing layer order of `lib.rs` is otherwise unchanged; the layer is `tower-http` `SetResponseHeaderLayer`, which
  needs only the `set-header` feature of the crate already in the tree, no new crate):

  ```
  Content-Security-Policy: default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob: data:; media-src blob:; connect-src 'self'; font-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'
  X-Content-Type-Options: nosniff
  Referrer-Policy: no-referrer
  Cross-Origin-Opener-Policy: same-origin
  Cross-Origin-Resource-Policy: same-origin
  Strict-Transport-Security: max-age=86400
  ```

  > Amended by ADR 0009 section 8.7: the HSTS value and when it is sent are owned there. The default `max-age` is the 86400 shown
  > above, but it is configurable (`api.hsts_max_age_secs`, 0 to 31536000) and the header is **never sent when the request's host is
  > `localhost`, a `*.localhost` name or a loopback literal**; this fixed line defers to ADR 0009.
  >
  > Amended by ADR 0022 (#948): one more header, `Permissions-Policy: microphone=(self)`, comes with the talk function (ADR 0022 section 9).

  `Strict-Transport-Security` and the cookie `Secure` flag are keyed on the **scheme of the browser-facing public origin,
  not on the listener** (ruling R6, owned by ADR 0009): they apply when an `https` origin is configured (an `https`
  entry in the public origins or `api.allowed_origins`) or the listener itself is TLS, and never merely because the
  listener is or is not loopback. Behind a TLS-terminating proxy such as `tailscale serve` the listener is plain
  loopback while the browser sees `https`; `tailscaled` does not add HSTS, so Wardenlens must, and the cookie must be
  `Secure`. On a plain loopback origin (`http://localhost`, no https origin configured) neither is sent. `max-age`
  defaults to **86400** (one day; a household certificate that is rotated or replaced must not lock clients out for a
  year); no `includeSubDomains` and no `preload` (a household host name must not pin its siblings). HSTS is per host,
  not per port: it also applies to every other port of that host name, which is intended and stated. HSTS sent on a
  plain-HTTP loopback response (the proxy case: https origin configured, listener plain) is harmless: browsers ignore
  `Strict-Transport-Security` received over plain HTTP, and the proxy forwards the header to the https client.

  and, on **every response under `/api/`** (success, error, streamed), `Cache-Control: no-store` (overriding, applied
  by the same layer on the API subtree; the UI's own `Cache-Control` of the table above is not touched). "Every response"
  means every response the router's service produces. Responses that hyper itself writes before the router sees a
  request (a malformed request `400`, `414`, `431`, `505`) carry none of these headers: they have empty bodies and are
  not documents, a stated and tested boundary (#288 asserts one such response exactly, so the boundary cannot move
  unnoticed). `Cross-Origin-Resource-Policy` is not in the CSP; it stops other origins embedding our responses.
- **Connection-level time bounds belong to the accept loop (#344), not to this crate (controller ruling R3).** A
  body-level timeout in the api crate cannot free a permit: hyper stops polling a response body while a flush is pending,
  so a client with a zero TCP window holds the connection permit (one of 256) forever. The bounds are therefore
  enforced in `wiring/http.rs` for both HTTP/1 and HTTP/2, owned by #344: a **write stall of 10 s** (a write pending
  longer fails the connection); an **HTTP/2 idle limit of 30 s** (no open stream for 30 s: `GOAWAY`, then close; the
  HTTP/1-only `header_read_timeout` does not cover h2, which becomes available off localhost with TLS); the **HTTP/1
  keep-alive idle of 10 s** unchanged; and a **total deadline of 120 s for public asset responses** (8 MiB in 120 s is
  about 560 kbit/s), applied through a deadline handle that the asset handler starts via a request extension; when the total deadline
  expires, ruling R9 applies: hyper 1.12 stops polling a body while a chunk waits for HTTP/2 stream capacity, so no
  per-stream reset from the application can be relied on, and the deadline aborts the **whole connection** through
  #344's per-connection abort handle (`GOAWAY`, then a hard close after 1 s; on HTTP/1 the same handle closes the
  connection) and the client reconnects. On HTTP/2 the browser carries all its requests to the server on one connection, so
  this abort also ends every live tile on it, other tabs' included; a tile counts that as `source_lost` and reconnects (ADR
  0008 section 4). Accepted: it takes an asset that is slower than 120 s, and assets are cached for a year after the first load.
  The deadline's guard rides in the response body (#737), and the body is served as
  16 KiB chunks (`Bytes::split_to`, no copy; `Content-Length` and `size_hint` stay exact) that report the end of the stream
  only after the last chunk: a single-frame body is dropped by hyper as soon as it has taken its only chunk into its write
  buffer, so the guard would end long before a slow reader had the bytes. **What the 120 s covers, exactly:** delivery up to
  the last chunk handed to hyper. The **tail** behind that point sits in hyper's buffers and is not under the 120 s: on
  HTTP/1 its write buffer (hyper's default maximum, about 408 KiB), on HTTP/2 its send buffer (`max_send_buf_size`, 400 KiB,
  and in practice what the client's stream window lets through) plus the last 16 KiB chunk. The tail is bounded by the write
  stall (10 s per pending write) and the h2 keep-alive and idle bounds of ADR 0008 section 4; the window-drip residual
  stated there (about 30 s times the tail's bytes) applies to it. Largest asset at the time of writing, the UI wasm: 2.38
  MB raw, 0.70 MB gzip; the 120 s total is met at about 160 kbit/s for the raw file and about 47 kbit/s for the gzip. The
  first-HEADERS deadline of ADR 0008 section 4 is part of the same set. Live,
  upgraded and download responses are exempt from the 120 s total but **not** from the write stall. The api crate holds
  none of these timers. The existing recordings `download_idle` has the same body-level gap; it is tracked in its own bug
  ticket, not here. Test (#288, over a real socket through the accept loop, with the limits shrunk): a client that
  reads nothing and a client that reads one byte per interval are both closed and the permit is released (a further
  client is accepted while others were holding the cap). Residual, accepted: 256 reconnecting slow clients can still
  deny the API (ADR 0004 section 9); each hold is bounded.
- **WebSocket `Origin` (owned by ADR 0009, ruling R1).** `SameSite=Strict` is per **site**, not per origin, so another
  port or scheme on the same host carries the cookie and the `Origin` header must be checked. ADR 0009 owns the rule and
  its keys (the allowed set is the configured public origin of each TLS listener plus `api.allowed_origins`, which covers
  a loopback TLS-terminating proxy); comparison is on (scheme, ASCII-lowercased host, effective port) and never on the
  request `Host` header alone, because of DNS rebinding. When `Origin` is present it must be in the set;
  cookie-authenticated WebSocket upgrades require it, bearer clients may omit it. This ADR restates no other rule; the
  downstream table carries the test (a foreign-port origin on the same host is refused).

  Why each CSP part (all checked in "Measurements" unless noted): `'wasm-unsafe-eval'` is required to compile
  WebAssembly and does **not** permit `eval` or `new Function` (both stayed blocked); `connect-src 'self'` admits the
  same-origin API and the same-origin WebSocket, which off localhost is `wss` on the same origin (`'self'` matches the
  `wss` scheme of the page's own host; M1 measured `ws` on a loopback origin, `wss` was not run, see risk 5); `media-src blob:` admits a `MediaSource` object URL only: the UI never uses `<video src>` or `<img src>` with a
  cookie-authenticated URL (ADR 0008 forbids cookie media URLs); live video on both transports and recordings are
  fetched by script (`fetch` or WebSocket) and played through `MediaSource` or `Blob` (controller ruling R2).
  M1 measured `media-src 'self' blob:`, a superset; the MSE probe used a `blob:` URL, which both admit, and
  the narrower value was not run separately; `img-src blob: data:` admits snapshot blobs; there is no
  `unsafe-inline` for script or style.
- **UI rules that the CSP imposes.** (a) Static styling lives in `app-<h>.css`. (b) Dynamic styling is done through the
  CSSOM (`element.style.setProperty`, or CSS custom properties set on the root element), **never** with a `style=`
  attribute or `setAttribute("style", ...)`: measured, the attribute form is blocked and ignored. (c) No
  `eval`/`Function`/string timers. (d) The e2e harness (#285) fails any test during which the page fires a
  `securitypolicyviolation` event. How Leptos 0.8 emits `style=` and `style:prop=` is **not** verified here (it is not in
  the lock); rule (d) is the net.
- **Loader (#289, in `serve`).** Reads `ui.assets_dir` (optional absolute path; section 6) through `RootDir`
  (`openat2` with `RESOLVE_BENEATH`, no symlinks, regular files only, SEC-4; `ui.assets_dir` itself must not be a
  symlink either, which is why `scripts/ui-build` swaps directories by rename and not by symlink), reads `manifest.json` (cap 64 KiB),
  validates it as section 4, reads each file through `take(size + 1)` with `size` from the manifest (already checked against 8 MiB), and **more bytes than `size` refuses the bundle** (SEC-2), verifies size and SHA-256
  (the `sha2` crate is already a dependency of the api crate; the hashing happens inside `UiAssets::new`, so the cli needs
  no new dependency), and hands `UiAssets` (immutable, `Bytes`-backed) to the router. Any failure logs **one** error
  line (a fixed reason code and counts; no path, name or file content from the directory, SEC-6) and `serve` runs
  **without a UI** (the "no UI" behaviour of the routing paragraph: `404` outside `/api/`, health says `refused`):
  recording and the API never stop. A success logs one info line (entry count, total bytes).
  The files are served by cloning `Bytes` (no copy per request).

### 6. Configuration and deployment (task #287, #289)

- New section `[ui]`, one key: `assets_dir`, optional absolute canonical path (the path rules of the other keys: no
  `..`, no `//`, no trailing slash), **must not equal or lie inside either storage root, the database directory or the
  secrets directory**. Unset means the UI is disabled (one info line at start-up, health `"ui":"absent"`); there is no
  built-in default path.
- `docs/config.docker.toml` sets `assets_dir = "/usr/local/share/wardenlens/ui"` and the image carries the bundle
  there as its own read-only layer (the runtime stage copies the dist directory from a UI build stage, next to
  `/usr/local/bin/wardenlens`). The UI build stage has `WORKDIR /wardenlens-ui-build` (never `/src`), installs the wasm
  target and the pinned `wasm-bindgen-cli`, runs plain `cargo fetch --locked` (all targets, ruling R7; network is
  available during an image build; the gate is not an image build) and then `scripts/ui-build`. **Build inputs (ruling
  R7, amended 2026-11-29):** the stage copies the **same workspace inputs as the builder stage**, `crates/`, `cameras/`,
  `third_party/` (the root `Cargo.toml` `[patch.crates-io]` points at `third_party/retina`, so every cargo command fails
  without it, M4), `Cargo.*` and `rust-toolchain.toml`, plus `scripts/ui-build` and `docs/openapi.json`.
  Because `.dockerignore` excludes `docs/` and `scripts/`, it admits exactly those two files with negated patterns
  (`!scripts/ui-build`, `!docs/openapi.json`) and a comment giving the reason; #289 owns both edits. The native stage keeps building only
  `-p wardenlens-cli`, so the image's server build never compiles Leptos.
- A development run points `ui.assets_dir` at the **absolute** path of `target/ui/dist` (for example `/work/wardenlens/target/ui/dist`; a relative path is refused, section 6); updating the UI needs a restart of `serve`.
- `service.environment` (#287) reaches the UI through the session response, not through the bundle, so one bundle
  serves production and staging.

### 7. API client and the R1 contract test

- `src/api/ops.rs` holds the **single operation table**: `pub const OPS: &[Op]` with
  `Op { id, kind: Http(method) | Ws, path, path_params: &[&str], query: &[QueryParam { name, kind, required }],
  request: Option<&'static str>, response: Option<&'static str> }`, where `request` and `response` are **OpenAPI
  component schema names** (`#/components/schemas/<name>`) and `path` is the template exactly as in the OpenAPI
  document (e.g. `/api/v1/cameras/{id}`). A client method takes `&Op`; the string `"/api/` appears **nowhere else**
  in the crate sources (guard below), which is also the R1 guard against a UI-only call.
- `src/api/types.rs`: request and response types declared by one declarative macro that expands to the `serde` struct
  **and** `const SCHEMA: &str` plus `const FIELDS: &[Field { name, kind, required }]` from the same tokens, so the
  declared fields cannot drift from the struct. `kind` is one of `String`, `Integer`, `Number`, `Boolean`, `Array`,
  `Object` or `Enum(&[&str])`; `Option<T>` fields are `required: false`.
- `src/api/client.rs`: `pub(crate) trait Transport { async fn send(&self, req: Request) -> Result<Response, TransportError> }`
  (declared `pub` with `-> impl Future` instead of `async fn`; amended by #283: a crate-private trait and client are unused on the host, where the app that uses them is not compiled, so `dead_code` fails `-D warnings`, and a public `Client<T: Transport>` over a private trait trips `private_bounds`; the `-> impl Future` form avoids the `async_fn_in_trait` lint that motivated crate-private) with a `fetch` implementation (wasm only, same-origin, `credentials: "same-origin"`, no `mode: cors`) and an in-test
  fake. The client builds URLs from `Op` plus path parameters that must match the pass-list segment pattern of section 5
  (`^[A-Za-z0-9._~:+-]{1,64}$`) and not be `.` or `..`; **anything else is refused before a URL exists** (so `%`,
  `/`, `\`, NUL and every `%2e` form are impossible). Table test rows (each must be refused): empty, `.`, `..`,
  `%2e`, `%2E`, `%2e%2e`, `.%2e`, `%2e.`, `a/b`, `a%2Fb`, `a\b`, a NUL, 65 characters; accepted rows: `reolink-1`,
  `2026-11-29T10:00:00+02:00`. The client percent-encodes every **query value** (reserved characters, space and
  non-ASCII; table rows: `a+b` becomes `a%2Bb`, `a&b=c` becomes `a%26b%3Dc`, `a b` becomes `a%20b`, `é` becomes `%C3%A9`)
  and takes query **names** only from `Op`. The client caps a response body at 4 MiB (error,
  not truncation), decodes JSON with `serde_json`, and maps `401` to one `Unauthenticated` result the app turns into
  the login redirect (#297). The CSRF header (name and token source defined by ADR 0009) is attached in this one
  place to **every** request the client makes, `GET` and `HEAD` included (ruling R2): the server requires it on unsafe
  methods and on the cookie-authenticated media GETs listed in ADR 0008 section 6, and a client that always sends it
  needs no per-route list. #297 tests the client attaching it on every method and the server requiring it on that set.
- **Contract test (native, `crates/wardenlens-ui/tests/contract.rs`, task #283).** The spec is read at test time from
  `Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/openapi.json")` (not `include_str!` with a relative path,
  which depends on where the file sits). A small resolver handles `$ref` to `#/components/schemas/<name>`, `allOf`
  (properties and `required` merged), `oneOf`/`anyOf` (a field must exist in at least one branch and is required
  only if required in all) and OpenAPI 3.1 nullability, both `type: [T, "null"]` and `oneOf: [{type: "null"}, ...]`.
  **An unresolvable `$ref` or an unsupported schema keyword fails the test** (fail closed). Checks, for every `Op`:
  1. `paths[path][method]` exists (for `Ws`, `GET` exists and its path starts with `/api/v1/`);
  2. `path_params` equals the `{...}` names of the template and each is declared `in: path` by the operation;
  3. every `QueryParam` is declared `in: query` with a compatible kind and `required` no weaker than the spec, and
     **every spec-required query parameter appears in the `Op`**;
  4. `request`: the operation's `requestBody` `application/json` schema is `$ref` to exactly that name, a type with
     that `SCHEMA` exists, every one of its fields exists in the (resolved) properties with a compatible kind, and
     every spec-required property is a field of the type;
  5. `response`: the success response (`200`, or the one documented `2xx`) `application/json` schema is `$ref` to
     exactly that name (an array of it is written `Vec` in the macro and checked against `items`), a type with that
     `SCHEMA` exists, every field exists with a compatible kind, and a non-`Option` field is in the schema's
     `required` list and is not nullable;
  6. enums: a response enum must accept every string of the spec's `enum` (spec values are a subset of the client's);
     a request enum may send only values the spec lists (the client's are a subset of the spec's);
  7. `Ws` ops: the UI's WebSocket message types are validated against **the schema file each owning ADR commits** (ADR 0007 for the event messages, ADR 0008 for the
     video socket's text messages; this ADR names no directory), **not** against OpenAPI components (ruling R4). Each message type declares the schema file and the
     definition name it mirrors; the test loads the file at test time (same resolver rules as above, fail closed) and
     checks field existence, kinds, `required` and enums as in 5 and 6 (the server sends, the client decodes). A `Ws` op without
     a declared schema file cannot be added. Not built yet: the test refuses every `Ws` op, so the two sockets are `Http(GET)`
     rows without a type, and nothing compares their message types with the files.

  **Keywords and `$ref` roots, by kind of schema.** A keyword outside its row fails the test, so a schema cannot grow a
  constraint that the test silently skips. *Read* takes part in the checks; *ignored* is known and has no effect, because it
  documents, or narrows a value and not its shape (a request that breaks such a limit gets the server's `400`).

  | schema | `$ref` root | read | ignored |
  |---|---|---|---|
  | OpenAPI (checks 1 to 6) | `#/components/schemas/<name>` | `$ref`, `type`, `properties`, `required`, `items`, `enum`, `allOf`, `oneOf`, `anyOf`, `format` and `minimum` (the width and sign of an integer), `minItems` and `maxItems` (refused in a request) | `description`, `title`, `example`, `deprecated`, `default`, `maximum`, `minLength`, `maxLength`, `pattern`, `additionalProperties` |
  | WebSocket schema file (check 7) | `#/$defs/<name>` | `$ref`, `$defs`, `type`, `properties`, `required`, `items`, `enum`, `const` (an enum of one value), `oneOf` (at the root only: the list of messages), `minimum` and `maximum` (the range of an integer, as these files have no `format`; without a `maximum` it is an `int64`) | `$schema`, `$id`, `description`, `title`, `minLength`, `maxLength`, `minItems`, `maxItems`, `pattern`, `additionalProperties` |

  A `<name>` is one segment; a `$ref` to the other kind's root, to a deeper path or to another file is unresolvable. `const` and
  `$defs` stay refused in the OpenAPI document, which uses neither. The WebSocket row is the list that the server's own
  test of the files accepts (`events_ws/tests.rs`), so a new keyword has to be added on both sides.
  Fabricated-input tests (TEST-8) make each check fail: a made-up path, method, path-param name, query parameter,
  request field, response field, wrong kind, a non-nullable field over a nullable spec property, a response type name
  that differs from the `$ref`, an enum value the spec lacks, an unresolvable `$ref`, an unsupported
  keyword (for check 7 also `format` and a `$ref` to `#/components/schemas/`).
- **Source scan (R1 guard).** A native test **walks `CARGO_MANIFEST_DIR` recursively with `std::fs`** (excluding
  `target/` and `tests/`), reads every `.rs`, `.html`, `.css` and `.js` file, and fails if the text `"/api/` or
  `/api/v1` occurs in any file other than `src/api/ops.rs` (and the test's own file). It asserts the walk found at
  least the crate's known files (`src/lib.rs`, `src/api/ops.rs`), so an empty or truncated walk cannot pass. It does
  not depend on a hand-kept file list. It catches **accidents, not deliberate evasion** (a path built from pieces
  passes it); the contract test and review are the other layers.
  A change of `docs/openapi.json` (blessed in `wardenlens-api`, #280) that removes or retypes something the UI uses
  fails these tests in the same `cargo test --workspace`, so R1 is enforced by the gate and not by review.
- WebSocket and streaming endpoints use the same `Op` table (kind `Ws`); the shared WebSocket envelope is ADR 0007
  section 9's and the video framing is ADR 0008's, not this ADR's.

### 8. Facts the WebSocket, live-video and auth ADRs must carry

Ownership (controller ruling 2026-11-29, ADR 0007 section 9): **ADR 0007 section 9 owns the shared
WebSocket plumbing**: the axum `ws` dependency, `serve_connection_with_upgrades` in the accept loop, the connection
permit hand-off and shutdown of upgraded connections. **ADR 0008 owns only the video route, its framing and limits.**
This ADR owns neither; it supplies the measurement and the requirements below as input.

- **The accept loop cannot upgrade today (input to ADR 0007).** `wiring/http.rs` calls `serve_connection`; hyper-util
  0.1.21 (`auto::Builder`) has a separate `serve_connection_with_upgrades` (M2), and an HTTP/1 WebSocket upgrade does not
  work on the former; the upgradeable connection implements `GracefulConnection`, so `GracefulShutdown::watch` accepts
  it (read in the vendored source, not run). hyper 1.12's `UpgradeableConnection` **resolves at the `101` upgrade**, so
  an upgraded WebSocket does **not** hold its connection-semaphore permit (cap 256) unless the permit is moved into the
  `on_upgrade` task; that hand-off is ADR 0007 section 9's, and it also decides the cap on WebSocket sessions. After the
  `101` the session is outside the 64-in-flight and 30 s limits. The accept loop is TLS off localhost (ADR 0009,
  rustls, HTTP/2 available there), so ADR 0007's upgrade handling must cover the TLS stream and, if HTTP/2 is offered,
  its WebSocket form (RFC 8441) or refuse it; that choice is theirs.
- **Requirement on every WebSocket upgrade handler:** apply the R1 `Origin` rule of ADR 0009 (section 5); this ADR states no other rule.
- **Cookie scope for the UI** is decided in ADR 0009; the UI assumes only: same origin, an `HttpOnly` session cookie
  (not readable by script) that is `Secure` whenever the browser-facing origin is https (ruling R6, section 5: keyed on the
  origin's scheme, not on the listener, so `tailscale serve` in front of a loopback listener works; there is no
  plain-HTTP login off localhost), a session bootstrap `GET /api/v1/session`, and no token or password in web storage (#297).
- **`SameSite=Strict` is per site**, so it does not replace the `Origin` check above.
- **iPhone Safari** exposes `MediaSource` only as `ManagedMediaSource` on recent iOS versions (not verified here). The
  UI reaches it through a `#[wasm_bindgen] extern "C"` binding block in the wasm (section 1), since `web-sys` may lack
  it; feature detection picks `MediaSource` or `ManagedMediaSource`. ADR 0008 must confirm the phone path before the
  WebSocket transport is declared supported on phones.

### 9. What the UI needs from authentication (interface only)

The UI never stores a credential. Login posts the form to the API and relies on the cookie; `401` anywhere returns to
`/login` and remembers the requested route; the remembered return route is stored and used **only if it passes the
client-route pass-list of section 5** (the same file-driven check, query string dropped) **and its root is not
`login`** (a return to the login page would loop), otherwise login lands on `/live`, so a crafted `?next=` can never redirect off-site (no open redirect; table-tested in #297). The environment
badge comes from the session response. Mutating requests
carry the CSRF header, as does every other request (section 7).

**Stale tab (bundle id).** A tab that stays open across a UI update would run the old wasm against the new API. Every
bundle has a **bundle id**: the first 16 hex digits of the SHA-256 of the text lines `<name> <sha256>\n` of all manifest
files except `index.html` (the id is written into it), **sorted byte-wise by name**. `scripts/ui-build` (`LC_ALL=C sort`) and
`UiAssets` each sort for themselves: an order taken from a locale or from the manifest could give one bundle two ids,
and then every tab reloads once and shows the banner for ever.

- **Server.** Step 5 writes the id into `index.html` as `<meta name="wl-bundle" content="<id>">`. `UiAssets::new` computes it
  and **refuses the bundle unless the raw `index.html` contains `<meta name="wl-bundle" content="` exactly once, followed by that
  id and `">`** (a byte search, no HTML parser; no tag and two tags are refusals too). The file hashes cannot show this
  fault: they only prove that the index is the one the manifest lists. The session bootstrap response (ADR 0009 section 6.4)
  carries the id as `ui_bundle`.
- **Client.** It compares its own tag with the `ui_bundle` of **every bootstrap body it reads**: at page load, at the login that
  follows a `401`, and at each re-fetch or re-check of the session. It also reads `GET /api/v1/session` again at **every `hello`
  of the event WebSocket, the first included**: a new UI needs a restart of `serve`, which drops that socket, so the
  reconnect is the first sign of an update; and the first `hello` can come long after the page load, when a tab opened on Archive goes
  to Live. The cost is one small request per connection and tab: one more at a page load with the socket, and one per open tab after a
  restart, spread by the jitter of the reconnects. A `null` id (no UI loaded) is not compared. A page without that socket (Archive,
  Settings) learns of the update at its next bootstrap body. A failed read says nothing.
- **On a different id** the client reloads the page or shows a "reload required" banner with a button. The first row that fits decides:

  | the document | action |
  |---|---|
  | plays a recording or has an open form (a live tile does not count: the restart of `serve` cut it anyway, and a wall display has nobody to press a button) | banner: it asks and never reloads by itself (#927) |
  | was not made by a reload (`performance` navigation type) | reloads |
  | was made by a reload, and no answer has matched its tag yet | banner: the reload did not help |
  | was made by a reload, an answer has matched, and it is at least 10 minutes old | reloads: this is a later update |
  | the same, but younger | banner, and it reads the session again when it is 10 minutes old |

  The banner goes when an answer matches again. **It cannot loop:** the first automatic reload makes a document of type `reload`, and
  such a document reloads itself only after 10 minutes and one match. No web storage is used.
- **The cases.** *Two updates and a wall display:* on Live or Recent it reloads at the first, and at the second too (after 10 minutes at the latest);
  the grid is in the preferences of the user, so it comes back as it was. *F5 before an update:* the document is of
  type `reload` but its ids matched, so the update reloads it. *A tab opened on Archive:* the first `hello` on Live finds the difference, and the page reloads. *The server goes back to the old version:* that is a different id like any other; the page reloads and gets the old bundle.
  *Two servers with different bundles behind one address* (not a supported set-up: one process owns the index): the answers alternate, and
  a tab reloads itself at most once per 10 minutes after the first time; the banner comes and goes.
- **Shared test vector.** Inputs of `scripts/ui-build`: a `wardenlens_ui_bg.wasm` of the 8 bytes `\0asm\x01\0\0\0`, a
  `wardenlens_ui.js` of `export default function init() {}\n` and an `app.css` of `body{}\n`; `boot.js` follows from step 5.
  The sorted lines (each with its `\n`) and the id:

  ```
  app-2708d73bf31c36cd.css 2708d73bf31c36cdfa1aa466551ed101017280fa546caba4473cfef6e92a93b5
  boot-e32d92b900904307.js e32d92b900904307bce0a0f2d255734bf1ee3651cfa0b340d8573faca28de318
  wardenlens_ui-3860102765872d75.js 3860102765872d756a2fdae1d7b43d53e604655a19e966820342d8eb30b85b7c
  wardenlens_ui_bg-93a44bbb96c75121.wasm 93a44bbb96c751218e4c00d479e4c14358122a389acca16205b1e4d0dc5f9476
  bundle id: aaf0b5ffec74c2ef
  ```

  The tooling test (#283) gets the id from the script with fake tools that write these files; the unit test (#288) gets it
  from `UiAssets` with the entries in this order **and reversed**, and shows a refusal for a wrong, a missing and a doubled tag. #297
  (#927) tests the client rule: each trigger, each row of the table on both sides of the 10 minutes, `null`, and answers that alternate (at most one reload).

Built so far: the script, the tag, and `ui_bundle` in the bootstrap. Not yet: `UiAssets` hashes in manifest order (the same id for
every bundle of `scripts/ui-build`, which lists the files sorted) and does not read the tag, and the client only shows
`ui_bundle` in Settings. Everything else (hashing, throttling, roles, TLS, cookie flags) is ADR 0009's.

### 10. Supply chain (SEC-8)

All new crates are normal (wasm32-only) dependencies of `wardenlens-ui` only; none enters the `wardenlens` binary or the image's
server build (the Dockerfile builds `-p wardenlens-cli`); `leptos` and `web-sys` are wasm32-only target
dependencies (section 1). Observed 2026-11-29 (crates.io API):

| crate | version | licence | published | owners (crates.io) |
|---|---|---|---|---|
| leptos (+ `leptos_macro`, `leptos_dom`, `leptos_server`, `tachys`, `reactive_graph`, `server_fn` ...) | 0.8.23 | MIT | 2026-10-31 | benwis, gbj |
| leptos_router | 0.8.17 | MIT | 2026-10-05 | benwis, gbj |
| wasm-bindgen, js-sys, web-sys, wasm-bindgen-futures | 0.2.130, 0.3.107, 0.3.107, 0.4.80 | MIT OR Apache-2.0 | 2026-10-30 | RReverser, daxpedda, guybedford |
| wasm-bindgen-cli (a tool, not a dependency) | 0.2.130 | MIT OR Apache-2.0 | 2026-10-30 | same |

The transitive tree was walked through the crates.io API (non-optional normal dependencies of `leptos` 0.8.23, latest
stable of each crate, 2026-11-29): **at least 147 crates, at least 79 of them not yet in `Cargo.lock`. These are lower
bounds.** The walk did not follow optional dependencies that Leptos switches on through features it forces on its own
dependencies (for example `server_fn` with `form-redirects` and `browser`, which very probably enable `gloo-net` and
more), nor target-specific differences, and it used the latest version of each crate, not the lock's. #283 must
record in its PR, from the real resolution: the result of `cargo deny check`; `cargo tree -p wardenlens-ui -e features
--target wasm32-unknown-unknown` (and the host target); and the list of **proc-macro and `build.rs` crates** in the
tree (`cargo metadata` filtered on target kind `proc-macro` and `custom-build`), because those run code on every
developer machine and in CI at build time. `wardenlens-ui` declares no Cargo features, so `--all-features` adds
nothing. Licences of the 147 walked crates: MIT OR Apache-2.0 (87, counting the `/` and reordered spellings), MIT
(33), `Unicode-3.0` (13), `Zlib` (6), `Unlicense OR MIT` (4), `(MIT OR Apache-2.0) AND Unicode-3.0` (1),
`Apache-2.0 OR BSL-1.0` (1), and **two that are outside the `deny.toml` allow list**:

| crate | licence | pulled by (required, not optional) |
|---|---|---|
| `xxhash-rust` 0.8.21 | `BSL-1.0` (Boost Software Licence, permissive) | `server_fn` 0.8.13 (a required dependency of `leptos` 0.8.23) |
| `base16` 0.2.1 | `CC0-1.0` (public-domain dedication) | `wasm_split_macros` 0.2.2, via `wasm_split_helpers` (required by `leptos`) |

`cargo deny check` fails on these two until `deny.toml` is changed. **Decision (owner approved 2026-11-29):** the global
`allow` list is not extended; two per-crate entries are added (`[[licenses.exceptions]]` with
`name = "xxhash-rust", allow = ["BSL-1.0"]` and `name = "base16", allow = ["CC0-1.0"]`), so a future crate under
either licence is still refused. The change is made in #283. **If the real resolution shows any further licence outside
the allow list and these two exceptions, #283 stops and asks the owner; it does not extend the policy itself.** `multiple-versions`
is `warn` (already warning for `getrandom`); more duplicates are expected and acceptable. The `wasm-bindgen-cli` binary
is a developer tool: it is not in `Cargo.lock` and not covered by `cargo deny`, so it is installed with `--locked` at
the exact pinned version and recorded in the CI workflow (#286).

## Measurements

All synthetic. Nothing touched the live NVR, docker, `/srv/wardenlens`, `/etc/wardenlens`, port 8080 or a camera; the
scratch files were in a uniquely named directory under the session scratchpad and are deleted.

**M1. What the CSP admits and blocks in Chrome 158.0.8127.36 (headless).** A Python 3 standard-library server on
`127.0.0.1` with an OS-assigned port (33851 in the recorded run) served a page, a module script, a hand-assembled
8-byte empty WebAssembly module (`\0asm` version 1) with `Content-Type: application/wasm`, a stylesheet and a raw
RFC 6455 handshake on `/<policy>/ws`, each with the exact header set of section 5 (policy `a`), the same set without
`'wasm-unsafe-eval'` (policy `b`), and, for a negative control, `connect-src 'none'` (policy `c`). The page contained
an inline `<script>`. Commands (the profile directory differs per run; `$P` is the printed port):

```
google-chrome --headless=new --disable-gpu --user-data-dir=<fresh dir> --virtual-time-budget=15000 \
  --dump-dom http://127.0.0.1:$P/a/        # also /b/, and /a/w.html /b/w.html /c/w.html for the WebSocket-only page
```

The script wrote its results into the DOM. Results (the same in two full runs; the WebSocket result is from a
separate page without timers, because a timer-based check under virtual time was flaky and was discarded):

| probe | policy a (section 5 set) | policy b (no `wasm-unsafe-eval`) |
|---|---|---|
| inline `<script>` ran | no | no |
| `fetch` + `WebAssembly.instantiate` | ok | `CompileError` (violation `script-src wasm-eval`) |
| `WebAssembly.instantiateStreaming` | ok | `CompileError` |
| `new Function(...)` | `EvalError` (still blocked) | `EvalError` |
| same-origin `WebSocket` (`ws://host/...`) | open (opens and closes cleanly) | open |
| `WebSocket` with `connect-src 'none'` (policy c) | never opens | n/a |
| cross-origin `fetch` | blocked (`connect-src`) | blocked |
| `MediaSource` + `URL.createObjectURL` to a `<video>` | `sourceopen` fired | same |
| `<img src=blob:>` | loaded | loaded |
| `setAttribute("style", "color:red")` | **blocked and ignored** (violation `style-src-attr`) | same |
| `el.style.color = ...`, `el.style.cssText = ...`, `el.style.setProperty(...)` | applied | applied |
| linked stylesheet | applied | applied |

`X-Content-Type-Options`, `Referrer-Policy` and `Cross-Origin-Opener-Policy: same-origin` were sent on every response
and changed none of the results. Limits of this measurement: Chrome only (Firefox and Safari were not run; see risks),
an empty wasm module (not Leptos output), `ws:` not `wss:`, and the page was not a Leptos app.

The probe server and page (about 40 lines of standard-library Python and 30 lines of JavaScript) were **not kept**:
they lived in the scratch directory and were deleted. The description above is the recipe. #285 must contain a permanent
version of this probe (a hand-assembled wasm module, the exact header set, zero `securitypolicyviolation` events), so
the measurement is repeatable and the header set is tested against a real browser on every change.

**M2. The accept loop does not upgrade.** Read in the vendored sources, not run: `crates/wardenlens-cli/src/wiring/http.rs`
calls `auto::Builder::serve_connection`; `hyper-util-0.1.21/src/server/conn/auto/mod.rs` defines a separate
`serve_connection_with_upgrades` (line 264), and `server/graceful.rs` implements `GracefulConnection` for the
upgradeable connection (line 219).

**M3. Crate facts and the licence walk.** `cargo info leptos` and `cargo info leptos@0.8` (which downloaded the two
`leptos` crate files into the cargo cache, the only download of round 1), then the crates.io HTTP API for versions, licences,
owners and per-version dependency lists; a throwaway script (standard-library Python, 1.1 s between requests)
followed non-optional normal dependencies from `leptos` 0.8.23 and compared the names with `Cargo.lock`
(248 packages): 147 crates, 79 not in the lock, two licences outside the allow list (section 10).

**M4. The Docker UI stage input set (round 5).** In a throwaway directory under the session scratchpad (deleted
afterwards) the exact stage inputs were copied from the repository: `crates/`, `cameras/`, `Cargo.toml`, `Cargo.lock`,
`rust-toolchain.toml`, `docs/openapi.json`, and, in the passing case, `third_party/` (`scripts/ui-build` does not exist
yet). Each run used an empty `CARGO_HOME` inside the scratch directory and no `.git`.

| step (commands, cwd = the copy) | result |
|---|---|
| `cargo fetch --locked` **without** `third_party/` | fails at once: `patch location .../third_party/retina does not contain packages matching retina` (the blocker of review round 4) |
| `cargo fetch --locked` **with** `third_party/` | succeeds; 246 crate files in the empty cargo home |
| then `CARGO_NET_OFFLINE=true cargo metadata --offline --locked --format-version 1` (the step 1 probe) and the same with `--filter-platform wasm32-unknown-unknown` | both exit 0 |
| fresh empty cargo home, `cargo fetch --locked --target wasm32-unknown-unknown`, then the host `cargo metadata --offline --locked` | the fetch stores 222 files (24 fewer) and the host probe fails: `failed to download anstyle-wincon v3.0.11` |

So the stage needs `third_party/`, and the fetch must be plain `cargo fetch --locked`: a wasm32-only fetch leaves
crates that the build still needs. Limits: the lockfile today has no wasm32-only dependencies, so the probe was proven
for the existing graph, not for Leptos; `cargo fetch` downloaded the crates into the scratch cargo home (the only
network use of this round, authorised by the brief).

**M5. `#[wasm_bindgen]` under `forbid(unsafe_code)`.** A scratch crate with `#![forbid(unsafe_code)]`, edition 2024,
`wasm-bindgen =0.2.130` (from the cargo cache, offline) and `#[wasm_bindgen] extern "C" { pub type Probe; #[wasm_bindgen(method, js_name = ping)] fn ping(this: &Probe) -> u32; }` passed `cargo check --offline` on the host and with
`--target wasm32-unknown-unknown`; adding an exported `#[wasm_bindgen] pub fn hello() -> u32` also passed on both. This
was `cargo check`, not `clippy -D warnings`, and no Leptos macro was involved. The earlier claim that the attribute
expands to `unsafe` and breaks the forbid was wrong.

**Not measured, and why.** Wasm size, build time, native `cargo test --workspace` time with Leptos in the tree, and
any real Leptos behaviour: the wasm target and `wasm-bindgen-cli` are now installed on this host (Owner actions), but the Leptos crates were not in
`Cargo.lock` at the time of this spike, so there was no real UI to build; a hello-world wasm would not represent the size. #283 records these numbers in its PR (build time, raw and gzip wasm size, host test time, the real
`cargo deny` result).

## Consequences

- Easier: the UI is a replaceable API client, R1 is enforced by a native test in the normal gate; the server stays one
  rendering-free process; the image ships the UI as an independent layer; a hostile path can never reach the file
  system (flat manifest names, in-memory set); every response the router produces, errors included, carries the CSP, and
  every `/api/` response is `no-store`; the host `cargo test` never compiles Leptos.
- Harder: Leptos and at least 79 new crates enter `Cargo.lock` and `cargo deny` (two licence exceptions); the toolchain needs two one-time installs on every developer host, in CI and in the image's UI build
  stage; a UI change needs a rebuild of the bundle and a restart of `serve`; component code is not host-testable (only
  wasm32 clippy and the e2e cover it); public asset responses hold a connection permit for up to 120 s of delivery (up to the last body chunk handed to hyper; the tail in hyper's buffers is bounded by the write stall and the h2 bounds, section 5), enforced in the accept loop (#344).
- Must now be done: the tasks of "Downstream tasks"; #344 adds the connection-level bounds to the accept loop (before
  #288's slow-reader test can pass); ADR 0007 section 9 changes the accept loop for WebSocket upgrades
  (ADR 0008 does not); ADR 0009 defines the cookie and CSRF header names the client uses.

### Downstream tasks and what each takes from this ADR

| task | takes |
|---|---|
| #283 crate, `scripts/ui-build`, client skeleton | sections 1, 2, 3, 7; `crates/wardenlens-api/ui-routes.txt` and the UI-side test of it (section 5); `deny.toml` exceptions (section 10, owner-approved) and the recorded `cargo deny`, `cargo tree -e features` and proc-macro/`build.rs` list (stop and ask on any further licence); the build-step checks (whitelist output, no `snippets/`, gunzip equality, no `$PWD`/`$HOME` strings, `dist` replacement, step 0 lock, step 1 libdir test, the bundle-id vector of section 9); the contract test and the directory-walking source scan of section 7; records the unmeasured numbers; the `unsafe`, lint and `style=` checks of "Open risks" |
| #284 gate | section 2 last paragraph: fail on missing target or tool, offline, clippy for wasm32 |
| #285 e2e (ADR 0011) | permanent CSP probe (M1); zero `securitypolicyviolation` events; deep-link reload of every root in `crates/wardenlens-api/ui-routes.txt` returns `index.html`; CSS-only styling rule |
| #286 CI (human) | the same target (`--toolchain` form) and `wasm-bindgen-cli` version pinned in the workflow, in place before #284 can merge if CI runs the UI gate step |
| #287 config | `[ui] assets_dir` as in section 6 |
| #288 `UiAssets` and headers | sections 4 and 5: caps (per-entry 8 MiB check before summing, `checked_add`), routing table including the **no-UI `404` (with `no-store`) everywhere outside `/api/`**, pass-list from `crates/wardenlens-api/ui-routes.txt` (api-side test of the file and the constant), headers including `Cross-Origin-Resource-Policy` and `media-src blob:`, `Cache-Control: no-store` on every `/api/` response, the hyper-generated `400` boundary test, query-string and `Accept-Encoding` tables (`*`, `x-gzip`, case), health `ui` field and `docs/openapi.json` update, the **slow-reader permit-hold test over a real socket through the accept loop** (depends on #344), the asset handler starting the 120 s deadline handle, `openapi_sha256` comparison warning; section 9: the bundle id (sorted by name, the shared vector) and the refusal of an index with another `wl-bundle` |
| #344 accept loop bounds | write stall 10 s, h2 idle 30 s with `GOAWAY`, the first-HEADERS deadline of ADR 0008 section 4, h1 keep-alive idle 10 s, 120 s total for public asset responses through a request-extension handle; live, upgraded and download responses exempt from the total but not from the write stall (ruling R3) |
| #289 loader and Dockerfile | sections 5 (loader) and 6; image path `/usr/local/share/wardenlens/ui`; refused bundle gives health `refused` and `404` outside `/api/` |
| #297 login | section 7 (one client, CSRF header on every request including `GET`/`HEAD`, path-parameter table; test that the server requires it on unsafe methods and on ADR 0008 section 6's media GETs), section 9 (validated return route; the stale-tab rule on the session field `ui_bundle`, which ADR 0009 section 6.4 adds) |
| ADR 0007 section 9 tasks (WebSocket plumbing: `ws` dependency, `serve_connection_with_upgrades`, permit hand-off into the `on_upgrade` task, shutdown) and ADR 0009 | the `Origin` rule of ruling R1 (section 5): foreign-port and foreign-host origins refused, cookie upgrades without `Origin` refused; the committed WebSocket schema files that check 7 reads |
| ADR 0008 video route tasks (#301/#302) | only the route, framing and limits; the CSP of section 5 admits `wss` and blob media only (no cookie media URLs) |

## Owner actions (one-time setup)

Order matters. Listing the target in `rust-toolchain.toml` makes rustup (1.29.3 here) try to install it on the next
`cargo` run in the repository, and offline that fails every cargo command, so **the target must be installed on every
host that builds offline before the #283 change to `rust-toolchain.toml` merges**.

1. **DONE on this host (2026-11-29):** `rustup target add --toolchain 1.100.0 wasm32-unknown-unknown`. The
   `--toolchain` form names the pinned toolchain explicitly, so the target is not added to a different default.
   Still to do on any other development host.
2. **DONE on this host (2026-11-29):** `cargo install --locked wasm-bindgen-cli --version 0.2.130` (the version must
   equal the `wasm-bindgen` pin in `wardenlens-ui`; `scripts/ui-build` prints this command if it differs). Still to do
   on any other development host.
3. **Pending:** CI (human-only, #286): the same two steps, versions recorded in the workflow; and the UI build stage
   of the Dockerfile (#289) does the same inside the image build.
4. **Pending, after #283 puts the wasm32 dependencies in `Cargo.lock`:** plain `cargo fetch --locked` (all targets, not
   `--target wasm32-unknown-unknown`, M4) on every host that builds the UI offline, in CI (#286) and in the Docker UI
   stage (#289); repeated whenever a dependency changes. `scripts/ui-build` step 1 fails with this command until it
   is done.
5. **Approved (2026-11-29):** the two `deny.toml` per-crate licence exceptions of section 10. Nothing to do.
6. Chrome is already installed (ADR 0011 uses it); nothing to do.

## Open risks and follow-ups

1. **Leptos is pre-1.0 and 0.9 is at rc1.** Pinned to 0.8; migration is a separate ticket when 0.9 is stable.
2. **The dependency walk gives lower bounds.** The two disallowed licences are real for the latest crates at the
   time; the real resolve (forced optional dependencies, exact versions) may add crates and licences. #283 records
   the real numbers and stops and asks on any new licence (section 10).
3. **Lints and macro output.** `#[wasm_bindgen]` itself compiles under `forbid(unsafe_code)` (M5), so the earlier
   worry about it is withdrawn; whether Leptos'
   `view!` and `#[component]` output passes `clippy::all = deny` with `-D warnings` is unknown. If a macro trips a lint
   the remedy is a narrow `#[cfg_attr(target_arch = "wasm32", expect(lint, reason = "..."))]` (section 1), never a
   weaker workspace lint;
   if a `forbid(unsafe_code)` conflict appears with a Leptos macro this ADR is amended before anything else.
4. **`style=` handling in Leptos** is unverified; the CSP blocks the attribute form (M1). Net: the e2e violation check.
5. **Safari and Firefox.** `connect-src 'self'` covering `ws:`/`wss:` was measured in Chrome only. If Safari does not
   match `'self'` for WebSocket, the fix is an explicit `wss://<configured public host>` source taken from config,
   never from the `Host` header (header injection). `wss` itself was not measured. To be checked by the first WebSocket task on a Safari device.
6. **First paint.** A multi-megabyte wasm without `wasm-opt`; gzip (build step 6) helps remote clients. #283 measures;
   remedies in order: `opt-level = "s"`, then `wasm-opt` as a pinned optional step (new owner action).
7. **Unauthenticated static UI.** Public by design (no data); it discloses that the host runs Wardenlens and which UI
   build (hashed names). Accepted, same class as the existing `401` for unknown API paths.
8. **The wasm-bindgen CLI is a second supply-chain input** outside `cargo deny` (section 10); mitigated by `--locked`,
   an exact version and the lockfile equality check.
9. **`index.html` is `200` for any pass-listed client route**, including non-existent camera ids (a soft 404); the UI
   renders its not-found view.
10. **Shared route list** (`crates/wardenlens-api/ui-routes.txt`) is read by two native tests and one e2e test; a root added to the file
    without a UI page makes the UI render its not-found view (acceptable), a page without a root fails the UI-side test.
11. **No hot reload.** UI updates need a restart; acceptable for a compose deployment.
12. **Slow public readers** are bounded by the accept loop (#344: write stall 10 s, h2 idle 30 s, 120 s total for asset
    responses), not eliminated (section 5); 256 reconnecting slow clients still deny the API, as ADR 0004 section 9
    already accepts for a hostile peer. Until #344 lands the bound does not exist; #288 depends on it.
13. **Hyper-generated error responses** (`400`, `414`, `431`, `505`) carry no security headers (section 5); they have
    empty bodies.
14. **The `.gz` variant is trusted by the build, not re-verified at load** (section 2); acceptable at the trust level of
    the image.
15. **#70 note** (applies to #288/#289): they change the `serve` runtime the running 48 h gate exercises; do not deploy
    those builds to the #70 instance until it is closed.

Proposed follow-up: none beyond the tickets already filed; the Safari check (risk 5) belongs to the WebSocket task.

## Review history

Round 2 and round 3 (the findings of the verifiers that failed each round). "Section" is a section of this ADR.

| finding | where it changed |
|---|---|
| Slowloris limits at the body level cannot free the permit (security, adversary: h2 idle holds permits) | Section 5, "Connection-level time bounds": moved to the accept loop (#344), write stall 10 s, h2 idle 30 s with `GOAWAY`, 120 s asset total; downstream table (#288, #344); risk 12 |
| Step 7b grep cannot fail on a `.wasm`; false positives on `/src` and `/rustc/...` | Section 2 step 7b: `LC_ALL=C grep -a -F -q`, directory-qualified strings, distinctive remap targets, prefix refusal in step 0, `WORKDIR /wardenlens-ui-build`, fabricated no-remap test |
| `ui-routes.txt` outside the Docker context | Section 5 and every reference: `crates/wardenlens-api/ui-routes.txt` (R5), with the reason |
| `leptos_router` compiled on the host | Section 1: wasm32-only target dependency; `routes` uses no router types |
| Origin: three owners, two rules | Section 5 "WebSocket `Origin`": ADR 0009 owns it, (scheme, host, port) comparison, `api.allowed_origins`, DNS rebinding (R1) |
| CSRF header on media GETs vs "never on GET" | Section 7 and 9: header on every request; CSP `media-src blob:` only, no `<video src>` rationale (R2) |
| Contract check 7 vs ADR 0007 | Section 7 check 7: validated against the schema file each owning ADR commits, not OpenAPI components (R4) |
| Manifest sizes: per-entry check, `checked_add` | Section 4 caps; step 7c |
| Step 4 `mktemp` vs step 8 `dist.tmp` | Section 2 steps 4 and 8: one work directory `target/ui/dist.tmp` |
| `mkdir -p target/ui` before the lock | Section 2 step 0 |
| `ui-routes.txt` forbids `api` and `assets`, root charset; api-side checks | Section 5 pass-list bullet |
| `Cache-Control: no-store` on UI 404s | Section 5 routing paragraph |
| HSTS is per host, not per port | Section 5 headers |
| `Accept-Encoding` case-insensitive, `x-gzip` | Section 5 content encoding |
| R1 scan catches accidents, not evasion | Section 7 source scan |
| Health `ui` field is a deliberate narrowing of ADR 0004 | Section 5 health bullet |
| Wasm file name keeps the hyphen | Section 2 step 4 |
| Context and "Not measured" stale (tools installed) | Context constraints; Measurements "Not measured" |
| ADR 0004 quote omission | Section 5: `[...]` marks it |
| "section 9, section 8" wording | Context ruling 3 |
| Finding-to-section table | This appendix |

Round 2 items (the previous revision) are in the git history of this file: contract test links, directory-walking scan,
single route list, ADR 0007 ownership, no-UI behaviour, build hardening, owner approvals, TLS off localhost.

Round 4.

| finding | where it changed |
|---|---|
| HSTS and cookie `Secure` keyed on the listener, breaks `tailscale serve`; "the proxy sets it" (reviewer, adversary) | Section 5 headers (ruling R6: keyed on the browser-facing origin's scheme, `tailscaled` adds no HSTS, `max-age=86400`); section 8 cookie bullet |
| Section 8 restates a narrower Origin rule | Section 8: a citation of the R1 rule of ADR 0009 only |
| Docker UI stage cannot see `scripts/` or `docs/` | Section 6 (ruling R7: two negated `.dockerignore` entries, stage inputs, `WORKDIR /wardenlens-ui-build`); template at `crates/wardenlens-ui/index.template.html` (section 2 step 5) |
| Offline gate fails: wasm32-only deps never fetched | Section 2 step 1 (offline probe with a named fix; superseded in round 5: plain `cargo fetch --locked`); Owner action 4; Docker stage runs `cargo fetch` |
| No way to bundle the ADR 0008 JS player | Section 3 "No JavaScript is authored or bundled" (ruling R8: Rust/web-sys player in the wasm; a test refuses hand-written `.js`) |
| Schema files named under `docs/` (R4 updated) | Section 7 check 7 and the downstream table: "the schema file each owning ADR commits" |
| Asset read bounded with `take(size + 1)` | Section 5 loader bullet |
| #344 row: first-HEADERS deadline; h2 total deadline aborts the connection (R9) | Section 5 connection bounds; downstream table #344 row |
| `405` only for existing asset, `/`, or pass-listed route while a UI is loaded | Section 5 routing paragraph |
| Client percent-encodes query values | Section 7 (table rows including `+`) |
| Step 7c `checked_add` inside bash | Section 2 step 7c: bash checks count and per-file first; the checked sum is `UiAssets::new` |
| Short `$HOME` with `CARGO_HOME` unset | Section 2 step 0 (require `CARGO_HOME`) |
| "build dependencies" wording | Section 10 |
| Dev path must be absolute | Section 6 |
| Canonical openapi serialiser lives in a test file | Section 4: #288 moves it into library code without panics (#280 follow-up) |

Round 5 (this revision; the final round, cap 5).

| finding | where it changed |
|---|---|
| Docker UI stage omits `third_party/`, so the root `[patch]` breaks every cargo command (reviewer blocker, adversary; ruling R7 amended) | Section 6 stage inputs; Measurements M4 (reproduced and proven) |
| `cargo fetch --target wasm32` skips host-only build dependencies | Section 2 step 1 probe (whole graph) and message; Owner action 4; Docker stage; M4 |
| `#[wasm_bindgen]` under `forbid(unsafe_code)`; extern blocks allowed; iPhone `ManagedMediaSource` path | Section 1; section 8; risk 3; M5 |
| Step 7b should use `pwd -P`; wrong `-a` rationale | Section 2 step 7b |
| Stale open tab | Section 9 "Stale tab (bundle id)"; section 2 step 5 meta tag |
| Owner-action numbering; review-history header | Owner actions; this appendix |
| `login` excluded from the return-route pass-list | Section 9 |
| HSTS on the plain loopback listener is harmless | Section 5 headers |
| Stale "context contains only" wording | Section 5 pass-list bullet |
| `405` on UI paths is `no-store` | Section 5 routing paragraph |
| h2 total deadline must not rely on a per-stream `RST_STREAM` (ruling R9, added late in round 5) | Section 5 connection bounds; downstream table #344 row (whole-connection abort handle, `GOAWAY` then hard close after 1 s) |
