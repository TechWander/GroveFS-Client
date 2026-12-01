//! `grovefs-win` — mount a GroveFS *view* as a native Windows drive via WinFsp.
//!
//! This is the Windows counterpart of `grovefs mount` on Linux. It talks to the
//! SAME cluster services over the SAME framed TCP protocol — the central
//! `meta-server` (authoritative view tree) and a `data-server` (object bytes) —
//! but presents the result through WinFsp's signed kernel driver instead of
//! FUSE, so it appears as an ordinary drive letter in Explorer / any Win32 app.
//!
//! The library seam that makes this possible is grovefs's `remote-only`
//! feature: `RemoteMeta` + `RemoteBackend` + `proto` build with neither `fuser`
//! nor `libc` in the graph, so a Windows target links cleanly. The translation
//! logic that needs no WinFsp type lives in [`mapping`] (host-tested); the
//! WinFsp callback surface lives in [`fs`] (`#[cfg(windows)]` only).
//!
//!   grovefs-win --manager 10.0.0.5:50055 --roster-key-file C:\\grovefs\\roster.key \\
//!               --view alice --token s3cr3t --mount next
//!
//! The two service coordinates come ONLY from the deployment's `grovefs
//! manager`, resolved once from a signed roster; this client never dials a
//! hand-typed meta-/data-server address.

use std::path::PathBuf;

// WinFsp-free logic, always compiled so it is unit-testable on any host. Its
// helpers are consumed by `fs.rs` on Windows and by the tests everywhere; on a
// non-Windows, non-test build they are simply unused.
#[allow(dead_code)]
mod mapping;

#[cfg(windows)]
mod fs;

use clap::Parser;

#[derive(Parser, Debug)]
#[command(
    name = "grovefs-win",
    about = "Mount a GroveFS view as a Windows drive (WinFsp)"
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
    /// the same key the manager signs with as its own `--roster-key-file`. A
    /// file rather than a value on purpose — an HMAC key is symmetric, so this
    /// is a secret that does not belong in a command line. Falls back to env
    /// `GROVEFS_ROSTER_KEY_FILE`.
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
    /// line (argv is visible in the process listing and shell history) — the
    /// same entry `grovefs mount` offers, so one deployment env file can serve
    /// every client kind.
    #[arg(long = "api-key", value_name = "ID:SECRET", default_value = "")]
    api_key: String,
    /// Where to mount: a drive letter (`M:`), a directory path, or `next` for
    /// the first free drive letter.
    #[arg(long, value_name = "MOUNT")]
    mount: String,
    /// Present the view strictly read-only regardless of what the server allows.
    #[arg(long)]
    ro: bool,
    /// Presentation overlay: a rules file that reshapes how THIS mount displays
    /// the view without touching the stored tree (`grovefs layout show` prints
    /// one). Client-side and per-mount, exactly like the kernel mount's and the
    /// mac mount's `--layout`: two clients of one view can show different cuts of
    /// the same authoritative data, and writes through the lens still land on the
    /// real entries.
    #[arg(long)]
    layout: Option<PathBuf>,
    /// Strict cache coherence for multi-client mounts: let WinFsp keep no
    /// directory/file metadata, so a peer's write is visible on the next query.
    /// This client already reads BYTES straight through — every `read` callback
    /// goes to the data server — so this is the metadata half of the mac mount's
    /// identical `--no-cache`.
    #[arg(long = "no-cache")]
    no_cache: bool,
    /// How long WinFsp may cache directory/file metadata, in seconds (default 2).
    /// Ignored when `--no-cache` is set; same knob, same default as mac/Linux.
    #[arg(long = "cache-ttl", value_name = "SECS", default_value_t = 2)]
    cache_ttl: u64,
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(&cli) {
        eprintln!("grovefs-win: {e}");
        std::process::exit(1);
    }
}

