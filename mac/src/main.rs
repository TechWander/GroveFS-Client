//! `grovefs-mac` — mount a GroveFS *view* at a directory on macOS.
//!
//! The Apple counterpart of `grovefs mount` (Linux) and `grovefs-win`
//! (Windows). It talks to the SAME cluster services over the SAME framed TCP
//! protocol — the central `meta-server` for the authoritative view tree, a
//! `data-server` for object bytes — and serves the result through macFUSE,
//! reusing the real `GroveFS` FUSE implementation (`grovefs::fs_impl`) rather
//! than re-deriving the VFS surface.
//!
//! The library seam: grovefs's `fuse-bridge` feature supplies `fs_impl` +
//! `bwlimit` + the real `libc` shims without the on-disk engine or the cluster
//! servers; `remote-only` supplies `RemoteMeta` + `RemoteBackend` + the wire
//! protocol. Together they are exactly "the client half of `grovefs mount`".
//!
//!   grovefs-mac --manager 10.0.0.5:50055 --roster-key-file /etc/grovefs/roster.key \
//!               --view alice --token s3cr3t --mount /Volumes/alice \
//!               [--ro] [--layout my.rules]
//!
//! The two service coordinates come ONLY from the deployment's `grovefs
//! manager`, resolved once from a signed roster; this client never dials a
//! hand-typed meta-/data-server address.
//!
//! Building for real on macOS needs macFUSE 4.x installed (fuser's build
//! script probes it with pkg-config); see README.

use std::path::PathBuf;

use clap::Parser;
use fuser::{Config as SessionConfig, MountOption, Session, SessionACL};
use grovefs::backend::StorageBackend;
use grovefs::fs_impl::GroveFS;
use grovefs::meta::MetaProvider;
use grovefs::remote::{RemoteBackend, RemoteMeta};

#[derive(Parser, Debug)]
#[command(
    name = "grovefs-mac",
    about = "Mount a GroveFS view as a directory on macOS (macFUSE)"
)]
struct Cli {
    /// Mount bootstrap: the ONLY way this client learns where to connect. Ask
    /// this `grovefs manager` for the deployment's SIGNED roster and take the
    /// two service coordinates from it; the client never dials a hand-typed
    /// meta-/data-server address. Requires `--roster-key-file`: an unverified
    /// roster is an instruction to connect wherever someone else wants. The
    /// manager is consulted once, during the mount — a bootstrap, never a
    /// proxy, so its restart or outage cannot disturb a live mount. Falls back
    /// to env `GROVEFS_MANAGER`.
    #[arg(long, value_name = "HOST:PORT")]
    manager: Option<String>,
    /// Which deployment `--manager` should resolve (default `default`). Falls
    /// back to env `GROVEFS_DEPLOYMENT`.
    #[arg(long, value_name = "NAME")]
    deployment: Option<String>,
    /// The roster VERIFICATION key for `--manager`: a file of 64 hex characters,
    /// the same key the manager signs with as its `--roster-key-file`. A file
    /// rather than a value on purpose — an HMAC key is symmetric, so this is a
    /// secret and a command-line one would land in `ps` and shell history.
    /// Falls back to env `GROVEFS_ROSTER_KEY_FILE`.
    #[arg(long, value_name = "PATH")]
    roster_key_file: Option<PathBuf>,
    /// Which view tree to present at the mount point.
    #[arg(long, value_name = "NAME")]
    view: String,
    /// Cluster access token (matches `meta-server`/`data-server --token`).
    #[arg(long, value_name = "TOKEN", default_value = "")]
    token: String,
    /// Optional per-caller API key `<id>:<secret>` for a server started with
    /// `--require-api-key`. Empty means gate by the static token only. Falls
    /// back to env `GROVEFS_API_KEY` so a secret need not sit in a command
    /// line (argv lands in `ps` and shell history) — the same entry
    /// `grovefs mount` offers, and the one deployments like the cluster's
    /// `~/.grove/mount.env` are wired for.
    #[arg(long = "api-key", value_name = "ID:SECRET", default_value = "")]
    api_key: String,
    /// Existing directory to mount on, e.g. `/Volumes/alice`.
    #[arg(long, value_name = "DIR")]
    mount: PathBuf,
    /// Present the view strictly read-only regardless of what the server allows.
    #[arg(long)]
    ro: bool,
    /// Strict cache coherence for multi-client mounts: disable the kernel
    /// attribute/dentry cache and read file data straight through
    /// (FOPEN_DIRECT_IO), so a peer's writes are visible immediately.
    #[arg(long = "no-cache")]
    no_cache: bool,
    /// Kernel attribute/dentry cache TTL in seconds (default 2). Ignored when
    /// `--no-cache` is set.
    #[arg(long = "cache-ttl", value_name = "SECS", default_value_t = 2)]
    cache_ttl: u64,
    /// Extra fuser/macFUSE options, e.g. allow_root, allow_other,
    /// default_permissions, auto_unmount, volname=GroveFS.
    #[arg(short = 'o', long, num_args = 0..)]
    options: Vec<String>,
    /// Presentation overlay: a rules file that reshapes how THIS mount
    /// displays the view without touching the stored tree (`grovefs layout
    /// show` prints one). Client-side and per-mount, exactly like the kernel
    /// mount's `--layout`: two clients of one view can show different cuts of
    /// the same authoritative data. Writes through the lens land on the real
    /// entries; creating directly inside a synthesized (lens-only) dir is
    /// refused with EPERM.
    #[arg(long)]
    layout: Option<PathBuf>,
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(&cli) {
        eprintln!("grovefs-mac: {e}");
        std::process::exit(1);
    }
}

