# grovefs-client

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Version](https://img.shields.io/badge/version-0.1.0-blue.svg)](mac/Cargo.toml)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-lightgrey.svg)](#environment-requirements)
[![Build](https://img.shields.io/badge/build-manual-lightgrey.svg)](#contributing-and-community)
[![Top language](https://img.shields.io/github/languages/top/TechWander/GroveFS-Client)](https://github.com/TechWander/GroveFS-Client)
[![GitHub stars](https://img.shields.io/github/stars/TechWander/GroveFS-Client?style=social)](https://github.com/TechWander/GroveFS-Client/stargazers)
[![Gitee stars](https://img.shields.io/gitee/stars/techwanderer/grovefs-client?style=social)](https://gitee.com/techwanderer/grovefs-client/stargazers)

[中文](README.zh.md) · [Full usage guide](docs/usage.md) · [GroveFS main project](https://github.com/TechWander/GroveFS) · [GitHub Issues](https://github.com/TechWander/GroveFS-Client/issues) · [Gitee Issues](https://gitee.com/techwanderer/grovefs-client/issues)

> **Native macOS and Windows clients for GroveFS: mount remote views like local directories without keeping authoritative metadata or file data on the client.**

`grovefs-client` contains two lightweight, client-only members:

| Member | Kernel bridge | Mount shape | Status |
| --- | --- | --- | --- |
| [`grovefs-mac`](mac/README.md) | macFUSE | Mounts onto an existing directory such as `/Volumes/team` | Working; the same source also mounts on Linux through fuser's pure-Rust path for testing |
| [`grovefs-win`](win/README.md) | WinFsp | Drive letter, directory, or `next` for the first free drive | Working on Windows; non-Windows builds test CLI and mapping logic only |

Both clients speak the same GroveFS server protocol: `meta-server` serves the authoritative view tree and `data-server` serves file bytes. Clients do not run a local metadata database, do not keep `blocks/`, and do not require NFS.

See the [`docs/usage.md`](docs/usage.md) (English) / [`docs/usage.zh.md`](docs/usage.zh.md) (中文) for every flag, admission gates, view kinds, and troubleshooting details.

## Why grovefs-client

- **Native system experience**: macOS presents a directory volume through macFUSE; Windows presents an ordinary drive through WinFsp. Existing POSIX and Win32 applications need no changes.
- **Lightweight client-only builds**: Windows links `remote-only`; macOS adds `fuse-bridge`. No server metadata engine, PostgreSQL, SQLite, or NFS is pulled in.
- **No local authoritative storage**: clients keep no view database or file blocks—only the binary, configuration, roster key, and OS page cache.
- **Read-write and read-only mounts**: server permissions apply by default; `--ro` forces read-only. Derived views and read-only API keys are also mounted read-only automatically.
- **Cross-client coherence**: servers push invalidations by default. The macOS client supports `--no-cache` for deterministic immediate visibility.
- **Complete view semantics**: base, derived, alias, and fork are supported. A fork has a writable structure and read-only shared content.
- **Secure bootstrap**: service addresses come only from a manager-signed roster verified with `roster.key`. The manager proxies no file traffic.
- **Secrets stay out of argv when possible**: `--api-key` falls back to `GROVEFS_API_KEY`; Data-Access Capabilities are forwarded automatically during the handshake.

## Architecture at a Glance

### Components and Port Conventions

These are the example ports used throughout GroveFS documentation, not protocol constants. The manager's declared addresses are authoritative.

| Component | Responsibility | On the file IO path | Example port |
| --- | --- | --- | --- |
| `manager` | Declares deployment topology and signs rosters | No; mount bootstrap only | `50055` |
| `meta-server` | Authoritative tree, inodes, locks, view definitions, credentials, audit | Yes; metadata RPC | `50110` |
| `data-server` | File bytes and object blocks | Yes; data RPC | `50100` |
| `grovefs-mac` / `grovefs-win` | Resolves the roster, connects directly to meta/data, exposes a kernel filesystem | Yes; client process | No listening port |

### Mount Topology

```mermaid
flowchart LR
    App["Applications: POSIX / Win32"]
    subgraph Host["Client host"]
        Mac["grovefs-mac: macFUSE"]
        Win["grovefs-win: WinFsp"]
    end
    Manager["manager:50055"]
    Meta["meta-server:50110"]
    Data["data-server:50100"]

    App --> Mac
    App --> Win
    Mac -.->|1. lookup + verify roster| Manager
    Win -.->|1. lookup + verify roster| Manager
    Mac -->|2. metadata RPC| Meta
    Win -->|2. metadata RPC| Meta
    Mac -->|3. object RPC| Data
    Win -->|3. object RPC| Data
```

The manager is queried once while the mount is created. Established mounts do not send traffic through it, so a manager restart or outage cannot disrupt a live mount; it can only refuse new mounts.

## Quick Start in 5 Minutes

### Step 0: Get Four Values from Your Administrator

| Value | Example |
| --- | --- |
| Manager address | `10.0.0.5:50055` |
| Deployment name | `prod` |
| View name | `team` |
| Credential | Static `--token`, or an API key in `ID:SECRET` form |

You also need the manager's `roster.key`: a 64-character hexadecimal text file that must match the manager which signed the roster. Copy it through a secure channel and protect it with mode `0600`.

> No cluster yet? Follow the [GroveFS main project quick start](https://github.com/TechWander/GroveFS#quick-start-in-5-minutes) to launch manager, meta-server, and data-server. Gitee users can visit the [main Gitee repository](https://gitee.com/techwanderer/grovefs).

### Step 1: Obtain the Binary

One binary under `dist/` targets Linux x86_64 testing:

- `dist/grovefs-mac`: really mounts on Linux through fuser's pure-Rust path; it is not a macOS installer.
- `dist/grovefs-win`: a non-Windows stub that parses the CLI and reports that it only runs on Windows; **it is not a Windows executable**.

Build from source for real macOS or Windows use. Cargo depends on the main project through `../../grovefs`, so both repositories must be sibling directories with these exact names:

```bash
mkdir -p "$HOME/src"
cd "$HOME/src"

# GitHub; Gitee users can replace these with the Gitee repository URLs
git clone https://github.com/TechWander/GroveFS.git grovefs
git clone https://github.com/TechWander/GroveFS-Client.git grovefs-client
cd grovefs-client
```

macOS:

```bash
# Prerequisites: macFUSE 4.x, pkgconf, stable Rust
cargo build --release -p grovefs-mac
sudo install -m 0755 target/release/grovefs-mac /usr/local/bin/grovefs-mac
```

Windows PowerShell:

```powershell
# Prerequisites: WinFsp 2.1, MSVC or LLVM-MinGW, libclang, Windows SDK
cargo build --release -p grovefs-win --target x86_64-pc-windows-msvc
New-Item -ItemType Directory -Force "C:\Program Files\GroveFS" | Out-Null
Copy-Item .\target\x86_64-pc-windows-msvc\release\grovefs-win.exe "C:\Program Files\GroveFS\"
```

### Step 2: Prepare the Roster Key and Mount Point

macOS:

```bash
sudo mkdir -p /etc/grovefs /Volumes/team
sudo install -m 0600 /path/to/roster.key /etc/grovefs/roster.key
```

Windows PowerShell:

```powershell
New-Item -ItemType Directory -Force C:\etc\grovefs | Out-Null
Copy-Item .\roster.key C:\etc\grovefs\roster.key
```

The `grovefs-mac` mount point must already exist. `grovefs-win` accepts a drive letter, a directory, or `next`.

### Step 3: Mount for the First Time

macOS:

```bash
grovefs-mac \
  --manager 10.0.0.5:50055 \
  --roster-key-file /etc/grovefs/roster.key \
  --deployment prod \
  --token 'replace-with-cluster-token' \
  --view team \
  --mount /Volumes/team
```

Windows PowerShell:

```powershell
& "C:\Program Files\GroveFS\grovefs-win.exe" `
  --manager 10.0.0.5:50055 `
  --roster-key-file C:\etc\grovefs\roster.key `
  --deployment prod `
  --token "replace-with-cluster-token" `
  --view team `
  --mount M:
```

For a server started with `--require-api-key`, prefer the environment variable so the secret does not enter shell history or argv:

```bash
export GROVEFS_API_KEY='key-id:key-secret'
grovefs-mac \
  --manager 10.0.0.5:50055 \
  --roster-key-file /etc/grovefs/roster.key \
  --deployment prod \
  --view team \
  --mount /Volumes/team
```

### Step 4: Verify the Mount

macOS:

```bash
ls /Volumes/team
mkdir /Volumes/team/demo
printf 'hello from grovefs-client\n' > /Volumes/team/demo/hello.txt
cat /Volumes/team/demo/hello.txt
```

Windows PowerShell:

```powershell
Get-ChildItem M:\
New-Item M:\demo -ItemType Directory
Set-Content M:\demo\hello.txt "hello from grovefs-client"
Get-Content M:\demo\hello.txt
```

A successful mount prints `bootstrapped from manager ...` and `mounted view 'team' ... (read-only: false, content read-only: false)` banners.

### Step 5: Unmount

Press `Ctrl-C` in the foreground terminal. Both clients unmount and exit. Avoid `kill -9` for normal shutdown because it can leave a stale mount behind.

## Detailed Usage

### Command-Line Flags

| Flag | macOS | Windows | Meaning |
| --- | --- | --- | --- |
| `--manager HOST:PORT` | Yes | Yes | Manager address; also `GROVEFS_MANAGER` |
| `--roster-key-file PATH` | Yes | Yes | Roster verification key; also `GROVEFS_ROSTER_KEY_FILE` |
| `--deployment NAME` | Yes | Yes | Deployment name, default `default`; also `GROVEFS_DEPLOYMENT` |
| `--view NAME` | Yes | Yes | Base, derived, alias, or fork view |
| `--token TOKEN` | Yes | Yes | Static credential matching meta/data `--token` |
| `--api-key ID:SECRET` | Yes | Yes | Revocable per-caller credential; falls back to `GROVEFS_API_KEY` |
| `--mount DIR` | Yes | Yes | macOS directory; Windows drive, directory, or `next` |
| `--ro` | Yes | Yes | Force the whole mount read-only |
| `--no-cache` | Yes | Yes | Drop metadata caching for deterministic cross-client visibility (macOS: kernel cache; Windows: WinFsp directory/attribute cache) |
| `--cache-ttl SECS` | Yes | Yes | Attribute/dentry cache TTL, default 2 seconds |
| `--layout FILE` | Yes | Yes | Per-mount presentation lens (`grovefs layout show` prints a rules file) |
| `-o, --options ...` | Yes | No | Extra fuser/macFUSE options |

> **Flag-name difference**: both clients in this repository use `--mount` and have no `-m` short flag. Only the Linux main-project `grovefs mount` uses `-m/--mountpoint`:
>
> ```bash
> grovefs mount --view team -m /mnt/team \
>   --manager 10.0.0.5:50055 \
>   --roster-key-file /etc/grovefs/roster.key \
>   --token 'replace-with-cluster-token'
> ```

### Read-Only Mounts

```bash
grovefs-mac \
  --manager 10.0.0.5:50055 \
  --roster-key-file /etc/grovefs/roster.key \
  --view team \
  --mount /Volumes/team-ro \
  --ro
```

```powershell
& "C:\Program Files\GroveFS\grovefs-win.exe" `
  --manager 10.0.0.5:50055 `
  --roster-key-file C:\etc\grovefs\roster.key `
  --view team `
  --mount R: `
  --ro
```

Read-only can come from three places: client `--ro`, a server-reported derived view, or a server-reported read-only API key. A fork is different: its directory structure is writable, while content writes and truncation fail as read-only.

### Configuration Files and Environment Variables

The main `grovefs` CLI automatically loads:

1. The file named by `$GROVEFS_CONFIG`; otherwise
2. `$HOME/.config/grovefs/grovefs.conf`.

The file uses `KEY=VALUE` syntax and accepts only `GROVEFS_`-prefixed keys. Main-project precedence is **flag > live environment > config file > built-in default**.

```dotenv
# ~/.config/grovefs/grovefs.conf
GROVEFS_MANAGER=10.0.0.5:50055
GROVEFS_ROSTER_KEY_FILE=/etc/grovefs/roster.key
GROVEFS_DEPLOYMENT=prod
GROVEFS_TOKEN=replace-with-cluster-token
GROVEFS_API_KEY=

# These fields do not drive mounts; they serve main-project node-side tools or servers
GROVEFS_META_SERVER=10.0.0.5:50110
GROVEFS_DATA_SERVERS=10.0.0.5:50100
GROVEFS_META_STORE=postgres://grove:CHANGE_ME@10.0.0.9:5432/grovefs
```

| Field | Meaning | Read directly by `grovefs-mac` / `grovefs-win` |
| --- | --- | --- |
| `GROVEFS_MANAGER` | Manager address | Yes |
| `GROVEFS_ROSTER_KEY_FILE` | Roster verification key path | Yes |
| `GROVEFS_DEPLOYMENT` | Deployment name | Yes |
| `GROVEFS_API_KEY` | API key in `ID:SECRET` form | Yes, as the `--api-key` fallback |
| `GROVEFS_TOKEN` | Static cluster token | No; clients accept only `--token` |
| `GROVEFS_META_SERVER` | Metadata address for node-side tools such as `du` / `gc` | No; never drives a mount |
| `GROVEFS_DATA_SERVERS` | Data address list for node-side tools | No; never drives a mount |
| `GROVEFS_META_STORE` | Metadata backend URI for servers/governance | No; clients do not connect to databases |

> **Important**: `grovefs-mac` and `grovefs-win` currently **do not auto-load** `~/.config/grovefs/grovefs.conf`. They directly read only `GROVEFS_MANAGER`, `GROVEFS_ROSTER_KEY_FILE`, `GROVEFS_DEPLOYMENT`, and `GROVEFS_API_KEY`. Use the shell environment or systemd `EnvironmentFile` for shared configuration.

Protect configuration files that contain secrets with `chmod 600 "$HOME/.config/grovefs/grovefs.conf"`.

### systemd Service

Use the main-project `grovefs mount` for production Linux mounts. The unit below runs the `grovefs-mac` client on Linux for testing or compatibility deployments. macOS normally uses launchd; Windows uses Task Scheduler.

`/etc/grovefs/client.env`:

```dotenv
GROVEFS_MANAGER=10.0.0.5:50055
GROVEFS_ROSTER_KEY_FILE=/etc/grovefs/roster.key
GROVEFS_DEPLOYMENT=prod
GROVEFS_TOKEN=replace-with-cluster-token
GROVEFS_API_KEY=
```

`/etc/systemd/system/grovefs-client.service`:

```ini
[Unit]
Description=GroveFS client mount for team
Wants=network-online.target
After=network-online.target

[Service]
Type=simple
EnvironmentFile=-/etc/grovefs/client.env
ExecStartPre=/usr/bin/mkdir -p /mnt/grovefs
ExecStartPre=-/usr/bin/fusermount3 -u /mnt/grovefs
ExecStart=/usr/local/bin/grovefs-mac \
  --manager ${GROVEFS_MANAGER} \
  --roster-key-file ${GROVEFS_ROSTER_KEY_FILE} \
  --deployment ${GROVEFS_DEPLOYMENT} \
  --view team \
  --mount /mnt/grovefs \
  --token ${GROVEFS_TOKEN} \
  --no-cache
KillSignal=SIGINT
Restart=on-failure
RestartSec=2
TimeoutStopSec=15
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
```

`ExecStartPre` removes a stale FUSE mount first. `KillSignal=SIGINT` lets the client take its normal unmount path, and `Restart=on-failure` restarts only after abnormal exits. To use an API key instead of a static token, remove `--token ${GROVEFS_TOKEN}` and set `GROVEFS_API_KEY` in `client.env`.

### Uninstall and Cleanup

Press `Ctrl-C` for a foreground mount. For a systemd-managed mount:

```bash
sudo systemctl disable --now grovefs-client.service
```

To clean up a stale Linux test mount manually:

```bash
fusermount3 -u /mnt/grovefs
```

Remove the binary and local configuration:

```bash
sudo rm /usr/local/bin/grovefs-mac
sudo rm -f /etc/grovefs/client.env
```

On Windows, press `Ctrl-C` to unmount before deleting `C:\Program Files\GroveFS\grovefs-win.exe` and `C:\etc\grovefs\roster.key`.

## Scenario: Multiple Read-Write and Read-Only Clients

The following macOS example mounts one view twice: client A is read-write and client B is read-only. Both use `--no-cache` so kernel caching cannot affect the immediate-visibility check.

Terminal A:

```bash
grovefs-mac \
  --manager 10.0.0.5:50055 \
  --roster-key-file /etc/grovefs/roster.key \
  --view team \
  --mount "$HOME/mnt/team-rw" \
  --no-cache
```

Terminal B:

```bash
grovefs-mac \
  --manager 10.0.0.5:50055 \
  --roster-key-file /etc/grovefs/roster.key \
  --view team \
  --mount "$HOME/mnt/team-ro" \
  --ro \
  --no-cache
```

Write on A and read immediately on B:

```bash
# Terminal A
printf 'visible across clients\n' > "$HOME/mnt/team-rw/from-a.txt"

# Terminal B
cat "$HOME/mnt/team-ro/from-a.txt"
# Expected: visible across clients
```

Writing on B must fail:

```bash
# Terminal B
printf 'must fail\n' > "$HOME/mnt/team-ro/should-not-exist.txt"
# Expected: Read-only file system
```

The Windows client has `--no-cache` / `--cache-ttl` too, and they govern **metadata** only: they drive WinFsp's `security_timeout` / `dir_info_timeout` / `file_info_timeout` to 0 (or to the TTL). This mount has no client-side cache for **bytes** at all — every `read` callback goes straight to the data server. So either platform can be run with `--no-cache` for a strict, repeatable immediate-visibility test; the Linux main-project client remains the reference surface.

## Environment Requirements

| Platform | OS requirement | Build dependencies | Runtime dependencies |
| --- | --- | --- | --- |
| macOS | macOS supported by macFUSE 4.x; Apple Silicon requires approving the kernel extension in Privacy & Security | Stable Rust, Xcode Command Line Tools, `pkgconf` | macFUSE 4.x |
| Windows | Windows supported by WinFsp 2.1; Windows 10/11 x86_64 recommended | Stable Rust, MSVC or LLVM-MinGW, libclang, Windows SDK | WinFsp 2.1 |
| Linux | Use the main `grovefs` client in production; `grovefs-mac` is available for testing | Stable Rust; the default fuser pure-Rust path does not require system libfuse development files | `/dev/fuse`, `fusermount` or `fusermount3`; kernel 4.6+ recommended |

Clients need network access to the manager, meta-server, and data-server addresses declared by the deployment. Common conventions are manager `50055`, data-server `50100`, and meta-server `50110`.

The GroveFS framed protocol currently carries no independent version number; compatibility is determined by strict `M_OPEN` response parsing. After upgrading servers, use clients built against the matching kernel. `dist/BUILDINFO.txt` records the client and kernel commit coordinates.

## FAQ

| Question | Answer |
| --- | --- |
| Why does `dist/grovefs-win` not run on Windows? | It is a Linux-built `cfg(not(windows))` stub, not a PE executable. Build `grovefs-win.exe` on Windows with WinFsp 2.1. |
| Why are `--meta-server` / `--data-servers` unknown flags? | Mount coordinates come only from a manager-signed roster. Hand-typed addresses are deliberately rejected. |
| Why does a roster with multiple data servers fail? | Platform clients v1 do not stripe. Picking one member would change the layout. Use the Linux main-project `grovefs mount`. |
| What if roster signature verification fails? | Check that `roster.key` came from the same manager, contains 64 hexadecimal characters, and is protected with mode `0600`. |
| Does a manager outage break an existing mount? | No. The manager only bootstraps mounts; established mounts connect directly to meta/data. New mounts fail. |
| Why is a peer's write not immediately visible? | Kernel caching applies. On macOS use `--no-cache`; the default TTL is 2 seconds and server invalidations also apply. |
| What about macOS macFUSE / mount failed errors? | Install macFUSE 4.x, approve its kernel extension, and use an existing empty mount directory. |
| What about Windows WinFsp errors? | Install WinFsp 2.1, use a supported MSVC or LLVM-MinGW toolchain, and ensure `winfsp-x64.dll` can be loaded. |

## Contributing and Community

Issues, documentation improvements, and pull requests are welcome.

### Local Development

```bash
# First place grovefs and grovefs-client as sibling directories as shown in Quick Start
cd grovefs-client
cargo fmt -p grovefs-mac -p grovefs-win -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

When contributing:

- Keep Chinese and English documentation in sync;
- Update `docs/usage.md` and its Chinese counterpart `docs/usage.zh.md`, `mac/README.md`, and `win/README.md` when CLI or protocol behavior changes;
- Update test counts in the root README, `docs/usage.md`/`docs/usage.zh.md`, and `win/README.md` when tests are added or removed;
- Rebuild `dist/` and update `SHA256SUMS.txt` and `BUILDINFO.txt` for mount or handshake changes;
- Never paste tokens, API keys, roster keys, or database passwords into issues or logs.

### Issue Template

```text
### Summary
Describe the problem and its impact.

### Platform
macOS / Windows / Linux, including OS version.

### Versions
- grovefs-client commit:
- grovefs kernel commit:
- macFUSE / WinFsp version:

### Deployment
- manager address:
- deployment name:
- view kind: base / derived / alias / fork
- credential mode: token / API key / DAC (do not paste secrets)

### Command
Provide the complete command with secrets removed.

### Expected / Actual
Describe expected and actual behavior.

### Logs
Include the mount banner, error messages, and relevant server logs.
```

### Community Links

- GitHub Issues: [TechWander/GroveFS-Client/issues](https://github.com/TechWander/GroveFS-Client/issues)
- Gitee Issues: [techwanderer/grovefs-client/issues](https://gitee.com/techwanderer/grovefs-client/issues)
- GroveFS main project: [GitHub](https://github.com/TechWander/GroveFS) · [Gitee](https://gitee.com/techwanderer/grovefs)
- Full usage guide: [`docs/usage.md`](docs/usage.md) ([中文](docs/usage.zh.md))

## License

This repository is released under the [Apache License 2.0](LICENSE). See the repository-root [`LICENSE`](LICENSE) file for the full text.