/// WinFsp's metadata cache lifetime, in milliseconds, from the two cache flags.
///
/// `--no-cache` wins over `--cache-ttl`: someone asking for strict coherence
/// means "zero", whatever TTL is also on the line. The multiplication saturates
/// and clamps instead of truncating, because WinFsp takes a `u32` of ms and
/// `--cache-ttl 4294968` — the first second that no longer fits — must read as
/// "revalidate essentially never" rather than wrapping to 704 ms. Same seam as
/// the coordinate helpers: the mount that consumes this is `#[cfg(windows)]`, so
/// the decision lives where a Linux host can still run it.
#[cfg(any(windows, test))]
fn meta_cache_ms(no_cache: bool, ttl_secs: u64) -> u32 {
    if no_cache {
        0
    } else {
        ttl_secs
            .saturating_mul(1000)
            .min(u64::from(u32::MAX))
            .try_into()
            .unwrap_or(u32::MAX)
    }
}

// The coordinate resolution is WinFsp-free, so it is compiled for the tests on
// any host and only ever called from the Windows mount path (which is why it is
// gated `any(windows, test)` rather than always present).

/// The roster → two-coordinates decision, kept free of I/O so it can be
/// unit-tested on any host.
///
/// `meta` is handed over as the whole ordered list because `RemoteMeta` takes a
/// failover list and walks it in order — dropping a standby would silently
/// weaken HA with no error at all. `data` is deliberately NOT: client-side
/// striping lives in `backend::sharded`, which is `native`-gated, so a
/// `remote-only` build cannot link it. A roster declaring several data members
/// is therefore refused rather than quietly mounted against one of them:
/// choosing a member on the client's behalf would give this mount a layout
/// other than the one the deployment declared, and that is a correctness call
/// a mount has no business making (`check_layout` in the striped backend exists
/// precisely to refuse this class of mismatch).
#[cfg(any(windows, test))]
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

/// Resolve both service coordinates from the deployment's signed roster.
/// Directly typed service addresses are not a supported client input.
///
/// `allow(dead_code)`: its caller lives in the `#[cfg(windows)]` mount path, so
/// a Linux test build compiles it (for the `roster_coords` coverage below)
/// without ever calling it.
#[cfg(any(windows, test))]
#[allow(dead_code)]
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
                "grovefs-win: bootstrapped from manager {mgr}: deployment '{}' meta [{}] data [{}] (roster epoch {}, expires {})",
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

/// The API key, argv first and env second — the kernel mount's entry shape,
/// so the same `GROVEFS_API_KEY` a deployment exports for `grovefs mount`
/// works here too and the secret stays out of the process listing.
///
/// `cfg(any(windows, test))` for the same reason as `resolve_addrs`: its
/// caller lives in the `#[cfg(windows)]` mount path, while the test on any
/// host pins the resolution directly.
#[cfg(any(windows, test))]
fn api_key(cli: &Cli) -> String {
    if !cli.api_key.is_empty() {
        return cli.api_key.clone();
    }
    std::env::var("GROVEFS_API_KEY").unwrap_or_default()
}

// ---- Windows: the real WinFsp mount path ---------------------------------