/// The roster → two-coordinates decision, kept free of I/O so it can be
/// unit-tested on any host.
///
/// `meta` is handed over as the whole ordered list because `RemoteMeta` takes a
/// failover list and walks it in order — dropping a standby would silently
/// weaken HA with no error at all. `data` is deliberately NOT: client-side
/// striping lives in `backend::sharded`, which is `native`-gated, so a
/// `remote-only` build cannot link it. A roster declaring several data members
/// is therefore refused here rather than quietly mounted against one of them:
/// choosing a member on the client's behalf would give this mount a layout
/// other than the one the deployment declared, and that is a correctness call
/// a mount has no business making (`check_layout` in the striped backend exists
/// precisely to refuse this class of mismatch).
fn roster_coords(r: &grovefs::manager::Roster) -> Result<(String, String), String> {
    if r.meta.is_empty() {
        return Err(format!(
            "roster for deployment '{}' carries no meta-server address",
            r.deployment
        ));
    }
    match r.data.as_slice() {
        [] => Err(format!(
            "roster for deployment '{}' carries no data-server address",
            r.deployment
        )),
        [one] => Ok((r.meta.join(","), one.clone())),
        many => Err(format!(
            "roster for deployment '{}' declares {} data servers: this client does not stripe, \
             so it cannot mount this deployment — use the kernel `grovefs mount`, which takes \
             the whole list (dialling one member is a DIFFERENT layout, not a \
             smaller one)",
            r.deployment,
            many.len()
        )),
    }
}

/// The API key, argv first and env second — the kernel mount's entry shape,
/// so a deployment can keep the secret out of `ps` on every client kind
/// (`run()` uses it on every UNIX host that mounts, Linux test host included).
fn api_key(cli: &Cli) -> String {
    if !cli.api_key.is_empty() {
        return cli.api_key.clone();
    }
    std::env::var("GROVEFS_API_KEY").unwrap_or_default()
}

