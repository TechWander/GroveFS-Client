# GroveFS Platform Clients · Usage Guide

This page explains how to use **the two platform shells**: `grovefs-mac` (macOS over macFUSE, the same source mounting in pure Rust on Linux, usable directly as an end-to-end probe) and `grovefs-win` (Windows over WinFsp, mounting a view as a drive letter). They are **not another storage system**: they speak exactly the same frame protocol as `grovefs mount`, against the same `meta-server` (the authoritative tree) and `data-server` (the object bytes); only the kernel bridge changes — no dependency on Linux FUSE, and no NFS.

[中文](usage.zh.md)

- win/ = WinFsp 2.1 + MSVC or LLVM-MinGW
- mac/ = macFUSE 4.x (a pure-Rust mount on Linux)
- The dependency graph holds only the client half: no rusqlite / postgres / tokio
- The protocol carries no version number: compatibility depends on how strict the M_OPEN handshake parsing is
- The assertion counts on this page come from a live run on 2026-11-21

Convention: `$C` below is this repository's root (`grovefs-client/`), `$G` the `grovefs` executable of the kernel repository, and `$K` this repository's client binary (`$C/target/release/grovefs-mac`, or the prebuilt `$C/dist/grovefs-mac`). The examples uniformly use the fictitious private address `10.0.0.1`, the metadata service port `50110` and the data service port `50100`; replace them with your own when copying. On a narrow screen (a phone), wide tables and command blocks scroll horizontally.

## Part one · Getting started

### 1.1 The two shells and their relation to the kernel

A mount **always needs two server coordinates**: the authoritative tree at `meta-server`, the file bytes at `data-server`. The kernel's own client `grovefs mount` targets Linux FUSE; this repository moves the same client skeleton onto two other kernel bridges, so they read and write **the same tree and the same bytes** as the kernel client and can verify each other (the kernel-side regression suite even has a case where "a kernel mount reads back bytes written by the client").

| Member | Kernel bridge | Cargo feature combination | What it reuses from the kernel | Artifact |
| --- | --- | --- | --- | --- |
| `win/` | WinFsp signed driver → drive letter | `remote-only` (without `fuser`/`libc`) | Only the transport seam: `RemoteMeta` + `RemoteBackend` + the `proto` frames, the WinFsp callback surface implemented on its own | `grovefs-win.exe` |
| `mac/` | macFUSE → a directory (mount point) | `remote-only,fuse-bridge` | Reuses even the `fs_impl::GroveFS` FUSE implementation — the same mount path as `grovefs mount`, only the host bridge swapped | `grovefs-mac` |

Both crates are **pure clients**: the server/control-plane subtree (the local engine, meta-server, MCP, apikeys, `pg_store`) sits behind the `native` gate and never enters the dependency graph. That boundary is verifiable, not a verbal promise:

```bash
# mac 壳（Linux 与 macOS 都能跑这条）
$C && cargo tree -p grovefs-mac | grep -cE 'rusqlite|libsqlite3|postgres|tokio'
# 0

# win 壳：按 Windows 目标三元组数一遍，连 fuser 也应为 0
cd win && cargo tree --target x86_64-pc-windows-gnu \
  | grep -cE 'rusqlite|libsqlite3|postgres|tokio|fuser'
# 0
```

> This grep is **a known regression hotspot**: once an `optional` dependency's caller leaked into a module the clients reuse, the default (all-features) build noticed nothing, and the `remote-only` leg broke outright. Whenever you touch `grovefs/src/remote/` or `platform.rs`, be sure to build twice with the two narrowest feature gates as in [4.4](#44-how-to-verify-after-a-change).

### 1.2 Five minutes to a working mount

**Example environment**: the storage host `10.0.0.1` already runs `meta-server` (50110) and `data-server` (50100), its storage root is `/data/gfs`, the base view `alice` has been created, and the cluster carries the static token `s3cr3t`; the same host also runs `grovefs manager serve` (`50055`, with the join/roster key distributed to the clients), and the mount examples on this page prefer bootstrapping through it. The client is a macOS machine (or a Linux machine you only want to use to verify the protocol quickly without installing FUSE). How the server comes up is the kernel documentation's business; this page only covers the mount side.

```bash
# macOS：挂载到一个【已存在】的目录（macFUSE 不会替你建目录）
sudo mkdir -p /Volumes/alice
# 首选：让 manager 用签名 roster 供两个坐标（§2.1）
$C/dist/grovefs-mac --manager 10.0.0.1:50055 --roster-key-file /etc/grovefs/roster.key \
                    --view alice --token s3cr3t --mount /Volumes/alice
# 坐标只能由 manager 的签名 roster 提供；无 manager 不会回退到手抄地址
# grovefs-mac: mounted view 'alice' at /Volumes/alice (read-only: false, content read-only: false) — press Ctrl-C to unmount

# 另一个终端：写一笔，然后确认字节落在存储机上而不是本机
mkdir /Volumes/alice/docs && echo hi > /Volumes/alice/docs/a.txt
cat /Volumes/alice/docs/a.txt
# hi
ssh 10.0.0.1 'ls /data/gfs/blocks | head'      # 看得到 00 01 02 … 的哈希桶目录

# 收工：Ctrl-C（走 session 的 unmounter；卸载被拒会打一行带挂载点的告警并给出 diskutil 补救命令）
```

```bash
# Windows（PowerShell，已装 WinFsp 2.1）：挂成盘符，或交给 WinFsp 挑空盘
.\grovefs-win.exe --manager 10.0.0.1:50055 --roster-key-file C:\etc\grovefs\roster.key `
                  --view alice --token s3cr3t --mount M:
# 坐标只能由 manager 的签名 roster 提供；无 manager 不会回退到手抄地址
# grovefs-win: mounted view 'alice' at M: (read-only: false, content read-only: false) — press Ctrl-C to unmount
```

> The criterion for the two lines is the same: **the two booleans in the mount banner are this mount's contract**. `read-only` comes from byte [0] of the `M_OPEN` ack (a derived lens or a read-only key) or from your own `--ro`; `content read-only` comes from byte [2] (a fork). Seeing `content read-only: true` yet still being able to change file content means the client version is behind (see [4.2](#42-recognising-a-silent-downgrade)).

### 1.3 The dist/ prebuilds and version checking

`dist/` is **the published surface kept in the repository**, so that machines without a Rust toolchain can still try the clients. There are two traps in it, stated up front:

| File | What it is | What it is not |
| --- | --- | --- |
| `dist/grovefs-mac` | The mac shell built on Linux x86_64. fuser mounts in pure Rust along this path, so this binary **really does mount out a GroveFS view on Linux**; the same source built on macOS against macFUSE 4.x works the same way | Not an installation artifact from macOS (to actually use it on a Mac, run `cargo build -p grovefs-mac --release` yourself) |
| `dist/grovefs-win` | The same crate's `cfg(not(windows))` fork built on Linux: it parses the CLI, then prints "this only runs on Windows" and exits | **Not a Windows executable**, and it contains no WinFsp FFI. The real `grovefs-win.exe` must be built on Windows with WinFsp 2.1 + MSVC/LLVM-MinGW |

```bash
# 拿到 dist 先做两件事：校验完整性、看清它是哪棵源码树
cd $C/dist && sha256sum -c SHA256SUMS.txt
# grovefs-mac: 成功
# grovefs-win: 成功

cat BUILDINFO.txt | head -12      # 客户端提交 ↔ 内核提交 ↔ rustc ↔ 构建日期
```

The pair of commit coordinates in `BUILDINFO.txt` is **the only valid answer about versions**: the frame protocol carries no version number (see [5.1](#51-the-discipline-of-staying-aligned-with-the-kernel)), so "can my client pair with your server" can only be answered by that plus one real mount. The client and kernel commit coordinates of the current batch of prebuilds, their build toolchain and checksums are authoritative in `BUILDINFO.txt` and `SHA256SUMS.txt`; this batch contains a client implementation **with the manager mount bootstrap** (`--manager`) and keeps using the Data-Access Capability handshake.

> **Do not swap the `dist/` binary under a mount that is in use**: one binary per inode, and an overwrite makes the live mount's page cache read back `ETXTBSY`-like garbage. Before replacing a binary, `grep grovefs /proc/mounts` to see which volumes are mounted, unmount them, then swap; a cross-inode `cp` truncate overwrite carries the same landmine.

### 1.4 Server-side preconditions

The client is merely a third process, it **does not** build your trees or start your services. Before a mount, the server side must already have:

| Requirement | Provided by | What happens without it (as the client sees it) |
| --- | --- | --- |
| The view created explicitly | `grovefs view --meta-dir … create --view alice` | Refused with the explicit-view wording: `view … does not exist`; `M_OPEN` never quietly builds a tree on a client's behalf |
| Both services listening | `meta-server --listen` + `data-server --listen` | `cannot reach meta-server …: Connection refused`, exit non-zero |
| Credentials | one of or a combination of the server's `--token` / `--require-api-key` / `--data-access-key` | Each of the three gates passes its refusal reason verbatim through to the client's stderr (see [3.1](#31-three-gates-token--api-key--data-access-capability)) |

The client and the server **must come from the same handshake generation**. When a server upgrade adds an `M_OPEN` field, an old client does not merely "display a little less information" — it may mount something read-only as writable, which is the boundary this page repeats.

### 1.5 Building it yourself

#### The macOS client

```text
# 前置：macFUSE 4.x（内核扩展要在系统设置里放行）+ pkgconf，fuser 的 build.rs 会去探测它
brew install --cask macfuse
brew install pkgconf
cd $C && cargo build -p grovefs-mac --release
# 产物：$C/target/release/grovefs-mac
```

Before the first mount on Apple Silicon, allow the third-party kernel extension in *System Settings → Privacy & Security*. Nothing is needed if you only want an end-to-end check on Linux: the binary from `cargo build -p grovefs-mac` mounts through fuser's pure-Rust path (which is exactly how the one in `dist/` was produced).

#### The Windows client

1. Install **WinFsp 2.1** (which provides `winfsp-x64.dll`) and the **WinFsp SDK / developer files** (the import library + headers, bindgen needs an include path based on `windows.h`).
2. Install **libclang** (`winfsp-sys` runs bindgen; set `LIBCLANG_PATH` if it cannot be found).
3. Use a supported toolchain: **MSVC** (recommended: VS Build Tools' "Desktop development with C++" + the Windows SDK, `rustup default stable-msvc`) or **LLVM-MinGW** (`build.rs` emits the matching delayload link arguments for the gnu/llvm ABI). **Plain GNU/MinGW-w64 gcc is not supported.**

```bash
# 从 win/ 里构建，或在工作区根加 -p grovefs-win
cd $C/win
cargo build --release --target x86_64-pc-windows-msvc
# 产物落在工作区 target/x86_64-pc-windows-msvc/release/grovefs-win.exe
```

`build.rs` is **self-contained**: it inlines the delay-load instructions directly (MSVC via `/DELAYLOAD:winfsp-x64.dll`, LLVM-MinGW via `-Wl,--delayload=…`) instead of depending on the `winfsp` crate at build time, so this build script compiles on non-Windows hosts as well. A side benefit of delay-loading: no WinFsp import library is needed at link time, the DLL being resolved from the WinFsp installation location on the first call.

#### How to verify the cfg(windows) code with neither Windows nor libclang

The mount branches of `fs.rs` and `main.rs` are gated by `#[cfg(windows)]`, which a Linux host simply does not compile by default. The repository carries a **pure-Rust WinFsp API mirror stub** (`win/vendor/winfsp-api-mirror`, signatures copied verbatim from `winfsp-0.13.2+winfsp-2.1`), and swapping it in with `[patch.crates-io]` brings that code into type checking:

```text
# 在【工作区根】$C/Cargo.toml 临时加（注意：加在成员 win/Cargo.toml 里会被 cargo 忽略并警告）
#   [patch.crates-io]
#   winfsp = { path = "win/vendor/winfsp-api-mirror" }
cd $C && cargo check -p grovefs-win --target x86_64-pc-windows-gnu
# ⚠ 检查完必须还原：stub 没有 FFI，链接出来的二进制无法服务 IRP。
#   patch 会改动 Cargo.lock，收尾用 git checkout -- Cargo.lock 复原。
```

> This step did catch two real compile errors that a genuine Windows build would hit as well (`DirInfo::<255>::new()`'s const generic not taking part in inference; `host.mount(MountPoint::NextFreeDrive)` wanting a value, a double reference being rejected by the HRTB). What it **cannot** verify is the ABI link against the real crate — that still needs the real Windows build above.

## Part two · Mounting and parameters

### 2.1 The parameter table

Both shells share the same "where to connect, to whom, with what credentials" parameters; they differ only in **the mount target shape** and **the vocabulary of the cache layer** — WinFsp and fuser/macFUSE express caching differently (the former through several info timeouts on the volume parameters, the latter through the kernel's dentry/attr TTL), but both now carry the same-named flags. The table follows `--help` (the two binaries in this repository's own `dist/` print it).

| Parameter | win | mac | Meaning |
| --- | --- | --- | --- |
| `--manager HOST:PORT` | **required** | **required** | The single mount bootstrap entry point: ask this `grovefs manager` for the deployment's **signed roster** and resolve the metadata and data service coordinates from it. The hand-written `--meta-addr`/`--data-addr` have been removed from both clients, passing them yields a clap unknown-argument error; env `GROVEFS_MANAGER`. Asked once only, after which whether the manager lives or dies is irrelevant to this mount |
| `--roster-key-file PATH` | required | required | The HMAC key that verifies the roster's signature (64 hex characters). **A file is given, not a value**: the key is symmetric, and in argv it lands in `ps` and shell history. Env `GROVEFS_ROSTER_KEY_FILE` |
| `--deployment NAME` | optional | optional | Which deployment `--manager` should resolve, `default` by default (the name used when `manager define` is given no `--name`). Env `GROVEFS_DEPLOYMENT` |
| `--view NAME` | required | required | The view name to present. The name must already exist (a base view, or a derived/alias/fork with a definition) |
| `--mount TARGET` | required | required | win: a drive letter `M:`, a directory path, or `next` (let WinFsp pick the first free drive); mac: a directory that **already exists** |
| `--token TOKEN` | optional | optional | The cluster static token, matching the server's `--token`. Empty = try without credentials |
| `--api-key ID:SECRET` | optional | optional | The revocable per-caller credential for a `--require-api-key` server (minted with `grovefs apikey create --for mount`). With the flag left empty it falls back to the env `GROVEFS_API_KEY` — the same entry-point shape as `grovefs mount`, so a deployment can keep the secret out of `ps` and shell history |
| `--ro` | optional | optional | Force read-only whatever the server allows. It is an "or" with the read-only handed down by the server |
| `--no-cache` | optional | optional | Strict cross-client consistency. mac: the dentry/attr TTL goes to zero plus `FOPEN_DIRECT_IO`, bypassing the kernel cache and reading directly; win: WinFsp's security/dir/file info timeouts squeezed to 0 (the byte plane already goes straight through to the data-server every time, only directory entries and attributes could lag) |
| `--cache-ttl SECS` | optional | optional | The attribute/dentry cache TTL, 2 seconds by default (mac lands it on the kernel cache, win pours it into those three WinFsp info timeouts); ignored once `--no-cache` is given |
| `--layout FILE` | optional | optional | A **presentation lens** specific to this mount (the same rule file and the same `LayoutMeta` as the kernel's `mount --layout`): `hide`/`only`/`map`/`link` restructure only the directory shape this mount sees, the storage tree and the other clients are untouched; writes through the lens land on the real entry, and creating directly inside a directory the lens synthesized reports `EPERM`. The win side hooks the same seam: the lens wraps `MetaProvider` (per-component `lookup(parent, name)`), WinFsp's `\path\to\name` decomposition happens a layer above it, the two path spaces living on different layers; a real-machine mount is not yet verified, offline there are only the Linux-side `grovefs::layout` cases and the `x86_64-pc-windows-gnu` type gate |
| `-o, --options …` | — | optional | Passed through to fuser/macFUSE: `allow_root`, `allow_other`, `default_permissions`, `auto_unmount`, `volname=…`, `ro` |

Neither shell **has** any Data-Access Capability flag: the handshake carries it by itself (see [3.1](#31-three-gates-token--api-key--data-access-capability)), so operators need no entry point for it and there is none.

#### The manager is the only source of coordinates

The two clients no longer offer `--meta-addr` or `--data-addr`. A mount must obtain the deployment's signed roster through `--manager` (or `GROVEFS_MANAGER`) and verify it with `--roster-key-file` (or `GROVEFS_ROSTER_KEY_FILE`); missing the manager or the verification key refuses the mount outright, with no fallback to hand-written addresses. The first thing after a successful resolution is a banner line reporting the two coordinates it obtained verbatim, so operators do not have to guess:

```bash
$C/dist/grovefs-mac --manager 10.0.0.5:50055 --roster-key-file /etc/grovefs/roster.key \
                    --view alice --token s3cr3t --mount /Volumes/alice
grovefs-mac: bootstrapped from manager 10.0.0.5:50055: deployment 'default' meta [10.0.0.1:50110] data [10.0.0.1:50100] (roster epoch 3, expires 1795263816)
grovefs-mac: mounted view 'alice' at /Volumes/alice (read-only: false, content read-only: false) — press Ctrl-C to unmount
```

> The manager is **bootstrap**, not a proxy and not a dependency: it is asked once at the moment the mount is established, and after that neither its restarts nor its outages can touch this live mount, they can only refuse a new one (fail-closed). So the answer to "must the client always be able to reach the manager" is no.

> **When the roster lists several `data` members the client refuses the mount**, in the words `roster for deployment '…' declares 2 data servers: this client does not stripe, so it cannot mount this deployment — use the kernel grovefs mount, which takes the whole list (…)`. This is not a missing feature but a deliberate choice: striping lives in `backend::sharded`, which is behind the `native` gate and cannot be linked by a `remote-only` build ([4.3](#43-the-v1-boundary-what-is-not-supported)). The same roster does mount with the kernel `grovefs mount` — that asymmetry is pinned by the pair of cases in the `client` section H of the kernel board.

### 2.2 Mounting with grovefs-mac

```text
grovefs-mac --manager HOST:PORT --roster-key-file F --view NAME \
            [--deployment NAME] [--token TOKEN] [--api-key ID:SECRET] --mount DIR \
            [--ro] [--no-cache] [--cache-ttl SECS] [--layout FILE] [-o OPT]...
```

- **The mount point must already exist**: macFUSE mounts on top of it, it will not create the directory for you. The customary target is `/Volumes/alice`, and the mac side adds `volname=GroveFS-<view>` by default so that Finder shows a named volume.
- **Unmount with Ctrl-C only**: the signal handler calls the session's own unmounter, and a normal shutdown prints `grovefs-mac: unmounted <directory>`. This path does not guarantee success: when the unmount is refused (files busy being the usual reason) the process still exits while macFUSE keeps holding the mount point — it now prints an `unmount on Ctrl-C FAILED: …` line naming that path and `diskutil unmount force <mount point>`. After a hard `kill -9`, fall back on `fusermount -u`.
- **The mount banner is the contract**: `mounted view 'x' at /y (read-only: R, content read-only: C)`. R is decided by ack byte [0] or by `--ro`/`-o ro`, C by byte [2] (a fork); when the name resolves to a different view, a contract explanation line is printed before it (see [3.2](#32-how-the-four-view-kinds-behave-on-a-client)).
- **macOS and Linux share one source**: on Linux it mounts through fuser's pure Rust path, so it can run real mounts as a protocol probe of a "non-kernel client" — which is exactly how the `client` section of the kernel board uses it.

### 2.3 Mounting with grovefs-win

```text
grovefs-win --manager HOST:PORT --roster-key-file F --view NAME \
            [--deployment NAME] [--token TOKEN] [--api-key ID:SECRET] \
            --mount M:|next|DIR [--ro]
```

- **One of a drive letter / `next` / a directory**. `next` has WinFsp pick the first free letter, more robust in scripts than a hard-coded `M:`.
- **The volume parameters are one fixed set** (`VolumeParams`): file system name `GroveFs`, sector 4096, name length 255, `case_preserved_names(true)` + `case_sensitive_search(false)` (case preserved for display, case-insensitive for lookup, i.e. the NTFS habit), with `persistent_acls` / `reparse_points` / `named_streams` all off.
- **Whole-volume read-only is decided at mount time**: `read_only = --ro || the server's ack byte [0]`, and when it hits, `read_only_volume(true)` is handed to WinFsp so the whole volume is read-only at the IFS layer. Note that a fork's **content** read-only is not in this flag — it is judged per IRP at runtime, which is why a fork volume looks like a writable disk yet writing file content runs into `STATUS_MEDIA_WRITE_PROTECTED`.
- **Content read-only is judged per IRP at runtime**: a fork's `write` and `set_file_size` return `STATUS_MEDIA_WRITE_PROTECTED`, while `mkdir`/`rename`/`unlink`/`chmod` pass as usual — the decision is concentrated in one function of `win/src/mapping.rs` (see [3.3](#33-the-client-is-the-only-enforcement-point-of-content-read-only)).
- **The credential shape**: the security boundary is the server's gate; files only report "exists + the read-only bit", there is no NT ACL ([4.3](#43-the-v1-boundary-what-is-not-supported)).
- **Running `dist/grovefs-win` on Linux** only shows: ``grovefs-win: grovefs-win mounts via WinFsp and only runs on Windows (parsed: …; to test on this host run `cargo test`)``. That is not a failure, it is the normal behaviour of the `cfg(not(windows))` fork.

### 2.4 Caching and multi-client consistency

The cache here is the attribute/dentry cache in the **client host's kernel**, not some server-side switch. The default is `--cache-ttl 2`: name resolutions and stat results on the same mount point are reused for at most 2 seconds, which means **a structural change caused by another client is seen here with at most about 2 seconds of lag**; for "the other side writes, this side sees it immediately" mount with `--no-cache`, the price being an `FOPEN_DIRECT_IO` on every open and reads going straight through to the data-server. The win side has the same two flags, acting on metadata (the byte plane already goes straight to the data-server each time), its cache freshness being decided by WinFsp's volume/dir/file info timeouts (the volume parameter set in [2.3](#23-mounting-with-grovefs-win) of this page).

> **A fork mount does not negotiate writeback cache.** This is deliberate: a content write must actually reach the mount layer to be refused — if the kernel buffered writes in the page cache and flushed them later, applications would get "the write succeeded, bytes quietly lost afterwards", much harder to diagnose than `EROFS`. So when `content_ro` is true the client does not take part in writeback negotiation and the first `write(2)` returns `EROFS`. On the mac side this is guaranteed by the reused `fs_impl::GroveFS`, on the win side by the same decision in `mapping.rs`.

## Part three · Permissions and view semantics

### 3.1 Three gates: token / api-key / Data-Access Capability

All three gates **are held server-side**, the client's only jobs are "carry the credential" and "display the refusal reason verbatim". They can be stacked, and stacked they form an AND.

| Gate | Server switch | What the client must do | What the client prints on a refused mount |
| --- | --- | --- | --- |
| The cluster static token | `meta-server --token` / `data-server --token` | Pass `--token`, both planes must match | `meta-server rejected the access token` |
| Revocable per-caller credentials | `--require-api-key` (the key library in the server's `meta/api_keys.db`) | Pass `--api-key ID:SECRET` (minted by `apikey create --for mount`, the scope must be `mount` or `any`) | `no api key presented: …` / `authentication failed: unknown api key id` / `… invalid api key secret` / naming both scopes when the scope does not match |
| **Data-Access Capability** (data-plane admission) | `meta-server --data-access-key HEX` and the **same key** on `data-server --data-access-key HEX` | **No flag at all**: meta signs the capability at the tail of the `M_OPEN` reply, the client latches it and then replays it automatically on every data-plane `OP_OPEN` (`RemoteBackend::new_with_dac`) | `grovefs-mac: data-server requires a Data-Access Capability minted by this cluster's meta-server (start that meta-server with the same --data-access-key, and mount against it)` |

What the third gate solves is "**an impersonated meta-server treating an honest data-server as free disk**": with only a `--token`, any metadata service that knows the token can direct clients to read and write on the honest data-server. The capability is a "this mount really was approved by me" credential that meta signs on the spot with the HMAC key it shares with data, and data verifies it independently; an impersonated meta cannot sign one, so its clients are refused at the first `OP_OPEN`. It is **an admission proof, not a per-view data ACL** (the data key space remains one flat KV).

> For client operations there are exactly two practical consequences: **(1)** the client needs no key configured and has nowhere to configure one; **(2)** the client must be of the same generation as the server — a binary that does not yet know the tail fields of `M_OPEN` **will fail to mount** on such a deployment and prints the server's sentence above. "Cannot mount + that exact sentence" = the version is behind, not the cluster being broken, and not a warning to route around.

### 3.2 How the four view kinds behave on a client

The view name is first resolved by `M_OPEN` into its real form, the reply carrying three tail fields (the resolved name, the base view name, the kind) plus the capability. The client decides how to mount from that and prints the contract in the banner.

| Kind | Who builds it | Byte ownership | Mount semantics | The mac contract line (win has the same shape with the `grovefs-win:` prefix) |
| --- | --- | --- | --- | --- |
| base view | `view create` | owns its own | the whole tree writable | *(no extra line)* |
| pure alias | `view alias --real R --name A` | exactly R's bytes | the whole tree writable, the same tree as R | `alias view 'A' resolves to real view 'R' (full tree, writable)` |
| derived lens | `view define --base B --name D --rules F` | B's bytes | **whole volume read-only** (ack byte [0]). To write, go to the base view | `derived view 'D' over base 'B': read-only lens — write to base view 'B'` |
| fork | `view fork --base B --name F` | **structure separated from B, content bytes shared** | structure writable (`mkdir`/`rename`/`unlink`/`chmod`), content read-only (ack byte [2], writes and truncations `EROFS`) | `fork view 'F' of base 'B': independent tree — structure writable, content read-only (EROFS)` |

```bash
# fork：目录树是你的，文件内容不是
$K --manager 10.0.0.1:50055 --roster-key-file /etc/grovefs/roster.key \
   --view lab --mount /Volumes/lab
# grovefs-mac: fork view 'lab' of base 'alice': independent tree — structure writable, content read-only (EROFS)
# grovefs-mac: mounted view 'lab' at /Volumes/lab (read-only: false, content read-only: true) — press Ctrl-C to unmount

mkdir /Volumes/lab/review                       # 放行：这是结构操作
mv /Volumes/lab/docs/a.txt /Volumes/lab/review/  # 放行：改名不动内容
cat /Volumes/lab/review/a.txt                    # 可读：字节与基视图共享
printf 'x' | dd of=/Volumes/lab/review/a.txt bs=1 count=1 conv=notrunc
# dd: failed to open: Read-only file system
# 注意：只读的是「改内容」。新建一个空文件（树操作）会成功，但它的第一笔写就被拒——
# 于是你看到一个 0 字节的文件留在那儿。这是预期形状，不是半写坏的文件。
```

> A base view is **never** affected by fork operations: renaming or deleting a name inside the fork touches only its own structure tree, and shared bytes are still recorded by the ledger (which is also why deleting a fork cannot harm the base view's data). Conversely, overwriting content in the base view makes the fork read the same new bytes — they were always the same content.

### 3.3 The client is the only enforcement point of content read-only

This is the one line on this page most worth remembering. **The server does not gate the data byte stream**: data-server only knows object keys, it neither knows nor cares which view a key belongs to or whether a fork shares it. The convention "a fork's content may not be changed" therefore has exactly one place where it is enforced — the mount itself: on the mac side through the reused `fs_impl::GroveFS` (the same path as `grovefs mount`), on the win side concentrated in one pure function:

```text
# win/src/mapping.rs —— 两个标志、一类操作，一个判定点（可在任意主机上单测）
pub enum Mutation { Content, Tree }

pub fn refuse_mutation(read_only: bool, content_ro: bool, m: Mutation) -> Option<i32> {
    match m {
        Mutation::Tree if read_only => Some(STATUS_MEDIA_WRITE_PROTECTED),
        Mutation::Content if read_only || content_ro => Some(STATUS_MEDIA_WRITE_PROTECTED),
        _ => None,
    }
}
```

How to read it: **whole-volume read-only refuses every modification; content read-only refuses only content changes** (`write`, truncation/length changes). Tree operations (creating a directory, renaming, deleting a name, chmod) pass on a fork. The mac side has the same rule shape, carried by the two `readonly` / `content_ro` parameters inside `fs_impl`.

> The corollary: every new handshake field means both shells have to follow, otherwise the failure is not "a little less information displayed" but "a write that should have been refused getting through". That is why the discipline of [5.1](#51-the-discipline-of-staying-aligned-with-the-kernel) exists, and why the kernel board must mount a real server with the released binary (rather than the kernel's own client).

## Part four · Troubleshooting and verification

### 4.1 It will not mount: criteria and remedies

Every client failure is **a hard exit at startup**: one line `grovefs-<shell>: <the original wording>` to stderr, a non-zero exit, and no half-built mount point left behind. Every row of the table below is reproducible with one real command.

| What you see | What it actually means | Remedy |
| --- | --- | --- |
| `cannot reach meta-server …: Connection refused` | A wrong coordinate, the service not started, or the port blocked by a firewall | First confirm `meta-server` is listening on that address (a service bound to `127.0.0.1` can never be reached by a remote client); then try `data-server` |
| `asking manager HOST:PORT for deployment 'X': Connection refused (os error 111)` | The manager is not listening, or the address is wrong. Note this sentence mentions only the manager — **it has not touched a storage node yet** | Check whether `grovefs manager serve --listen …` is up; even if it is not, established mounts are unaffected (the bootstrap is used once) |
| `` deployment 'X' is not declared on this manager (known: […]) — define it with `grovefs manager define --name X --meta ADDR[,ADDR] --data ADDR[,ADDR]` `` | The manager is alive but has never declared this deployment name (or `--deployment` is misspelled) | Declare it with the command it hands you; declaring needs no serve restart (`deployments.json` hot-reloads by mtime) |
| `manager roster for 'X' refused: signature does not verify under this key — refusing to mount rather than connect to addresses nobody signed` | The key in `--roster-key-file` is not the one the manager signs rosters with | Distribute a copy of `<state-dir>/manager/roster.key` from the manager side (send it read-only to clients, never send `join.key`) |
| ``--roster-key-file PATH: PATH: must hold exactly 64 hex characters (e.g. `openssl rand -hex 32`)`` | The key file has the wrong shape (extra spaces, truncated, or not hex). Note the path appearing twice above is not a typo: the outer one comes from the flag, the inner from the function reading the file | This one intercepts **before asking the manager**: `openssl rand -hex 32` yields exactly 64 characters (a trailing newline is trimmed) |
| `error: unexpected argument '--meta-addr' found` / `error: unexpected argument '--data-addr' found` | The clients have removed the hand-written service coordinate parameters; a mount can only resolve addresses from the manager's signed roster | Configure `--manager HOST:PORT`, `--roster-key-file PATH` (or the corresponding env) and retry |
| `view 'X' does not exist on this meta-server (…): no tree and no definition — views are created explicitly, so unknown names are refused instead of becoming an empty tree; …` | **Designed behaviour**: `M_OPEN` never builds a tree on a client's behalf | Create it server-side with `grovefs view --meta-dir … create --view X` (or give it a derived/alias/fork definition) and mount again |
| `meta-server rejected the access token` | The server has a `--token`, this attempt carried none or the wrong one | Add `--token`; note it is the cluster-wide passphrase shared by both planes, not a per-view permission |
| `no api key presented: …` / `authentication failed: unknown api key id` / `… invalid api key secret` / the sentence naming both scopes | The server has `--require-api-key`; a missing key / an id that does not exist / a wrong secret / a scope that disallows mounting | Remint with `grovefs apikey create --for mount` (the plaintext prints only once); for a device that has moved on, `apikey rotate`; a key with the `mcp` scope cannot open a mount, that being the two-way minimum privilege |
| `data-server requires a Data-Access Capability minted by this cluster's meta-server (start that meta-server with the same --data-access-key, and mount against it)` | **Two situations share this one sentence**: ① the client binary is too old to latch/replay the capability; ② the `meta-server` you mount against was not configured with that key (or the two planes' keys differ), so it cannot mint a capability at all | Check the client first: whether the kernel coordinate in `dist/BUILDINFO.txt` predates the DAC handshake; then the server: whether both services carry the same `--data-access-key`. Details in [4.2](#42-recognising-a-silent-downgrade) |
| macOS: ``mount failed: … — is macFUSE installed and its kernel extension approved? (`brew install --cask macfuse`)``; Linux: `mount failed: …` (typically `/dev/fuse` or `fusermount` being unavailable) | macFUSE not installed/not approved, or `/dev/fuse`, `fusermount` unusable | macOS: `brew install --cask macfuse` and allow it in System Settings; Linux: install `fuse3`, and as a non-root user enable `user_allow_other` in `/etc/fuse.conf` together with `-o allow_other` |
| `grovefs-win: … only runs on Windows (parsed: …)` | You ran `dist/grovefs-win` on Linux (it is a `cfg(not(windows))` stub by design) | Normal behaviour, not a fault: to verify the win side's non-Windows logic run `cargo test`, and to really mount you need a `.exe` built on Windows with WinFsp |

Confirm whether the mount is actually alive, do not judge by whether the directory can be `ls`-ed (an ordinary directory `ls`-s just as well):

```bash
findmnt -rn --mountpoint /Volumes/alice                 # Linux / macOS
cat /mnt/alice/docs/a.txt                                # 读得动≠挂得动：先 findmnt
net use | findstr Grove                                   # Windows：看 WinFsp 提供的网络盘
```

> **Verify the mount is alive before asserting on writes.** The kernel regression suite was burned by exactly this: the mount had died, the following `echo > file` wrote into an empty directory, and the script still printed a string of "green numbers" — that was talking about the local disk, not about GroveFS. Any automated acceptance check should gate on `findmnt` before writing.

### 4.2 Recognising a silent downgrade

The protocol carries no version number, so "the client is older than the server" does not necessarily error. The half that does error is the good half (DAC is of that kind: it refuses the mount and says why); **the half that stays silent is the risk**:

| Symptom | Cause | How to characterise it |
| --- | --- | --- |
| After mounting a fork view, **changing file content actually succeeds**, and the same file in the base view changes with it | The client does not know `M_OPEN` ack byte [2] and mounted the fork as an ordinary view; and the server **does not gate the byte stream**, so nothing intercepts that write | Look at the mount banner: **the `content read-only` item is missing**, or a fork reports `false` where it should be `true` → the binary is behind, rebuild or swap the dist immediately |
| A derived lens mounts writable | Same shape: byte [0] was never read, or was read but plays no part in the mount decision | The banner should say `read-only: true`, plus an extra `derived view … read-only lens` line |
| The mount banner lacks the alias/derived/fork contract line, yet reads and writes both work | Only the definition tail is missing (an old client stops parsing after byte [2]), or this view is a base view after all | A base view never has that line; for the other three kinds its absence is the version signal. This one is **purely cosmetic**, unlike the two dangerous rows above |

```bash
# 不抱假设地问一句：这个二进制到底会不会解析 M_OPEN 的定义尾？
# release 且 strip 过的二进制里，错误文案仍在，可以当版本指纹用：
grep -c "view-definition tail" $C/dist/grovefs-mac
# 1  = 当代（会读定义尾，也就带 DAC 重放）
# 0  = pre-DAC，在 --data-access-key 集群上会拒挂，在 fork 上会把内容挂成可写

# 2026-12-01 那批加的两个指纹（旧批均为 0，本批均为 1）：
grep -c "unmount on Ctrl-C FAILED" $C/dist/grovefs-mac   # 1 = 卸载被拒会告警的那批
grep -c "WinFsp may cache"        $C/dist/grovefs-win   # 1 = win 壳认 --layout/--no-cache/--cache-ttl
```

> Why not use a timestamp or a file name as the version criterion: because `dist/` gets re-cut, so a file named "old" may already be the new one. This matters most for negative controls (verifying "an old client really is refused"): you must confirm with a content probe, in that very run, that it really is old, otherwise the assertion silently degrades into a tautology.

### 4.3 The v1 boundary (what is not supported)

| Item | Current state | Why |
| --- | --- | --- |
| Data-plane striping (multiple `data-server`s) | Accepts the **single** data member resolved from the manager roster; if the roster lists several data members it **refuses the mount** rather than picking one | Striping lives in `backend::sharded`, which is behind the `native` gate and cannot be linked by a `remote-only` build; picking a member on the client's behalf would hand it a layout different from the declared one |
| Later refresh of the roster | Asked once at the moment the mount is established; afterwards a manager redefinition **does not move the live mount's coordinates** | Deliberate design: the manager is bootstrap not a proxy, so its outage only refuses a new mount (fail-closed) and cannot touch an established one. To change coordinates, remount; the kernel's `mount --manager` behaves the same |
| Per-user / per-view data ACLs | None. `getuid()` is sent to meta as audit attribution only | Access control rests on `--token` / `--api-key` (optionally with the read-only bit) / DAC; the data key space is one flat KV |
| win: POSIX record locks | Not exposed through the mount | GroveFS has the primitive; the mapping onto WinFsp byte-range locks is unfinished follow-up work |
| win: NT ACLs / alternate data streams / symlink reparse points | No NT ACLs, files report only "exists + the read-only bit"; alternate data streams are stripped from the name. Symlinks are **presented as the entry they point at**: resolution follows them hop by hop (the cap is `MAX_LINK_HOPS = 8`, `..` cannot escape the view root, a broken link or a cycle answers `STATUS_OBJECT_NAME_NOT_FOUND`), but the volume declares `reparse_points(false)`, so an application never gets "the link itself" | Really rendering reparse points needs the volume feature enabled plus WinFsp's four reparse callbacks implemented, and on this machine even the compile surface of the `#[cfg(windows)]` half only passes through the vendor stub; "follow it when no reparse point is reported" is what the NT path parser already does, and the old shape (openable, a sane size, wrong on read) would be a fake file |
| win: the cost of path resolution | `mapping::resolve` does one `lookup` per path component, a deep path being a string of round trips, and the whole walk is not atomic against a peer's concurrent rename | Batching (`M_READDIRP` / a whole-tree dump) or a client cache with invalidation guarantees would both fix it; neither can be verified except on real hardware, and an unsafe cache is worse than the status quo |
| mac: multi-threaded dispatch | A single-threaded session loop | fuser's `n_threads`/`clone_fd` are a Linux optimisation; macFUSE serves one loop |
| mac: tags / resource forks / ACLs | None | No macOS-specific metadata is invented, the tree is a GroveFS view presented in its POSIX shape |

### 4.4 How to verify after a change

Four layers, costs increasing from top to bottom; **the first three run on any Linux host**, no Mac or Windows needed.

#### ① Local (this repository, no server of any kind)

```bash
cd $C
cargo test                          # 工作区全部成员：win 30 条（21 条 mapping 门判定 + 4 条 roster 坐标 + 3 条 --manager 的 CLI 契约 + 1 条 api-key env 兜底 + 1 条缓存/透镜旗标），mac 9 条（4 条 roster 坐标 + 3 条 --manager 的 CLI 契约 + 1 条 api-key env 兜底 + 1 条 --layout 旗标）
cargo clippy --workspace --all-targets
cargo build --release -p grovefs-mac -p grovefs-win && strip --strip-unneeded target/release/*
```

To verify that `#[cfg(windows)]` mount code, take the vendor stub route at the end of [1.5](#15-building-it-yourself) (the patch goes in the **workspace root** only, and is reverted together with `Cargo.lock` once verified).

#### ② The two narrowest feature gates (run in the kernel repository)

A green default (all-features) build does not count — the clients link two minimally narrowed legs, and an optional dependency leaking into a module the clients reuse only shows up on those two:

```bash
cd ../grovefs
cargo build --lib --no-default-features --features remote-only
cargo build --lib --no-default-features --features remote-only,fuse-bridge
```

#### ③ End to end: the · client · section of the kernel board (mounting a real server with the released binary)

This section answers what no other suite can: the rest of the board only exercises the kernel's own client CLI, so a handshake regression that applies only to **external clients** would sail through green. The eight sections A–H hold **54 assertions** (55 with the negative control): the SQLite / PG control planes on both tiers (including a kernel mount reading back bytes written by the client, and two clients on one tree), an unknown view refused, both sides of the token gate, the DAC capability travelling `M_OPEN → OP_OPEN` (a second pair of servers **without DAC** on the same store verifying the old path byte-for-byte unchanged), a fork's structure writable while `write(2)` hits `EROFS` and the base view stays writable, a derived lens read-only as a whole volume, `--require-api-key` accepting `--api-key`, and section H's **16 manager-bootstrap cases**: mounting with only `--manager` (no storage node address anywhere on the command line), the banner reporting the two resolved coordinates, the bytes landing on the data-server the roster names, five refusal reasons each named (conflicting explicit coordinates, missing `--roster-key-file`, a wrong key, a malformed key file, an unreachable manager), the two env fallbacks also mounting, and the last pair being **the asymmetry nailed down**: a 2-member striped roster is refused here with `does not stripe`, while the same roster does mount with the kernel client.

```bash
# 脚本在内核仓的 .build-bin/（被 /.*/ 排除，随检出走、不随 clone 走）
cd ../grovefs
PRE_DAC_REV=<一个 dist/ 还早于 DAC 握手的 grovefs-client 提交> \
  bash .build-bin/test_client.sh
# ==================== SUMMARY: pass=55 fail=0 ====================
# 不带 PRE_DAC_REV 会自己跳过那条负对照：pass=54 fail=0
# $GROVEFS_CLIENT / $CLIENT_BIN 可改仓位置与所用二进制（默认 ../grovefs-client/dist/grovefs-mac）
# dist 若早于 --manager，H 段整段打印 SKIPPED 而不拉低 GREEN（跨版本配对是默认行为）
```

> The negative control is the most expensive one: it pins "the new client mounts" together with "the old client really is refused" — with only the first half you have merely proved the cluster is open by default. So its criterion is written as a content probe ([4.2](#42-recognising-a-silent-downgrade)): if the binary obtained already parses the definition tail, that case reports red outright instead of being silently skipped.

#### ④ A real-platform smoke test

On Windows this only works on real hardware: mount a drive letter in a WinFsp 2.1 environment, run at least `mkdir` / write+read / rename / delete, and on a fork view confirm that both `write` and changing the length return write-protected. On macOS do the same for the macFUSE bridge (the binary in `dist/` cannot stand in for it, see [1.3](#13-the-dist-prebuilds-and-version-checking)).

## Appendix · The alignment discipline and document pointers

### 5.1 The discipline of staying aligned with the kernel

The frame protocol **has no version number**: compatibility depends on how strictly each side parses the `M_OPEN` handshake. Two rules follow from that, and both shells implement them:

- **Every field the server sends must be read.** In the `M_OPEN` ack, byte [0] = a read-only view (a derived lens, or a read-only API key), byte [1] = pageable readdir, byte [2] = a fork (structure writable, content `EROFS`); the tail fields are in order the resolved view name, the base view name, the kind, and the Data-Access Capability. Ignoring byte [2] is not cosmetic: the content gate lives in the mount, the server never gates the byte stream.
- **What the meta plane hands the data plane must be replayed verbatim.** The capability signed by `meta-server --data-access-key` at `M_OPEN` is brought to `data-server` for verification on every call through `RemoteBackend::new_with_dac` in both shells.

> **A change adopting a new handshake field, or a client CLI change, must re-cut `dist/` as well.** Otherwise the "try a client with zero toolchain" entry point keeps stepping on the hole you just fixed. Every `dist/` batch: replace the two binaries (release + strip), recompute `SHA256SUMS.txt`, rewrite the two repository coordinates in `BUILDINFO.txt`; finish with one `sha256sum -c`. The actual coordinates of the current batch are authoritative in `BUILDINFO.txt`.

The reverse constraint exists too: the `client` section's assertion counts restated in the kernel repository's documentation (the assertion detail table of `docs/docs.en.md` and that paragraph of the regression text) take that board's own live run as their source and are covered by the kernel repository's documentation reconciliation script — change this layer's behaviour or the assertion count of any section A–H, and those two places must be synced in the kernel repository.

### 5.2 Authoritative document pointers

| Location | What it governs |
| --- | --- |
| This page | Using the platform clients: installation/building, mount parameters, the three gates, the four view kinds, troubleshooting, verification routines |
| `README.md` / `README.zh.md` (repository root, English / Chinese) | The repository layout, the feature seam between the two shells and the kernel, the short alignment checklist with the kernel |
| `mac/README.md` / `win/README.md` | Single-platform detail: macFUSE/WinFsp prerequisites, the build chain, the v1 scope |
| `dist/BUILDINFO.txt` | The exact coordinates and behavioural differences of this prebuilt batch |
| The kernel repository's `USAGE.en.md` / `docs/docs.en.md` / `docs/deploy.en.md` | **The authority on the server side**: deployment topologies, view governance, the governance plane and the key system, the complete regression board (paths are `docs/` inside the kernel repository, a different repository from this page, hence no relative link) |

Previous section: [5.1 The discipline of staying aligned with the kernel](#51-the-discipline-of-staying-aligned-with-the-kernel) · Back to: [1.1 The two shells and their relation to the kernel](#11-the-two-shells-and-their-relation-to-the-kernel)

`grovefs-client` · the platform client usage guide · this is a single self-contained Markdown file that pulls in no external resources — read it on GitHub or offline. The command output and assertion counts quoted here come from the most recent live run (the kernel board's `client` sections A–H, 54/55 assertions, of which section H's manager bootstrap is 16); behaviour follows the current code, and the version coordinates are in `dist/BUILDINFO.txt`.

Licence: Apache License 2.0, see the [licence text](https://www.apache.org/licenses/LICENSE-2.0) at the repository root and the `LICENSE` file.