#[cfg(windows)]
fn run(cli: &Cli) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::sync::mpsc;
    use std::sync::Arc;

    use fs::GroveWinFs;
    use grovefs::backend::StorageBackend;
    use grovefs::meta::MetaProvider;
    use grovefs::remote::{RemoteBackend, RemoteMeta};
    use winfsp::host::{FileSystemHost, MountPoint, VolumeParams};
    use winfsp::winfsp_init;

    // Initialize the WinFsp runtime; the returned token must outlive the host.
    let _init = winfsp_init()?;

    // 1. Authoritative view tree over the LAN. Both coordinates come from one
    //    signed roster lookup; the client has no direct-address fallback.
    let (meta_addr, data_addr) = resolve_addrs(cli)?;
    let key = api_key(cli);
    let rm = RemoteMeta::new_with_creds(
        &meta_addr, &cli.view, &cli.token,
        // self-reported audit uid; the Windows client has no POSIX uid.
        0, &key,
    )?;
    // The `M_OPEN` ack is the mount's contract, and the same three capability
    // bytes the Linux `grovefs mount` reads drive this mount:
    //   [0] read-only view (a server-side DERIVED lens, or a read-only key),
    //   [2] FORK view — its tree is the caller's to organize, its BYTES are the
    //       base's, so content writes come back `EROFS`.
    // A pre-three-byte client that ignored byte [2] would hand out a "writable"
    // fork mount whose writes the server does not gate (see USAGE §15.1), so
    // this client must keep parsing the ack as it grows.
    let view_ro = rm.is_readonly_view();
    let content_ro = rm.is_content_ro_view();
    // Data-Access Capability for a `data-server --data-access-key`: minted by
    // the meta-server at `M_OPEN`, replayed verbatim on every data-plane
    // `OP_OPEN`. Empty when the deployment issues none — the pre-DAC path.
    // Forwarding it is what lets a mount that passed a genuine meta admission
    // reach the data plane at all once the server starts verifying.
    let dac = rm.data_access_capability();
    // What the mounted name resolved to, so the operator sees the contract at
    // mount time rather than inferring it from the first failing write.
    match rm.def_kind() {
        "fork" => eprintln!(
            "grovefs-win: fork view '{v}' of base '{b}': independent tree — structure writable, content read-only",
            v = cli.view,
            b = rm.def_base_view()
        ),
        "derived" => eprintln!(
            "grovefs-win: derived view '{v}' over base '{b}': read-only lens — write to the base view",
            v = cli.view,
            b = rm.def_base_view()
        ),
        "alias" => eprintln!(
            "grovefs-win: alias view '{v}' resolves to real view '{r}' (full tree, writable)",
            v = cli.view,
            r = rm.resolved_view()
        ),
        _ => {}
    }
    let meta: Arc<dyn MetaProvider> = Arc::new(rm);

    // 2a. Optional presentation lens — the same client-side overlay the kernel
    //     mount and `grovefs-mac` build; `grovefs::layout` is unconditional in
    //     the library, so a `remote-only` link has it. Wrapping the META half is
    //     the whole wiring: a lens override rewrites only a node's display
    //     name/parent, its `data_ref` survives, and this volume opens objects by
    //     that key (`open_ctx` in fs.rs), so bytes still land on the real object.
    let meta: Arc<dyn MetaProvider> = match &cli.layout {
        Some(f) => {
            let rules = grovefs::layout::LayoutRules::parse_file(f)
                .map_err(|e| format!("bad layout file {}: {e}", f.display()))?;
            eprintln!(
                "grovefs-win: layout overlay {}: {} hide, {} only, {} reloc rule(s)",
                f.display(),
                rules.hide.len(),
                rules.only.len(),
                rules.reloc.len(),
            );
            Arc::new(grovefs::layout::LayoutMeta::new(meta, rules))
        }
        None => meta,
    };

    // 2. Object bytes over the LAN (single data-server; no striping in v1 — the
    //    sharded backend is `native`-gated, so a `remote-only` client cannot
    //    link it; a roster declaring several members is refused by
    //    `roster_coords`, so exactly one data address reaches this backend).
    let backend: Arc<dyn StorageBackend> = Arc::new(RemoteBackend::new_with_dac(
        &data_addr, &cli.token, &key, &dac,
    )?);

    // 3. Two independent gates, exactly as the Linux mount splits them:
    //    the WHOLE volume is read-only for `--ro` or a derived lens; a FORK
    //    keeps its tree writable and refuses CONTENT writes instead.
    let read_only = cli.ro || view_ro;
    let fs = GroveWinFs::new(meta, backend, read_only, content_ro);

    // 4. Volume shape. WinFsp needs a filesystem id + sane geometry.
    //
    //    WinFsp serves the metadata we hand it out of its own caches for these
    //    many milliseconds, which is the Windows equivalent of the kernel mount's
    //    attribute/dentry TTL. See [`meta_cache_ms`] for how the two flags turn
    //    into that number.
    let meta_cache_ms = meta_cache_ms(cli.no_cache, cli.cache_ttl);
    let mut vp = VolumeParams::new();
    vp.filesystem_name("GroveFs")
        .sector_size(4096)
        .sectors_per_allocation_unit(1)
        .max_component_length(255)
        // Generous volume timeout so a slow LAN round-trip is not mis-read as a
        // hang; the metadata caches below are the mount's own `--cache-ttl`.
        .volume_info_timeout(3000)
        .security_timeout(meta_cache_ms)
        .dir_info_timeout(meta_cache_ms)
        .file_info_timeout(meta_cache_ms)
        .case_preserved_names(true)
        .case_sensitive_search(false)
        .unicode_on_disk(true)
        .persistent_acls(false)
        .reparse_points(false)
        .named_streams(false)
        .read_only_volume(read_only);

    let mut host = FileSystemHost::new(vp, fs)?;

    // 5. Mount, then start the dispatcher (WinFsp serves IRPs on its own
    //    worker threads). `host` is kept alive until Ctrl-C, and its `Drop`
    //    stops the dispatcher and removes the mount point.
    let mount_arg = &cli.mount;
    if mount_arg.eq_ignore_ascii_case("next") {
        host.mount(MountPoint::NextFreeDrive)?;
    } else {
        host.mount(mount_arg.as_str())?;
    }
    host.start()?;
    eprintln!(
        "grovefs-win: mounted view '{}' at {mount_arg} (read-only: {read_only}, content read-only: {content_ro}) — press Ctrl-C to unmount",
        cli.view
    );

    // Block until Ctrl-C; the unmount then happens as `host` is dropped.
    let (tx, rx) = mpsc::channel();
    ctrlc::set_handler(move || {
        let _ = tx.send(());
    })?;
    let _ = rx.recv();
    eprintln!("grovefs-win: unmounting {mount_arg}");
    Ok(())
}