/// Resolve both service coordinates from the deployment's signed roster.
/// Directly typed service addresses are not a supported client input.
fn resolve_addrs(cli: &Cli) -> std::result::Result<(String, String), Box<dyn std::error::Error>> {
    // Same env fallbacks as `grovefs mount`, so a deployment can set the
    // bootstrap once in the service environment and keep it out of argv.
    let manager = cli
        .manager
        .clone()
        .or_else(|| std::env::var("GROVEFS_MANAGER").ok());
    match &manager {
        Some(mgr) => {
            let key_file = cli
                .roster_key_file
                .clone()
                .or_else(|| {
                    std::env::var("GROVEFS_ROSTER_KEY_FILE")
                        .ok()
                        .map(PathBuf::from)
                })
                .ok_or(
                    "--manager needs --roster-key-file (or GROVEFS_ROSTER_KEY_FILE): an \
                     unverified roster would let someone else choose the addresses we connect to",
                )?;
            let key = grovefs::manager::read_hex_key_file(&key_file)
                .map_err(|e| format!("--roster-key-file {}: {e}", key_file.display()))?;
            let deployment = cli
                .deployment
                .clone()
                .or_else(|| std::env::var("GROVEFS_DEPLOYMENT").ok())
                .unwrap_or_else(|| grovefs::manager::DEFAULT_DEPLOYMENT.to_string());
            // Name the manager that was asked: `lookup`'s own IO error only
            // carries the OS reason, and a bare "Connection refused" does not
            // say WHICH service was unreachable — the explicit-coordinate path
            // has always printed its address, so do not regress next to it.
            let roster = grovefs::manager::lookup(mgr, &deployment, &key)
                .map_err(|e| format!("asking manager {mgr} for deployment '{deployment}': {e}"))?;
            let coords = roster_coords(&roster)?;
            eprintln!(
                "grovefs-mac: bootstrapped from manager {mgr}: deployment '{}' meta [{}] data [{}] (roster epoch {}, expires {})",
                roster.deployment,
                roster.meta.join(","),
                roster.data.join(","),
                roster.epoch,
                roster.expires_at,
            );
            Ok(coords)
        }
        None => Err(
            "a mount resolves its coordinates from the deployment's manager: give --manager \
             HOST:PORT (or GROVEFS_MANAGER) with --roster-key-file PATH; this client no longer \
             dials a hand-typed meta-/data-server address"
                .into(),
        ),
    }
}

