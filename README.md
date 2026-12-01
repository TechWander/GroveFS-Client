# grovefs-client

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Version](https://img.shields.io/badge/version-0.1.0-blue.svg)](mac/Cargo.toml)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-lightgrey.svg)](#环境要求与依赖)
[![Build](https://img.shields.io/badge/build-manual-lightgrey.svg)](#贡献指南与社区)
[![Top language](https://img.shields.io/github/languages/top/TechWander/GroveFS-Client)](https://github.com/TechWander/GroveFS-Client)
[![GitHub stars](https://img.shields.io/github/stars/TechWander/GroveFS-Client?style=social)](https://github.com/TechWander/GroveFS-Client/stargazers)
[![Gitee stars](https://img.shields.io/gitee/stars/techwanderer/grovefs-client?style=social)](https://gitee.com/techwanderer/grovefs-client/stargazers)

[English](#english-version) · [中文](#grovefs-client) · [完整使用手册](docs/usage.html) · [GroveFS 主项目](https://github.com/TechWander/GroveFS) · [GitHub Issues](https://github.com/TechWander/GroveFS-Client/issues) · [Gitee Issues](https://gitee.com/techwanderer/grovefs-client/issues)

> **GroveFS 的 macOS 与 Windows 原生客户端：像本地目录一样挂载远程视图，不在客户端保存权威元数据或文件数据。**

`grovefs-client` 包含两个轻量、client-only 的成员：

| 成员 | 内核桥接 | 挂载形态 | 状态 |
| --- | --- | --- | --- |
| [`grovefs-mac`](mac/README.md) | macFUSE | 挂载到现有目录，如 `/Volumes/team` | 可用；同一份源码也可在 Linux 上通过 fuser 纯 Rust 挂载做测试 |
| [`grovefs-win`](win/README.md) | WinFsp | 盘符、目录或 `next` 自动选择空闲盘符 | Windows 可用；非 Windows 构建仅用于测试 CLI 与映射逻辑 |

两个客户端连接同一套 GroveFS 服务端协议：`meta-server` 提供权威视图树，`data-server` 提供文件字节。客户端不启动本地元数据库，不保存 `blocks/`，也不需要 NFS。

完整参数、三道准入闸门、视图类型与排障细节见自包含页面 [`docs/usage.html`](docs/usage.html)。

## 为什么选择 grovefs-client

- **原生系统体验**：macOS 通过 macFUSE 呈现为目录卷，Windows 通过 WinFsp 呈现为普通盘符；现有 POSIX / Win32 程序无需改造。
- **轻量 client-only**：Windows 只链接 `remote-only`，macOS 额外链接 `fuse-bridge`；不引入服务端元数据引擎、PostgreSQL、SQLite 或 NFS。
- **无需本地权威存储**：客户端不保存视图数据库或文件块；只有二进制、配置、roster 密钥和操作系统页缓存。
- **读写与只读自由切换**：默认按服务端权限挂载，`--ro` 强制只读；派生视图与只读 API key 也会自动呈现为只读。
- **跨客户端一致性**：服务端默认推送失效通知；macOS 与 Windows 客户端都可用 `--no-cache` 绕过各自的元数据缓存，获得确定的即时可见性。
- **视图语义完整**：支持 base、derived、alias、fork；fork 的结构可写、共享内容只读。
- **安全引导**：服务地址只来自 manager 签名的 roster，客户端使用 `roster.key` 验签；manager 不代理文件流量。
- **凭据可避开命令行**：`--api-key` 可回退到 `GROVEFS_API_KEY`；Data-Access Capability 在握手时自动转发，无需额外配置。

## 架构一图读懂

### 组件与端口约定

下列端口是 GroveFS 文档统一使用的示例端口，不是协议常量；实际部署以 manager 声明的地址为准。

| 组件 | 职责 | 是否承载文件 IO | 示例端口 |
| --- | --- | --- | --- |
| `manager` | 声明部署拓扑、签发签名 roster | 否，仅挂载引导 | `50055` |
| `meta-server` | 权威目录树、inode、锁、视图定义、凭据与审计 | 是，元数据 RPC | `50110` |
| `data-server` | 文件字节、对象块 | 是，数据 RPC | `50100` |
| `grovefs-mac` / `grovefs-win` | 解析 roster 后直连 meta/data，并向内核呈现文件系统 | 是，客户端进程 | 无监听端口 |

### 挂载拓扑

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

manager 只在挂载建立时被查询一次。已经建立的挂载不经过 manager 转发流量，因此 manager 重启或宕机不会中断现有挂载，只会让新挂载 fail-closed。

## 5 分钟快速上手

### 第 0 步：从管理员处取得四项信息

| 信息 | 示例 |
| --- | --- |
| manager 地址 | `10.0.0.5:50055` |
| deployment 名称 | `prod` |
| 视图名 | `team` |
| 凭据 | 静态 `--token`，或 `ID:SECRET` 形式的 API key |

还需要 manager 生成的 `roster.key`。它是 64 位十六进制文本，必须与签发 roster 的 manager 配套；请通过安全渠道复制并设置为 `0600`。

> 还没有集群？先按 [GroveFS 主项目快速上手](https://github.com/TechWander/GroveFS#5-分钟快速上手)启动 manager、meta-server 和 data-server。Gitee 用户可访问 [主项目 Gitee 页面](https://gitee.com/techwanderer/grovefs)。

### 第 1 步：获取二进制

本仓 `dist/` 中的一个二进制面向 Linux x86_64 测试：

- `dist/grovefs-mac`：可在 Linux 上真实挂载，用于协议与端到端测试；不是 macOS 安装包。
- `dist/grovefs-win`：非 Windows 桩程序，只会解析 CLI 并提示“只能在 Windows 上运行”；**不是 Windows 可执行文件**。

macOS 与 Windows 正式使用请从源码构建。Cargo 通过相对路径 `../../grovefs` 依赖主项目，因此两个仓库必须作为同名兄弟目录放置：

```bash
mkdir -p "$HOME/src"
cd "$HOME/src"

# GitHub；Gitee 用户可替换为 Gitee 仓库地址
git clone https://github.com/TechWander/GroveFS.git grovefs
git clone https://github.com/TechWander/GroveFS-Client.git grovefs-client
cd grovefs-client
```

macOS：

```bash
# 前置：macFUSE 4.x、pkgconf、Rust 稳定版
cargo build --release -p grovefs-mac
sudo install -m 0755 target/release/grovefs-mac /usr/local/bin/grovefs-mac
```

Windows PowerShell：

```powershell
# 前置：WinFsp 2.1、MSVC 或 LLVM-MinGW、libclang、Windows SDK
cargo build --release -p grovefs-win --target x86_64-pc-windows-msvc
New-Item -ItemType Directory -Force "C:\Program Files\GroveFS" | Out-Null
Copy-Item .\target\x86_64-pc-windows-msvc\release\grovefs-win.exe "C:\Program Files\GroveFS\"
```

### 第 2 步：准备 roster 密钥与挂载点

macOS：

```bash
sudo mkdir -p /etc/grovefs /Volumes/team
sudo install -m 0600 /path/to/roster.key /etc/grovefs/roster.key
```

Windows PowerShell：

```powershell
New-Item -ItemType Directory -Force C:\etc\grovefs | Out-Null
Copy-Item .\roster.key C:\etc\grovefs\roster.key
```

`grovefs-mac` 的挂载点必须已经存在；`grovefs-win` 可接受盘符、目录或 `next`。

### 第 3 步：第一次挂载

macOS：

```bash
grovefs-mac \
  --manager 10.0.0.5:50055 \
  --roster-key-file /etc/grovefs/roster.key \
  --deployment prod \
  --token 'replace-with-cluster-token' \
  --view team \
  --mount /Volumes/team
```

Windows PowerShell：

```powershell
& "C:\Program Files\GroveFS\grovefs-win.exe" `
  --manager 10.0.0.5:50055 `
  --roster-key-file C:\etc\grovefs\roster.key `
  --deployment prod `
  --token "replace-with-cluster-token" `
  --view team `
  --mount M:
```

如果服务端启用 `--require-api-key`，可改用环境变量，避免 secret 进入 shell history 与进程参数：

```bash
export GROVEFS_API_KEY='key-id:key-secret'
grovefs-mac \
  --manager 10.0.0.5:50055 \
  --roster-key-file /etc/grovefs/roster.key \
  --deployment prod \
  --view team \
  --mount /Volumes/team
```

### 第 4 步：验证挂载

macOS：

```bash
ls /Volumes/team
mkdir /Volumes/team/demo
printf 'hello from grovefs-client\n' > /Volumes/team/demo/hello.txt
cat /Volumes/team/demo/hello.txt
```

Windows PowerShell：

```powershell
Get-ChildItem M:\
New-Item M:\demo -ItemType Directory
Set-Content M:\demo\hello.txt "hello from grovefs-client"
Get-Content M:\demo\hello.txt
```

成功挂载后会打印 `bootstrapped from manager ...` 与 `mounted view 'team' ... (read-only: false, content read-only: false)` 两行横幅。

### 第 5 步：卸载

在前台终端按 `Ctrl-C`。两个客户端都会卸载并退出；不要用 `kill -9` 作为常规退出方式，否则可能留下陈旧挂载。

## 详细使用方法

### 命令行参数

| 参数 | macOS | Windows | 含义 |
| --- | --- | --- | --- |
| `--manager HOST:PORT` | 是 | 是 | manager 地址；也可用 `GROVEFS_MANAGER` |
| `--roster-key-file PATH` | 是 | 是 | roster 验签密钥文件；也可用 `GROVEFS_ROSTER_KEY_FILE` |
| `--deployment NAME` | 是 | 是 | deployment 名称，默认 `default`；也可用 `GROVEFS_DEPLOYMENT` |
| `--view NAME` | 是 | 是 | 要挂载的 base、derived、alias 或 fork 视图 |
| `--token TOKEN` | 是 | 是 | 与 meta-server / data-server `--token` 匹配的静态凭据 |
| `--api-key ID:SECRET` | 是 | 是 | 可撤销的按调用方凭据；留空时回退 `GROVEFS_API_KEY` |
| `--mount DIR` | 是 | 是 | macOS 现有目录；Windows 盘符、目录或 `next` |
| `--ro` | 是 | 是 | 强制整个挂载只读 |
| `--no-cache` | 是 | 是 | 关闭元数据缓存以获得确定的跨客户端即时可见（macOS：内核缓存；Windows：WinFsp 的目录/属性缓存） |
| `--cache-ttl SECS` | 是 | 是 | 属性/目录项缓存 TTL，默认 2 秒 |
| `--layout FILE` | 是 | 是 | 本挂载专属的显示透镜（`grovefs layout show` 打印一份规则） |
| `-o, --options ...` | 是 | 否 | 透传 fuser/macFUSE 选项 |

> **参数名差异**：本仓两个客户端使用 `--mount`，没有 `-m` 短参数。Linux 主项目 `grovefs mount` 才使用 `-m/--mountpoint`，例如：
>
> ```bash
> grovefs mount --view team -m /mnt/team \
>   --manager 10.0.0.5:50055 \
>   --roster-key-file /etc/grovefs/roster.key \
>   --token 'replace-with-cluster-token'
> ```

### 只读挂载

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

只读来源有三处，任意一处生效即为只读：客户端 `--ro`、服务端报告 derived 视图、服务端报告只读 API key。fork 不同：它的目录结构可写，但文件内容写与 truncate 返回只读错误。

### 配置文件与环境变量

主项目 `grovefs` CLI 会自动读取：

1. `$GROVEFS_CONFIG` 指定的文件；
2. 否则读取 `$HOME/.config/grovefs/grovefs.conf`。

文件使用 `KEY=VALUE` 语法，只接受 `GROVEFS_` 前缀；主项目优先级为 **命令行参数 > 已设置的环境变量 > 配置文件 > 内置默认值**。

```dotenv
# ~/.config/grovefs/grovefs.conf
GROVEFS_MANAGER=10.0.0.5:50055
GROVEFS_ROSTER_KEY_FILE=/etc/grovefs/roster.key
GROVEFS_DEPLOYMENT=prod
GROVEFS_TOKEN=replace-with-cluster-token
GROVEFS_API_KEY=

# 以下字段不驱动挂载；保留用于主项目的节点侧工具或服务端配置
GROVEFS_META_SERVER=10.0.0.5:50110
GROVEFS_DATA_SERVERS=10.0.0.5:50100
GROVEFS_META_STORE=postgres://grove:CHANGE_ME@10.0.0.9:5432/grovefs
```

字段含义与客户端关系：

| 字段 | 含义 | `grovefs-mac` / `grovefs-win` 是否直接读取 |
| --- | --- | --- |
| `GROVEFS_MANAGER` | manager 地址 | 是 |
| `GROVEFS_ROSTER_KEY_FILE` | roster 验签密钥路径 | 是 |
| `GROVEFS_DEPLOYMENT` | deployment 名称 | 是 |
| `GROVEFS_API_KEY` | `ID:SECRET` 形式 API key | 是，作为 `--api-key` 的回退 |
| `GROVEFS_TOKEN` | 静态集群 token | 否；客户端只接受 `--token` |
| `GROVEFS_META_SERVER` | 节点侧 `du` / `gc` 等工具的元数据地址 | 否；永不驱动挂载 |
| `GROVEFS_DATA_SERVERS` | 节点侧工具的数据地址列表 | 否；永不驱动挂载 |
| `GROVEFS_META_STORE` | 服务端/治理面的元数据后端 URI | 否；客户端不连接数据库 |

> **重要**：`grovefs-mac` 与 `grovefs-win` 当前**不会自动加载** `~/.config/grovefs/grovefs.conf`。它们只直接读取 `GROVEFS_MANAGER`、`GROVEFS_ROSTER_KEY_FILE`、`GROVEFS_DEPLOYMENT` 和 `GROVEFS_API_KEY`。需要统一配置时，请使用 shell 环境或 systemd `EnvironmentFile`。

包含 secret 的配置文件应设置为 `0600`：`chmod 600 "$HOME/.config/grovefs/grovefs.conf"`。

### systemd 常驻服务

Linux 正式挂载应使用主项目 `grovefs mount`。下面的 unit 用于在 Linux 上运行 `grovefs-mac` 客户端做测试或兼容部署；macOS 通常使用 launchd，Windows 使用 Task Scheduler。

`/etc/grovefs/client.env`：

```dotenv
GROVEFS_MANAGER=10.0.0.5:50055
GROVEFS_ROSTER_KEY_FILE=/etc/grovefs/roster.key
GROVEFS_DEPLOYMENT=prod
GROVEFS_TOKEN=replace-with-cluster-token
GROVEFS_API_KEY=
```

`/etc/systemd/system/grovefs-client.service`：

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

`ExecStartPre` 先清理该挂载点上的陈旧 FUSE 挂载；`KillSignal=SIGINT` 让客户端走正常的 unmount 路径；`Restart=on-failure` 只在异常退出时重启。若使用 API key 而非静态 token，删除 `--token ${GROVEFS_TOKEN}`，并在 `client.env` 中设置 `GROVEFS_API_KEY`。

### 卸载与清理

前台运行时按 `Ctrl-C`。若由 systemd 管理：

```bash
sudo systemctl disable --now grovefs-client.service
```

Linux 测试环境如需手动清理陈旧挂载：

```bash
fusermount3 -u /mnt/grovefs
```

删除二进制与本地配置：

```bash
sudo rm /usr/local/bin/grovefs-mac
sudo rm -f /etc/grovefs/client.env
```

Windows 删除 `C:\Program Files\GroveFS\grovefs-win.exe` 与 `C:\etc\grovefs\roster.key` 前，先按 `Ctrl-C` 卸载。

## 场景演示：多客户端读写与只读挂载

下面在 macOS 上挂载同一视图两次：A 读写，B 只读。两端都加 `--no-cache`，避免内核缓存影响即时可见性断言。

终端 A：

```bash
grovefs-mac \
  --manager 10.0.0.5:50055 \
  --roster-key-file /etc/grovefs/roster.key \
  --view team \
  --mount "$HOME/mnt/team-rw" \
  --no-cache
```

终端 B：

```bash
grovefs-mac \
  --manager 10.0.0.5:50055 \
  --roster-key-file /etc/grovefs/roster.key \
  --view team \
  --mount "$HOME/mnt/team-ro" \
  --ro \
  --no-cache
```

在 A 写入，在 B 立即读取：

```bash
# 终端 A
printf 'visible across clients\n' > "$HOME/mnt/team-rw/from-a.txt"

# 终端 B
cat "$HOME/mnt/team-ro/from-a.txt"
# 预期输出：visible across clients
```

在 B 写入应被拒绝：

```bash
# 终端 B
printf 'must fail\n' > "$HOME/mnt/team-ro/should-not-exist.txt"
# 预期：Read-only file system
```

Windows 客户端同样有 `--no-cache` / `--cache-ttl`，作用面只在**元数据**：它把 WinFsp 的 `security_timeout` / `dir_info_timeout` / `file_info_timeout` 压到 0（或 TTL），而这个挂载的**字节**本来就没有客户端缓存——每一次 `read` 回调都直接打到 data-server。因此需要严格、可重复的即时可见测试时，两端都可以加 `--no-cache`；Linux 主项目客户端仍是首选的对照面。

## 环境要求与依赖

| 平台 | 系统要求 | 构建依赖 | 运行依赖 |
| --- | --- | --- | --- |
| macOS | 受 macFUSE 4.x 支持的 macOS；Apple Silicon 需在“系统设置 → 隐私与安全性”批准内核扩展 | Rust 稳定版、Xcode Command Line Tools、`pkgconf` | macFUSE 4.x |
| Windows | 受 WinFsp 2.1 支持的 Windows，建议 Windows 10/11 x86_64 | Rust 稳定版、MSVC 或 LLVM-MinGW、libclang、Windows SDK | WinFsp 2.1 |
| Linux | 正式使用主项目 `grovefs`；本仓 `grovefs-mac` 可用于测试 | Rust 稳定版；默认 fuser 纯 Rust 路径不要求系统 libfuse 开发包 | `/dev/fuse`、`fusermount` 或 `fusermount3`；建议内核 4.6+ |

网络方面，客户端需要能够访问 manager、meta-server 和 data-server 的声明地址。常见约定为 manager `50055`、data-server `50100`、meta-server `50110`。

版本兼容方面，GroveFS 当前 framed protocol 不携带独立版本号，兼容性由 `M_OPEN` 应答解析严格度决定。升级服务端后，应使用与其配套构建的客户端；本仓 `dist/BUILDINFO.txt` 记录客户端与内核的提交坐标。

## 常见问题 FAQ

| 问题 | 解答 |
| --- | --- |
| 为什么 `dist/grovefs-win` 在 Windows 上不能运行？ | 它是 Linux 上构建的 `cfg(not(windows))` 桩，不是 PE 可执行文件。请在 Windows 上用 WinFsp 2.1 构建 `grovefs-win.exe`。 |
| 为什么 `--meta-server` / `--data-servers` 报未知参数？ | 挂载坐标只能来自 manager 签名的 roster，客户端刻意不接受手敲地址。 |
| 为什么 roster 有多个 data-server 时客户端拒挂？ | 平台客户端 v1 不做条带；随机选一个成员会改变布局。请使用支持条带的 Linux 主项目 `grovefs mount`。 |
| roster 签名验证失败怎么办？ | 检查 `roster.key` 是否来自同一 manager，并确认文件是 64 位十六进制文本、权限为 `0600`。 |
| manager 宕机后现有挂载会断吗？ | 不会。manager 只参与挂载引导；已有挂载直连 meta/data。新挂载会失败。 |
| 跨客户端写入为什么没有立即出现？ | 默认存在内核缓存。macOS 使用 `--no-cache`；默认 TTL 为 2 秒，并依赖服务端失效推送。 |
| macOS 报 macFUSE / mount failed？ | 安装 macFUSE 4.x，批准内核扩展，并确认挂载点是已存在的空目录。 |
| Windows 报 WinFsp 相关错误？ | 安装 WinFsp 2.1，使用受支持的 MSVC 或 LLVM-MinGW 工具链，并确保 `winfsp-x64.dll` 可被加载。 |

## 贡献指南与社区

欢迎提交 issue、文档改进和 pull request。

### 本地开发

```bash
# 先按“5 分钟快速上手”放置好 grovefs 与 grovefs-client 兄弟目录
cd grovefs-client
cargo fmt -p grovefs-mac -p grovefs-win -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

提交代码时请：

- 保持中文与英文文档同步；
- CLI 或协议变化时同步 `docs/usage.html`、`mac/README.md`、`win/README.md`；
- 修改测试数量时同步根 README、`docs/usage.html` 与 `win/README.md` 中的计数；
- 挂载行为或握手变化时重打 `dist/`，更新 `SHA256SUMS.txt` 与 `BUILDINFO.txt`；
- 不在 issue 或日志中粘贴 token、API key、roster key 或数据库密码。

### 报告问题模板

```text
### Summary
简述问题与影响。

### Platform
macOS / Windows / Linux，以及系统版本。

### Versions
- grovefs-client commit:
- grovefs kernel commit:
- macFUSE / WinFsp version:

### Deployment
- manager address:
- deployment name:
- view kind: base / derived / alias / fork
- credential mode: token / API key / DAC (不要粘贴 secret)

### Command
请给出脱敏后的完整命令。

### Expected / Actual
预期行为与实际行为。

### Logs
粘贴挂载横幅、错误信息与相关服务端日志。
```

### 社区链接

- GitHub Issues：[TechWander/GroveFS-Client/issues](https://github.com/TechWander/GroveFS-Client/issues)
- Gitee Issues：[techwanderer/grovefs-client/issues](https://gitee.com/techwanderer/grovefs-client/issues)
- GroveFS 主项目：[GitHub](https://github.com/TechWander/GroveFS) · [Gitee](https://gitee.com/techwanderer/grovefs)
- 完整使用手册：[`docs/usage.html`](docs/usage.html)

## 许可证

本仓库以 [Apache License 2.0](LICENSE) 发布，完整文本见仓库根目录 [`LICENSE`](LICENSE)。

---

## English Version

> **Native macOS and Windows clients for GroveFS: mount remote views like local directories without keeping authoritative metadata or file data on the client.**

`grovefs-client` contains two lightweight, client-only members:

| Member | Kernel bridge | Mount shape | Status |
| --- | --- | --- | --- |
| [`grovefs-mac`](mac/README.md) | macFUSE | Mounts onto an existing directory such as `/Volumes/team` | Working; the same source also mounts on Linux through fuser's pure-Rust path for testing |
| [`grovefs-win`](win/README.md) | WinFsp | Drive letter, directory, or `next` for the first free drive | Working on Windows; non-Windows builds test CLI and mapping logic only |

Both clients speak the same GroveFS server protocol: `meta-server` serves the authoritative view tree and `data-server` serves file bytes. Clients do not run a local metadata database, do not keep `blocks/`, and do not require NFS.

See the self-contained [`docs/usage.html`](docs/usage.html) for every flag, admission gates, view kinds, and troubleshooting details.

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

> No cluster yet? Follow the [GroveFS main project quick start](https://github.com/TechWander/GroveFS#5-分钟快速上手) to launch manager, meta-server, and data-server. Gitee users can visit the [main Gitee repository](https://gitee.com/techwanderer/grovefs).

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
- Update `docs/usage.html`, `mac/README.md`, and `win/README.md` when CLI or protocol behavior changes;
- Update test counts in the root README, `docs/usage.html`, and `win/README.md` when tests are added or removed;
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
- Full usage guide: [`docs/usage.html`](docs/usage.html)

## License

This repository is released under the [Apache License 2.0](LICENSE). See the repository-root [`LICENSE`](LICENSE) file for the full text.