// ---- Non-Windows: a compiling stub (WinFsp does not exist here) -----------

#[cfg(not(windows))]
fn run(cli: &Cli) -> std::result::Result<(), Box<dyn std::error::Error>> {
    // The `grovefs-win` binary mounts through WinFsp, which is Windows-only;
    // on other hosts the crate still builds (for `cargo test` of the pure
    // [`mapping`] logic) but cannot mount. Echo the parsed configuration so a
    // caller sees the CLI is wired correctly, then exit.
    Err(format!(
        "grovefs-win mounts via WinFsp and only runs on Windows \
         (parsed: --manager {}; \
         to test on this host run `cargo test`)",
        cli.manager.as_deref().unwrap_or("-"),
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::{api_key, meta_cache_ms, resolve_addrs, roster_coords, Cli};
    use clap::error::ErrorKind;
    use clap::Parser;
    use grovefs::manager::Roster;
    use std::path::Path;

    /// Env-mutating tests share this lock: `GROVEFS_API_KEY` is process-wide
    /// and cargo runs these in parallel threads, so an unlocked set_var could
    /// be seen by the sibling assertion and make the pair flaky.
    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The same credential-entry contract the mac shell pins: `--api-key`
    /// wins when given, `GROVEFS_API_KEY` is the fallback (out of argv, into
    /// no `ps`), and neither is ever an override of the other. Duplicated per
    /// shell on purpose — this is the one CLI surface no board ever mounts on
    /// the Windows side.
    #[test]
    fn api_key_argv_beats_the_env_fallback() {
        let _g = env_guard();
        let typed = Cli::try_parse_from([
            "grovefs-win",
            "--manager",
            "10.0.0.5:50055",
            "--view",
            "alice",
            "--mount",
            "M:",
            "--api-key",
            "1:fromargv",
        ])
        .unwrap();
        let empty = Cli::try_parse_from([
            "grovefs-win",
            "--manager",
            "10.0.0.5:50055",
            "--view",
            "alice",
            "--mount",
            "M:",
        ])
        .unwrap();
        // SAFETY: single test thread holds `env_guard`, and nothing else in
        // this binary touches the environment while the guard is held.
        unsafe { std::env::set_var("GROVEFS_API_KEY", "7:fromenv") };
        assert_eq!(api_key(&typed), "1:fromargv");
        assert_eq!(api_key(&empty), "7:fromenv");
        unsafe { std::env::remove_var("GROVEFS_API_KEY") };
        assert_eq!(api_key(&empty), "");
    }

    /// The three flags that closed the capability gap against the mac shell, plus
    /// the arithmetic behind one of them. `--layout` only takes effect inside the
    /// `#[cfg(windows)]` mount no Linux host ever runs, so what CAN be pinned
    /// here is that the flags parse the way the mac shell's do and that the TTL
    /// lands in WinFsp's `u32` of milliseconds without wrapping: a default
    /// drifting off 2 s, or `--cache-ttl 4294968` coming out as a 704 ms cache,
    /// is otherwise a real-Windows-only surprise.
    #[test]
    fn the_lens_and_cache_flags_parse_and_the_ttl_clamps_instead_of_wrapping() {
        let plain = Cli::try_parse_from([
            "grovefs-win",
            "--manager",
            "10.0.0.5:50055",
            "--view",
            "alice",
            "--mount",
            "M:",
        ])
        .unwrap();
        assert_eq!(plain.layout, None);
        assert!(!plain.no_cache);
        assert_eq!(plain.cache_ttl, 2, "same default as the mac shell");
        assert_eq!(meta_cache_ms(plain.no_cache, plain.cache_ttl), 2000);

        let lens = Cli::try_parse_from([
            "grovefs-win",
            "--manager",
            "10.0.0.5:50055",
            "--view",
            "alice",
            "--mount",
            "M:",
            "--layout",
            "my.rules",
            "--cache-ttl",
            "9",
        ])
        .unwrap();
        assert_eq!(lens.layout.as_deref(), Some(Path::new("my.rules")));
        assert_eq!(meta_cache_ms(lens.no_cache, lens.cache_ttl), 9000);

        // `--no-cache` wins over a TTL that happens to be on the line too.
        let strict = Cli::try_parse_from([
            "grovefs-win",
            "--manager",
            "10.0.0.5:50055",
            "--view",
            "alice",
            "--mount",
            "M:",
            "--no-cache",
            "--cache-ttl",
            "9",
        ])
        .unwrap();
        assert!(strict.no_cache);
        assert_eq!(meta_cache_ms(strict.no_cache, strict.cache_ttl), 0);

        // u32 milliseconds run out at ~49.7 days. 4 294 967 s is the largest TTL
        // that still fits; past that point the value has to stick at "revalidate
        // essentially never" rather than wrap back down to a small timeout, which
        // is exactly what a bare `as u32` would do.
        assert_eq!(meta_cache_ms(false, 4_294_967), 4_294_967_000);
        assert_eq!(meta_cache_ms(false, 4_294_968), u32::MAX);
        assert_eq!(meta_cache_ms(false, u64::MAX), u32::MAX);
    }

    /// The same CLI contract the mac shell is held to, and the reason it is
    /// duplicated here rather than trusted to look alike: this crate is the one
    /// neither the kernel board nor a Linux host ever mounts, so the only thing
    /// that can catch `--manager` drifting on this side is a test that runs
    /// everywhere. `--manager` parses alone (it owns both coordinates) and the
    /// retired hand-typed address flags are rejected outright, never merely
    /// conflicting.
    #[test]
    fn manager_alone_is_a_complete_coordinate_source() {
        let cli = Cli::try_parse_from([
            "grovefs-win",
            "--manager",
            "10.0.0.5:50055",
            "--view",
            "alice",
            "--mount",
            "M:",
        ])
        .unwrap();
        assert_eq!(cli.manager.as_deref(), Some("10.0.0.5:50055"));
        // Not clap-required on purpose: GROVEFS_ROSTER_KEY_FILE is a legal way to
        // supply the key, and the message explaining why it is needed is written
        // at resolution time.
        assert!(cli.roster_key_file.is_none());
    }

    #[test]
    fn typed_addresses_are_no_longer_accepted_at_all() {
        for other in ["--meta-addr", "--data-addr"] {
            let err = Cli::try_parse_from([
                "grovefs-win",
                "--manager",
                "10.0.0.5:50055",
                other,
                "10.0.0.9:50111",
                "--view",
                "alice",
                "--mount",
                "M:",
            ])
            .unwrap_err();
            assert_eq!(err.kind(), ErrorKind::UnknownArgument, "{other}: {err}");
        }
    }

    /// Verification comes before the request, and this pins the ORDER rather
    /// than the text: `lookup` failures are wrapped as "asking manager …", so a
    /// refusal without that prefix proves nothing was ever sent. Nothing listens
    /// on 127.0.0.1:1, which is what makes the order observable with no cluster
    /// — the only place this half of the symmetry could be checked, since the
    /// kernel board mounts the mac binary.
    #[test]
    fn a_manager_without_a_key_is_refused_before_it_is_asked() {
        let cli = Cli::try_parse_from([
            "grovefs-win",
            "--manager",
            "127.0.0.1:1",
            "--view",
            "alice",
            "--mount",
            "M:",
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