fn run(cli: &Cli) -> std::result::Result<(), Box<dyn std::error::Error>> {
    // macFUSE requires an EXISTING mount point (it mounts *onto* a directory,
    // unlike a drive letter); creating one silently would leave an empty dir
    // behind on a failed mount, so refuse early with a clear message.
    let mountpoint = &cli.mount;
    let md = std::fs::metadata(mountpoint).map_err(|e| {
        format!(
            "mount point {} is not usable: {e} (create an empty directory first)",
            mountpoint.display()
        )
    })?;
    if !md.is_dir() {
        return Err(format!("mount point {} is not a directory", mountpoint.display()).into());
    }

    // 1. Authoritative view tree over the LAN. Both coordinates come from one
    //    signed roster lookup; the client has no direct-address fallback.
    let (meta_addr, data_addr) = resolve_addrs(cli)?;
    let key = api_key(cli);
    let rm = RemoteMeta::new_with_creds(
        &meta_addr,
        &cli.view,
        &cli.token,
        // self-reported audit uid; access control is the token / API key.
        grovefs::platform::getuid(),
        &key,
    )?;
    // The `M_OPEN` ack is the mount's contract, and this client reads the SAME
    // capability bytes the Linux `grovefs mount` does: [0] marks a read-only
    // view (a server-side DERIVED lens, or a read-only API key) — the whole
    // mount is read-only; [2] marks a FORK — the tree is writable, the CONTENT
    // is shared with the base view, so writes/truncates must come back EROFS.
    // Handing a fork out as fully writable is not a cosmetic miss: the server
    // does not gate the byte stream, so this layer is the only enforcement
    // (see the version-consistency note in the kernel manual §15.1).
    let view_ro = rm.is_readonly_view();
    let content_ro = rm.is_content_ro_view();
    // Data-Access Capability for a `data-server --data-access-key`: minted by
    // the meta-server at `M_OPEN`, replayed verbatim on every data-plane
    // `OP_OPEN`. Empty when the deployment issues none (pre-DAC path).
    let dac = rm.data_access_capability();
    match rm.def_kind() {
        "fork" => eprintln!(
            "grovefs-mac: fork view '{v}' of base '{b}': independent tree — structure writable, content read-only (EROFS)",
            v = cli.view,
            b = rm.def_base_view()
        ),
        "derived" => eprintln!(
            "grovefs-mac: derived view '{v}' over base '{b}': read-only lens — write to base view '{b}'",
            v = cli.view,
            b = rm.def_base_view()
        ),
        "alias" => eprintln!(
            "grovefs-mac: alias view '{v}' resolves to real view '{r}' (full tree, writable)",
            v = cli.view,
            r = rm.resolved_view()
        ),
        _ => {}
    }
    let meta: std::sync::Arc<dyn MetaProvider> = std::sync::Arc::new(rm);

    // 2. Object bytes over the LAN (single data-server; no striping in v1 —
    //    `backend::sharded` is `native`-gated, so a client build cannot link it;
    //    a roster declaring several members is refused by `roster_coords`).
    let backend: std::sync::Arc<dyn StorageBackend> = std::sync::Arc::new(
        RemoteBackend::new_with_dac(&data_addr, &cli.token, &key, &dac)?,
    );

    // 2b. Optional presentation lens: the SAME client-side overlay the kernel
    //     mount builds from `--layout` (layout is unconditional in the library,
    //     so a remote-only build links it). It reshapes only this mount's
    //     display tree; the stored tree and every other client are untouched,
    //     and entries keep their real inodes, so data IO passes straight
    //     through — which is why wrapping the META half is the whole wiring.
    let meta: std::sync::Arc<dyn MetaProvider> = match &cli.layout {
        Some(f) => {
            let rules = grovefs::layout::LayoutRules::parse_file(f)
                .map_err(|e| format!("bad layout file {}: {e}", f.display()))?;
            eprintln!(
                "grovefs-mac: layout overlay {}: {} hide, {} only, {} reloc rule(s)",
                f.display(),
                rules.hide.len(),
                rules.only.len(),
                rules.reloc.len(),
            );
            std::sync::Arc::new(grovefs::layout::LayoutMeta::new(meta, rules))
        }
        None => meta,
    };

    // 3. Read-only is the CLI flag, an `-o ro`, or a server-side derived lens.
    let o_ro = cli.options.iter().any(|s| s == "ro");
    let read_only = cli.ro || o_ro || view_ro;

    // The SAME FUSE implementation `grovefs mount` uses, fed the remote seam.
    // `content_ro` is forwarded verbatim, so the fork gets the kernel-mount
    // behaviour for free: EROFS on write/truncate, no writeback-cache
    // negotiation (the refusal lands on the first `write(2)`), while
    // mkdir/rename/unlink/chmod stay served.
    let fs = GroveFS::new(
        meta,
        backend,
        read_only,
        content_ro,
        cli.no_cache,
        true, // READDIRPLUS
        cli.cache_ttl,
        0, // no client-side bandwidth cap
        0,
    );

    // 4. Session config. macFUSE names the volume in Finder via `volname=`;
    //    other options pass through exactly like `grovefs mount -o`.
    let mut cfg = SessionConfig::default();
    cfg.mount_options
        .push(MountOption::FSName(format!("grovefs:{}", cli.view)));
    if read_only {
        cfg.mount_options.push(MountOption::RO);
    }
    #[cfg(target_os = "macos")]
    cfg.mount_options
        .push(MountOption::CUSTOM(format!("volname=GroveFS-{}", cli.view)));
    for raw in &cli.options {
        match raw.as_str() {
            "allow_root" => cfg.acl = SessionACL::RootAndOwner,
            "allow_other" => cfg.acl = SessionACL::All,
            "default_permissions" => cfg.mount_options.push(MountOption::DefaultPermissions),
            "auto_unmount" => cfg.mount_options.push(MountOption::AutoUnmount),
            "ro" => {
                if !cfg.mount_options.contains(&MountOption::RO) {
                    cfg.mount_options.push(MountOption::RO);
                }
            }
            other => cfg
                .mount_options
                .push(MountOption::CUSTOM(other.to_string())),
        }
    }

    // 5. Mount, then serve. `run()` is the blocking loop; Ctrl-C takes the
    //    mount down through the callable unmounter so macFUSE releases the
    //    mount point instead of leaving a stale volume behind.
    let mut session = Session::new(fs, mountpoint, &cfg).map_err(|e| {
        if cfg!(target_os = "macos") {
            format!(
                "mount failed: {e} — is macFUSE installed and its kernel extension \
                 approved? (`brew install --cask macfuse`)"
            )
        } else {
            format!("mount failed: {e}")
        }
    })?;
    let mut unmounter = session.unmount_callable();
    let mounted_at = mountpoint.clone();
    ctrlc::set_handler(move || {
        // A refused unmount is not nothing: the process is about to exit while
        // macFUSE still holds the mount point, which is exactly the stale volume
        // every later mount (and Finder) trips over. The handler has nowhere to
        // propagate an error, so the floor is one loud line saying so and naming
        // the way out — with the real path in it, so the fix is pasteable.
        if let Err(e) = unmounter.unmount() {
            eprintln!(
                "grovefs-mac: unmount on Ctrl-C FAILED: {e} — {} is likely still mounted; \
                 force it off (`diskutil unmount force {}`) before remounting",
                mounted_at.display(),
                mounted_at.display(),
            );
        }
    })?;

    eprintln!(
        "grovefs-mac: mounted view '{}' at {} (read-only: {read_only}, content read-only: {content_ro}) — press Ctrl-C to unmount",
        cli.view,
        mountpoint.display()
    );
    session.run()?;
    eprintln!("grovefs-mac: unmounted {}", mountpoint.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{api_key, resolve_addrs, roster_coords, Cli};
    use clap::error::ErrorKind;
    use clap::Parser;
    use grovefs::manager::Roster;
    use std::path::PathBuf;

    /// Env-mutating tests share this lock: `GROVEFS_API_KEY` is process-wide
    /// and cargo runs these in parallel threads, so an unlocked set_var could
    /// be seen by the sibling assertion and make the pair flaky.
    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn base_cli(api_key: &str) -> Cli {
        Cli::try_parse_from([
            "grovefs-mac",
            "--manager",
            "10.0.0.5:50055",
            "--view",
            "alice",
            "--mount",
            "/tmp/m",
            "--api-key",
            api_key,
        ])
        .unwrap()
    }

    /// `--api-key` wins when given; the env is only the fallback, never an
    /// override (a typed flag that silently did nothing would be worse than
    /// the old argv-only shape, which at least did what it said).
    #[test]
    fn api_key_argv_beats_the_env_fallback() {
        let _g = env_guard();
        // SAFETY: single test thread holds `env_guard`, and nothing else in
        // this binary touches the environment while the guard is held.
        unsafe { std::env::set_var("GROVEFS_API_KEY", "7:fromenv") };
        assert_eq!(api_key(&base_cli("1:fromargv")), "1:fromargv");
        assert_eq!(api_key(&base_cli("")), "7:fromenv");
        unsafe { std::env::remove_var("GROVEFS_API_KEY") };
        assert_eq!(api_key(&base_cli("")), "");
        unsafe { std::env::set_var("GROVEFS_API_KEY", "7:fromenv") };
        let noflag = Cli::try_parse_from([
            "grovefs-mac",
            "--manager",
            "10.0.0.5:50055",
            "--view",
            "alice",
            "--mount",
            "/tmp/m",
        ])
        .unwrap();
        assert_eq!(api_key(&noflag), "7:fromenv");
        unsafe { std::env::remove_var("GROVEFS_API_KEY") };
    }

    /// The layout lens is a real flag with a real path, and a missing/renamed
    /// flag would silently drop the per-mount presentation contract the kernel
    /// mount promises (the lens itself is covered e2e; this pins the CLI).
    #[test]
    fn layout_is_an_optional_path_flag() {
        let cli = Cli::try_parse_from([
            "grovefs-mac",
            "--manager",
            "10.0.0.5:50055",
            "--view",
            "alice",
            "--mount",
            "/tmp/m",
            "--layout",
            "my.rules",
        ])
        .unwrap();
        assert_eq!(cli.layout, Some(PathBuf::from("my.rules")));
        let plain = Cli::try_parse_from([
            "grovefs-mac",
            "--manager",
            "10.0.0.5:50055",
            "--view",
            "alice",
            "--mount",
            "/tmp/m",
        ])
        .unwrap();
        assert_eq!(plain.layout, None);
    }

    /// The manager is the ONLY coordinate source now: it parses alone, and the
    /// retired hand-typed address flags are rejected outright (not merely
    /// conflicting). The kernel board proves the roster path against a live
    /// manager for whichever binary it mounts; these pin the CLI shape for each
    /// shell without a network.
    #[test]
    fn manager_alone_is_a_complete_coordinate_source() {
        let cli = Cli::try_parse_from([
            "grovefs-mac",
            "--manager",
            "10.0.0.5:50055",
            "--view",
            "alice",
            "--mount",
            "/tmp/m",
        ])
        .unwrap();
        assert_eq!(cli.manager.as_deref(), Some("10.0.0.5:50055"));
        // The key file is deliberately NOT clap-required: the reason it is needed
        // (an unverified roster lets someone else choose where we connect) is
        // spelled out at resolution time, and GROVEFS_ROSTER_KEY_FILE is a legal
        // way to supply it, which a `required` flag could not express.
        assert!(cli.roster_key_file.is_none());
    }

    #[test]
    fn typed_addresses_are_no_longer_accepted_at_all() {
        for other in ["--meta-addr", "--data-addr"] {
            let err = Cli::try_parse_from([
                "grovefs-mac",
                "--manager",
                "10.0.0.5:50055",
                other,
                "10.0.0.9:50111",
                "--view",
                "alice",
                "--mount",
                "/tmp/m",
            ])
            .unwrap_err();
            assert_eq!(err.kind(), ErrorKind::UnknownArgument, "{other}: {err}");
        }
    }

    /// Verification comes before the request, and this pins the ORDER rather
    /// than the text: `lookup` failures are wrapped as "asking manager …", so a
    /// refusal that does not carry that prefix proves nothing was ever sent.
    /// Nothing listens on 127.0.0.1:1, which is what makes the order observable
    /// without a cluster (the kernel board checks the same refusal against a live
    /// manager, for the one binary it actually mounts).
    #[test]
    fn a_manager_without_a_key_is_refused_before_it_is_asked() {
        let cli = Cli::try_parse_from([
            "grovefs-mac",
            "--manager",
            "127.0.0.1:1",
            "--view",
            "alice",
            "--mount",
            "/tmp/m",
        ])
        .unwrap();
        let err = resolve_addrs(&cli).unwrap_err().to_string();
        assert!(err.contains("--roster-key-file"), "{err}");
        assert!(
            !err.contains("asking manager"),
            "the manager was contacted: {err}"
        );
    }

    fn roster(meta: &[&str], data: &[&str]) -> Roster {
        Roster {
            deployment: "prod".into(),
            meta: meta.iter().map(|s| s.to_string()).collect(),
            data: data.iter().map(|s| s.to_string()).collect(),
            epoch: 7,
            issued_at: 1,
            expires_at: 2,
        }
    }

    #[test]
    fn one_of_each_is_taken_verbatim() {
        let (m, d) = roster_coords(&roster(&["10.0.0.1:50111"], &["10.0.0.1:50110"])).unwrap();
        assert_eq!(m, "10.0.0.1:50111");
        assert_eq!(d, "10.0.0.1:50110");
    }

    /// Dropping a standby from the meta list would weaken HA silently — the
    /// whole ordered list has to reach `RemoteMeta`.
    #[test]
    fn the_whole_meta_failover_list_survives() {
        let (m, d) = roster_coords(&roster(
            &["10.0.0.1:50111", "10.0.0.2:50111"],
            &["10.0.0.1:50110"],
        ))
        .unwrap();
        assert_eq!(m, "10.0.0.1:50111,10.0.0.2:50111");
        assert_eq!(d, "10.0.0.1:50110");
    }

    /// This build cannot link `backend::sharded`, so a striped roster must be
    /// an error rather than a mount against an arbitrary one of the members.
    #[test]
    fn a_striped_data_roster_is_refused() {
        let err = roster_coords(&roster(
            &["10.0.0.1:50111"],
            &["10.0.0.1:50110", "10.0.0.2:50110"],
        ))
        .unwrap_err();
        assert!(err.contains("does not stripe"), "{err}");
        assert!(err.contains("2 data servers"), "{err}");
    }

    #[test]
    fn an_incomplete_roster_is_refused() {
        assert!(roster_coords(&roster(&[], &["10.0.0.1:50110"]))
            .unwrap_err()
            .contains("no meta-server"));
        assert!(roster_coords(&roster(&["10.0.0.1:50111"], &[]))
            .unwrap_err()
            .contains("no data-server"));
    }
}
