//! WinFsp-free mapping logic for `grovefs-win`.
//!
//! This module holds every piece of the Windows↔GroveFS translation that does
//! **not** need a WinFsp type: path decomposition, the `FILETIME` epoch math,
//! the stable Windows file-attribute bits, the NTSTATUS codes we return, and
//! the projection of a GroveFS [`NodeInfo`] onto the fields WinFsp wants. It
//! compiles on any host (it only depends on the `grovefs` `remote-only` seam),
//! so the tricky conversions are unit-tested on Linux rather than only inside
//! the `#[cfg(windows)]` glue in [`crate::fs`].
//!
//! The WinFsp-specific layer (`fs.rs`) is deliberately thin: it converts a
//! `U16CStr` name into a Rust `String`, delegates to the pure helpers here,
//! then copies the resulting plain integers into WinFsp's `FileInfo` /
//! `FileSecurity` and wraps NTSTATUS codes as `FspError::NTSTATUS(i32)`.

use grovefs::meta::{MetaError, MetaProvider, NodeInfo, NodeKind, ROOT_INO};
use std::time::{SystemTime, UNIX_EPOCH};

// ---- time ----------------------------------------------------------------

/// Windows `FILETIME` epoch offset: 1601-01-01 expressed in Unix seconds.
/// GroveFS stores `mtime`/`atime`/`ctime` as Unix seconds; WinFsp wants
/// 100-nanosecond intervals since 1601-01-01 (UTC).
pub const WIN_EPOCH_OFFSET_SECS: i64 = 11_644_473_600;

/// Convert Unix seconds to a WinFsp `FILETIME` (100-ns ticks since 1601). A
/// non-positive timestamp (GroveFS uses 0 for "unknown") maps to 0 (null time),
/// which WinFsp renders as "no timestamp".
///
/// Checked arithmetic, because every argument reaching it comes off the wire:
/// [`node_attrs`] feeds `node.mtime`/`atime`/`ctime` straight into the
/// `FileAttrs` a WinFsp callback returns. One absurd timestamp in a view — an
/// `i64` `mtime` some other client wrote, or a source imported with a
/// far-future stamp — would otherwise panic a debug build and silently wrap in a
/// release one, and a panic on that leg takes the mount down with it. Saturating
/// keeps the entry, its name and its size correct and only the date
/// nonsensical, which is what the stored value already is. The multiply happens
/// in `u64`, not `i64`: the FILETIME space is what WinFsp indexes, and clamping
/// to the `i64` ceiling would push the top of a legal round trip
/// (`filetime_to_unix_secs` → `set_basic_info` → back here) onto the sentinel
/// for no benefit.
pub fn unix_secs_to_filetime(t: i64) -> u64 {
    if t <= 0 {
        return 0;
    }
    t.checked_add(WIN_EPOCH_OFFSET_SECS)
        .and_then(|secs| u64::try_from(secs).ok())
        .and_then(|secs| secs.checked_mul(10_000_000))
        .unwrap_or(u64::MAX)
}

/// Inverse of [`unix_secs_to_filetime`]: a `FILETIME` back to Unix seconds. A
/// zero/null `FILETIME` maps to 0.
pub fn filetime_to_unix_secs(t: u64) -> i64 {
    if t == 0 {
        0
    } else {
        (t / 10_000_000) as i64 - WIN_EPOCH_OFFSET_SECS
    }
}

/// Current wall-clock time in Unix seconds (0 if the clock is before 1970).
pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---- Windows file attributes (stable Microsoft bit values) ---------------

/// `FILE_ATTRIBUTE_READONLY` — set for a regular file whose POSIX mode has no
/// owner-write bit, so Explorer presents it as read-only.
pub const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
/// `FILE_ATTRIBUTE_SYSTEM`.
#[allow(dead_code)]
pub const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0000_0004;
/// `FILE_ATTRIBUTE_DIRECTORY`.
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;

// ---- NTSTATUS codes (stable Microsoft values, as i32) --------------------
//
// WinFsp callbacks report outcomes as NTSTATUS. The `winfsp` crate exposes
// `FspError::NTSTATUS(i32)` as a publicly-constructible variant, so we carry
// the handful of codes we return as plain `i32` constants here — that keeps
// this module (and its unit tests) free of the `windows`/`winfsp-sys` crates
// while the `#[cfg(windows)]` glue wraps them with `FspError::NTSTATUS(code)`.

#[allow(dead_code)]
pub const STATUS_UNSUCCESSFUL: i32 = 0xC000_0001u32 as i32;
#[allow(dead_code)]
pub const STATUS_INVALID_PARAMETER: i32 = 0xC000_000Du32 as i32;
pub const STATUS_INVALID_DEVICE_REQUEST: i32 = 0xC000_0010u32 as i32;
pub const STATUS_ACCESS_DENIED: i32 = 0xC000_0022u32 as i32;
pub const STATUS_OBJECT_TYPE_MISMATCH: i32 = 0xC000_0024u32 as i32;
pub const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034u32 as i32;
pub const STATUS_OBJECT_NAME_COLLISION: i32 = 0xC000_0035u32 as i32;
pub const STATUS_OBJECT_PATH_NOT_FOUND: i32 = 0xC000_003Au32 as i32;
pub const STATUS_MEDIA_WRITE_PROTECTED: i32 = 0xC000_00A2u32 as i32;
/// `STATUS_BAD_NETWORK_PATH` — the request reached a server that could not
/// route it to anything. Win32 shows it as `ERROR_BAD_NETPATH` (53), "the
/// network path was not found", which is the honest thing for a drive letter
/// whose view currently has no reachable home instance.
pub const STATUS_BAD_NETWORK_PATH: i32 = 0xC000_00BEu32 as i32;
pub const STATUS_INTERNAL_ERROR: i32 = 0xC000_00E9u32 as i32;
pub const STATUS_DIRECTORY_NOT_EMPTY: i32 = 0xC000_0101u32 as i32;

// ---- path decomposition --------------------------------------------------

/// Split a WinFsp volume-relative path (`\a\b\file.txt`) into its components,
/// dropping the leading separator and any empty segments. A trailing
/// `:stream` alternate-data-stream suffix on the final component is stripped:
/// GroveFS has no named streams, so `\f:foo` addresses the file `\f`.
///
/// The input is already a UTF-8 `String` (the caller converts the `U16CStr`);
/// this is pure string surgery, hence host-testable.
pub fn path_parts(win_path: &str) -> Vec<String> {
    let trimmed = win_path.trim_start_matches('\\');
    let mut parts: Vec<String> = trimmed
        .split('\\')
        .filter(|p| !p.is_empty())
        .map(|p| p.to_string())
        .collect();
    // Strip an alternate-data-stream suffix (`name:stream`) from the last
    // component, then drop the component entirely if only `:` remained.
    if let Some(last) = parts.last_mut() {
        if let Some(colon) = last.find(':') {
            last.truncate(colon);
        }
    }
    parts.retain(|p| !p.is_empty());
    parts
}

// ---- namespace resolution (MetaProvider, so no WinFsp types) -------------

/// The most symlink hops a single path resolution will follow before it calls
/// the chain a loop. Linux uses 40 (`MAXSYMLINKS`); a view is shallow by
/// construction, and a smaller number just bounds the RPCs one `stat` can cost.
pub const MAX_LINK_HOPS: u32 = 8;

/// Split a symlink target into components. Unlike a Win32 path, a target is a
/// POSIX path, so the separator is `/` (and `\` is a legal character in a name).
fn link_parts(target: &str) -> Vec<&str> {
    target.split('/').filter(|p| !p.is_empty()).collect()
}

/// Follow a node's symlink chain to the entry it actually names.
///
/// This volume does not implement reparse points (`main.rs` passes
/// `reparse_points(false)`), so there is no way for a Windows application to
/// ask for the link itself — every query it makes wants the target. Presenting
/// the link as a plain, empty, unopenable file (what this used to do: a symlink
/// has no `data_ref`, so `read` answered `STATUS_INVALID_DEVICE_REQUEST`) made
/// those entries look like corrupt files. Following them is also exactly what
/// the NT path parser does for a filesystem that reports no reparse point.
///
/// Targets resolve relative to the directory holding the link, `..` cannot walk
/// above the view root, and a broken or looping chain answers `None` — which
/// the caller renders as `STATUS_OBJECT_NAME_NOT_FOUND`, the same thing Windows
/// reports for a link that points at nothing.
pub fn deref(meta: &dyn MetaProvider, node: NodeInfo) -> Option<NodeInfo> {
    let mut cur = node;
    for _ in 0..MAX_LINK_HOPS {
        if cur.kind != NodeKind::Symlink {
            return Some(cur);
        }
        let target = cur.link_target.as_deref()?;
        let parts = link_parts(target);
        if parts.is_empty() {
            return None; // an empty target names nothing
        }
        let mut parent = if target.starts_with('/') {
            ROOT_INO
        } else {
            cur.parent_id
        };
        let mut next: Option<NodeInfo> = None;
        for comp in parts {
            match comp {
                "." => continue,
                ".." => {
                    if parent != ROOT_INO {
                        parent = meta.getattr(parent)?.parent_id;
                    }
                    next = meta.getattr(parent);
                    continue;
                }
                _ => {}
            }
            let found = meta.lookup(parent, comp)?;
            parent = found.id;
            next = Some(found);
        }
        // A target made only of `.`/`..` names a directory rather than a leaf:
        // the last place we were standing is the answer.
        cur = match next {
            Some(n) => n,
            None => meta.getattr(parent)?,
        };
    }
    None // the chain did not end inside the budget: a loop, not a file
}

/// Look up one component under `parent` and report what it names.
fn step(meta: &dyn MetaProvider, parent: i64, comp: &str) -> Option<NodeInfo> {
    deref(meta, meta.lookup(parent, comp)?)
}

/// Continue a walk that is already standing in `parent` down `parts`, answering
/// the inode it lands on. An empty `parts` is the current directory, so a walk
/// of a one-component path's parent chain costs zero RPCs.
fn walk(meta: &dyn MetaProvider, mut parent: i64, parts: &[String]) -> Option<i64> {
    for comp in parts {
        parent = step(meta, parent, comp)?.id;
    }
    Some(parent)
}

/// Walk the view tree from the root along `parts`, returning the final node.
/// An empty `parts` resolves to the root. `None` if any component is missing.
///
/// Every component, including the last, is reported as what it points at (see
/// [`deref`]): a link in the middle of a path must be traversable as a directory.
pub fn resolve(meta: &dyn MetaProvider, parts: &[String]) -> Option<NodeInfo> {
    if parts.is_empty() {
        return meta.getattr(ROOT_INO);
    }
    let parent = walk(meta, ROOT_INO, &parts[..parts.len() - 1])?;
    step(meta, parent, &parts[parts.len() - 1])
}

/// Resolve the parent directory inode for a full path's components. A
/// one-component path lives in the root; deeper paths resolve their prefix.
/// `None` if the parent chain does not exist.
pub fn parent_ino(meta: &dyn MetaProvider, parts: &[String]) -> Option<i64> {
    walk(meta, ROOT_INO, &parts[..parts.len().saturating_sub(1)])
}

/// Resolve the two parent directories of a rename in a single pass, walking the
/// prefix the two paths share only once.
///
/// Calling [`parent_ino`] twice is the same shape and the same answer, but for
/// the overwhelmingly common case — a move inside one directory, which is what
/// `MoveFile` into the same folder and a pure rename both look like — it sends
/// the whole `dir\dir\dir` chain to the meta-server twice back to back. Sharing
/// the prefix halves that; two paths that fork at the root still walk each side
/// in full, so the worst case is what the two-call version always cost.
pub fn resolve_parents(meta: &dyn MetaProvider, a: &[String], b: &[String]) -> Option<(i64, i64)> {
    let pa = &a[..a.len().saturating_sub(1)];
    let pb = &b[..b.len().saturating_sub(1)];
    let shared = pa.iter().zip(pb.iter()).take_while(|(x, y)| x == y).count();
    let base = walk(meta, ROOT_INO, &pa[..shared])?;
    Some((
        walk(meta, base, &pa[shared..])?,
        walk(meta, base, &pb[shared..])?,
    ))
}

/// Match a directory entry against the Win32 search pattern the application
/// handed to `FindFirstFile`/`FindNextFile`.
///
/// `read_directory` receives this pattern, and nothing above us filters the
/// entries we write into the buffer: a `\*.txt` query would otherwise come back
/// as the whole directory. `None` and `"*"` mean "everything"; `*` matches any
/// run of characters (including none), `?` exactly one. Matching is
/// case-insensitive, because NTFS name matching is.
///
/// Two Win32 quirks we deliberately do NOT carry over: 8.3 short-name matching
/// (GroveFS has no short names) and the "`file.txt` also matches
/// `file.txtw`" legacy rule. Names here are POSIX names, so `*.txt` means
/// exactly what it says.
pub fn name_matches(pattern: Option<&str>, name: &str) -> bool {
    let Some(pattern) = pattern else {
        return true;
    };
    if pattern == "*" {
        return true;
    }
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    // Classic two-pointer wildcard walk with one backtrack point per `*`.
    let (mut pi, mut ni) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut resume = 0usize;
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            // Take the `*`, remember where to resume if the tail stops matching.
            star = Some(pi);
            pi += 1;
            resume = ni;
        } else if let Some(s) = star {
            pi = s + 1;
            resume += 1;
            ni = resume;
        } else {
            return false;
        }
    }
    // A trailing run of `*` may match the empty remainder.
    p[pi..].iter().all(|c| *c == '*')
}

// ---- NodeInfo → the integers WinFsp wants --------------------------------

/// The plain-integer projection of a GroveFS node onto WinFsp's file-info
/// fields. `fs.rs` copies these verbatim into a `FileInfo`; keeping the shape
/// here lets us assert the mapping on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileAttrs {
    pub is_dir: bool,
    pub file_attributes: u32,
    pub size: u64,
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
    pub index_number: u64,
    pub hard_links: u32,
}

/// Build the [`FileAttrs`] for a node: directory vs. read-only bits, the size,
/// `FILETIME`-converted timestamps, and the inode id as the FS-assigned
/// `index_number` (a stable, per-view-unique reference).
///
/// `obj_len` is the object's byte count as measured on the DATA plane, or
/// `None` when there is nothing to measure (a directory, a symlink, a node
/// with no key) or the data server did not answer. It is a parameter and not
/// `node.size` because the tree does not know a file's length: the `node`
/// schema has no size column at all, and both finalize paths of the meta
/// engine answer 0 for every regular file (pinned by grovefs's
/// `finalize_batch_matches_scalar_finalize`, whose ground truth is
/// `("solo", (1, 0))` for a written file). The kernel mount measures the
/// object instead of trusting the row (`fs_impl::build_attr` calls
/// `backend.len`), and a mount that skipped that step reported every file on
/// the volume as 0 bytes — an empty listing in Explorer and a
/// `GetFileInformationByHandle` that ends a copy before it starts. When the
/// measurement is unavailable the stored value is still the honest fallback:
/// 0 is the right answer for the file whose object was never written.
pub fn node_attrs(node: &NodeInfo, obj_len: Option<u64>) -> FileAttrs {
    let is_dir = node.kind == NodeKind::Dir;
    let size = if is_dir { 0 } else { obj_len.unwrap_or(node.size) };
    let mut file_attributes = 0u32;
    if is_dir {
        file_attributes |= FILE_ATTRIBUTE_DIRECTORY;
    } else if node.mode & 0o200 == 0 {
        // No owner-write bit → present as read-only.
        file_attributes |= FILE_ATTRIBUTE_READONLY;
    }
    FileAttrs {
        is_dir,
        file_attributes,
        size,
        creation_time: unix_secs_to_filetime(node.ctime),
        last_access_time: unix_secs_to_filetime(node.atime),
        last_write_time: unix_secs_to_filetime(node.mtime),
        change_time: unix_secs_to_filetime(node.mtime),
        index_number: node.id as u64,
        hard_links: node.nlink.min(u32::MAX as u64) as u32,
    }
}

/// The Unix seconds a WinFsp `set_basic_info` request actually asks to change,
/// as `(atime, mtime)` in the order [`MetaProvider::set_times`] takes them.
///
/// A null `FILETIME` (0) is WinFsp's "the caller did not set this field" — what
/// `SetFileTime(h, NULL, NULL, &wt)` arrives as for the two untouched stamps.
/// Running that 0 through [`filetime_to_unix_secs`] yields 1970-01-01, so a
/// request that only wanted a new write time used to file the entry under the
/// epoch instead; and because the same converted value was passed for BOTH
/// fields, every such request also overwrote the access time with the write
/// time. `None` is what the provider documents as "leave that column alone"
/// (`MetaEngine::set_times` only issues an UPDATE for a field it was given).
pub fn basic_info_times(last_access: u64, last_write: u64) -> (Option<i64>, Option<i64>) {
    (
        (last_access != 0).then(|| filetime_to_unix_secs(last_access)),
        (last_write != 0).then(|| filetime_to_unix_secs(last_write)),
    )
}

/// The `noreplace` bit GroveFS' `M_RENAME` wants for a WinFsp rename request.
///
/// WinFsp hands over exactly what the application asked for: `MoveFile`, and
/// `MoveFileEx` without `MOVEFILE_REPLACE_EXISTING`, both mean "fail if the target
/// exists". Sending `noreplace = false` for those callers is not a conservative
/// default — it silently destroys the target file the caller wanted kept. The
/// backend answers `E_EXISTS`, which [`meta_err_to_status`] renders as
/// `STATUS_OBJECT_NAME_COLLISION` (WinFsp turns that into `ERROR_FILE_EXISTS`
/// for `MoveFileEx`, the documented failure).
pub fn rename_noreplace(replace_if_exists: bool) -> bool {
    !replace_if_exists
}

/// Map a [`MetaError`] to the closest NTSTATUS WinFsp understands.
pub fn meta_err_to_status(e: MetaError) -> i32 {
    match e {
        MetaError::Exists => STATUS_OBJECT_NAME_COLLISION,
        MetaError::NotFound => STATUS_OBJECT_NAME_NOT_FOUND,
        MetaError::NotEmpty => STATUS_DIRECTORY_NOT_EMPTY,
        MetaError::TypeMismatch => STATUS_OBJECT_TYPE_MISMATCH,
        MetaError::OpNotPermitted => STATUS_ACCESS_DENIED,
        MetaError::BadParentCycle => STATUS_UNSUCCESSFUL,
        MetaError::Db(_) => STATUS_INTERNAL_ERROR,
        // A shard routing refusal is not a volume fault: nothing on the
        // filesystem is wrong, the path to a serving instance is. Naming it
        // `STATUS_INTERNAL_ERROR` alongside `Db` would send an operator to the
        // wrong log.
        MetaError::Shard(_) => STATUS_BAD_NETWORK_PATH,
    }
}

// ---- write gating (the two flags the `M_OPEN` ack carries) ----------------

/// Which kind of mutation a WinFsp callback performs, as seen by the volume.
///
/// The kernel mount (`grovefs/src/fs_impl.rs`) enforces the SAME split, and it
/// is the server's view governance that defines it: `read_only` is the whole
/// volume being read-only (a DERIVED lens, a read-only API key, or `--ro`),
/// while `content_ro` is a FORK — the tree is the caller's to organize, the
/// bytes are shared with the base view, so only the BYTES are off limits.
/// Lumping the two together is what makes a fork mount useless; letting content
/// through is what lets a fork damage its base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mutation {
    /// Changes an object's BYTES: a data write, or a truncate/extend of the
    /// backing object (`set_file_size`).
    Content,
    /// Changes the TREE only: create, delete, rename, attributes. Creating an
    /// empty file is a tree operation — the fork may lay out its own shape, and
    /// the first BYTES written into it are what the content gate refuses (the
    /// same order the kernel mount documents: an empty new file, then `EROFS`
    /// on its first `write(2)`).
    Tree,
}

/// The gate every mutating callback runs through: `Some(NTSTATUS)` to refuse,
/// `None` to serve. Content needs both flags clear; tree mutations only need
/// the volume itself to be writable.
pub fn refuse_mutation(read_only: bool, content_ro: bool, m: Mutation) -> Option<i32> {
    match m {
        Mutation::Tree if read_only => Some(STATUS_MEDIA_WRITE_PROTECTED),
        Mutation::Content if read_only || content_ro => Some(STATUS_MEDIA_WRITE_PROTECTED),
        _ => None,
    }
}

// ---- data-plane errors (what a backend failure means to the application) --

/// Does this data-server error mean "the object was never written", i.e. is
/// there nothing on that key at all?
///
/// GroveFS does not materialize an object when it creates a file: the node is
/// written first and the bytes appear on the first write or truncate. The kernel
/// mount leans on exactly that (`fs_impl.rs`'s `read`: "an ABSENT object is an
/// EMPTY one — the same answer `getattr` already gives", and its `fsync` answers
/// the same kind with `reply.ok()`), so a view legitimately contains nodes whose
/// `data_ref` names nothing yet — a file another client `touch`ed and never wrote
/// is the everyday case. Over this mount such a file has to read as empty and
/// flush as done, not fail.
///
/// `NotFound` is the only kind that qualifies. Every other error (permission,
/// transport, `EIO` from a worker panic) must still reach the application, or a
/// real failure would be indistinguishable from an empty file — which is the same
/// reason the kernel side matches the kind instead of swallowing the error.
pub fn object_never_written(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::NotFound
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: i64, kind: NodeKind, mode: u32, size: u64) -> NodeInfo {
        NodeInfo {
            id,
            parent_id: ROOT_INO,
            name: format!("n{id}"),
            kind,
            data_ref: if kind == NodeKind::Regular {
                Some(format!("key{id}"))
            } else {
                None
            },
            link_target: None,
            mode,
            uid: 0,
            gid: 0,
            mtime: 1_700_000_000,
            atime: 1_700_000_001,
            ctime: 1_700_000_002,
            nlink: 2,
            size,
        }
    }

    #[test]
    fn an_absurd_timestamp_saturates_instead_of_breaking_the_mount() {
        // The two operations that used to be unguarded: `+` and `*`.
        assert_eq!(unix_secs_to_filetime(i64::MAX), u64::MAX);
        assert_eq!(unix_secs_to_filetime(i64::MAX / 2), u64::MAX);
        // A legitimate far-future date still converts exactly.
        assert_eq!(
            unix_secs_to_filetime(4_000_000_000),
            (4_000_000_000 + WIN_EPOCH_OFFSET_SECS) as u64 * 10_000_000
        );
        // The inverse leg is exact at the extreme: the top FILETIME converts down
        // to a Unix second that converts back to the largest whole tick count,
        // so nothing that the unchecked version handled without overflow got
        // worse in the process. (Multiplying in `i64` here would clamp this to
        // `u64::MAX` instead — a legal date silently turned into the sentinel.)
        let top = filetime_to_unix_secs(u64::MAX);
        assert_eq!(
            unix_secs_to_filetime(top),
            u64::MAX / 10_000_000 * 10_000_000
        );
    }

    #[test]
    fn only_a_missing_object_reads_as_nothing_written() {
        use std::io::Error;
        // ENOENT: the node exists, the bytes were never written.
        assert!(object_never_written(&Error::from_raw_os_error(2)));
        // EPERM, EIO, EACCES are real failures — a file that cannot be served
        // must not silently hand the application an empty read or a clean flush.
        for code in [1, 5, 13] {
            assert!(
                !object_never_written(&Error::from_raw_os_error(code)),
                "errno {code} has to stay an error"
            );
        }
        assert!(!object_never_written(&Error::other("connection closed")));
    }

    #[test]
    fn a_directory_pattern_filters_the_enumeration() {
        assert!(name_matches(None, "anything"));
        assert!(name_matches(Some("*"), "anything"));
        assert!(name_matches(Some("*.txt"), "notes.TXT"), "case-insensitive");
        assert!(!name_matches(Some("*.txt"), "notes.md"));
        assert!(name_matches(Some("a?c"), "ABC"));
        assert!(
            !name_matches(Some("a?c"), "ac"),
            "`?` needs a real character"
        );
        assert!(name_matches(Some("readme"), "README"));
        assert!(name_matches(Some("*.tar.gz"), "a.tar.gz"));
        assert!(!name_matches(Some("*.gz"), "gz"), "the dot is literal");
        assert!(
            name_matches(Some("*"), ""),
            "a `*` even matches an empty name"
        );
        assert!(
            name_matches(Some("a*b*c"), "abc"),
            "adjacent `*` may both match nothing"
        );
        assert!(
            !name_matches(Some("a*b*c"), "ab"),
            "the literal tail must land"
        );
        // A pattern with no `*` that runs out mid-name: this is the branch the
        // `*.txt` refusals above never reach, because a `*` always backtracks
        // to the end instead.
        assert!(
            !name_matches(Some("abc"), "abcd"),
            "a literal pattern must not match a longer name"
        );
        assert!(
            !name_matches(Some("a?c"), "abcd"),
            "`?` fills exactly one slot"
        );
    }

    #[test]
    fn a_rename_that_may_not_replace_reaches_the_backend_as_noreplace() {
        // `MoveFileEx` WITHOUT MOVEFILE_REPLACE_EXISTING must not clobber the target.
        assert!(
            rename_noreplace(false),
            "the flag is the caller's request, not a knob we may drop"
        );
        // ... while `MoveFileEx` WITH MOVEFILE_REPLACE_EXISTING still goes
        // through the overwrite path.
        assert!(!rename_noreplace(true));
        // And the refusal it produces is the collision status, not a generic fault.
        assert_eq!(
            meta_err_to_status(MetaError::Exists),
            STATUS_OBJECT_NAME_COLLISION
        );
    }

    #[test]
    fn filetime_round_trips() {
        let secs = 1_700_000_000i64;
        let ft = unix_secs_to_filetime(secs);
        assert_eq!(ft, (secs + WIN_EPOCH_OFFSET_SECS) as u64 * 10_000_000);
        assert_eq!(filetime_to_unix_secs(ft), secs);
    }

    #[test]
    fn null_time_maps_to_zero_both_ways() {
        assert_eq!(unix_secs_to_filetime(0), 0);
        assert_eq!(unix_secs_to_filetime(-5), 0);
        assert_eq!(filetime_to_unix_secs(0), 0);
    }

    #[test]
    fn path_parts_basics() {
        assert_eq!(path_parts(""), Vec::<String>::new());
        assert_eq!(path_parts("\\"), Vec::<String>::new());
        assert_eq!(path_parts("\\"), Vec::<String>::new());
        assert_eq!(path_parts("a"), ["a"]);
        assert_eq!(path_parts("a\\b\\c.txt"), ["a", "b", "c.txt"]);
        // multiple / trailing separators collapse
        assert_eq!(path_parts("\\a\\\\b\\"), ["a", "b"]);
    }

    #[test]
    fn path_parts_strips_stream_suffix_on_last_component() {
        assert_eq!(path_parts("file:stream"), ["file"]);
        assert_eq!(path_parts("dir\\file:$DATA"), ["dir", "file"]);
        // `file:` names the file's default stream — the file is still `file`.
        assert_eq!(path_parts("dir\\file:"), ["dir", "file"]);
        // a bare `:` component (no file name) collapses away entirely.
        assert_eq!(path_parts("dir\\:"), ["dir"]);
    }

    #[test]
    fn a_directory_gets_no_size_even_when_measured() {
        // A `len` answer is always about an object, and a directory has none:
        // the Windows zero-length directory wins over whatever is handed in.
        let a = node_attrs(&node(7, NodeKind::Dir, 0o755, 4096), Some(99));
        assert_eq!(a.size, 0);
    }

    #[test]
    fn a_regular_file_reports_the_measured_object_length() {
        // The row carries no size for a regular file, so a mount that showed
        // `node.size` showed an entire volume of empty files.
        let stored = node(9, NodeKind::Regular, 0o644, 123);
        assert_eq!(node_attrs(&stored, Some(4096)).size, 4096);
        // No measurement is not a measurement of zero: the stored value stays.
        assert_eq!(node_attrs(&stored, None).size, 123);
    }

    #[test]
    fn set_basic_info_only_changes_the_timestamps_it_was_given() {
        let real = 1_700_000_000i64;
        let wt = unix_secs_to_filetime(real);
        // `SetFileTime(h, NULL, NULL, &wt)`: a null field means "leave it
        // alone", not "set it to 1970-01-01".
        assert_eq!(basic_info_times(0, wt), (None, Some(real)));
        // Both stamps arrive: each keeps its own value, so the access time is
        // no longer overwritten with the write time.
        let at = unix_secs_to_filetime(real + 40);
        assert_eq!(basic_info_times(at, wt), (Some(real + 40), Some(real)));
        // An attribute-only update carries no times and changes nothing.
        assert_eq!(basic_info_times(0, 0), (None, None));
    }

    #[test]
    fn directory_gets_dir_attribute_and_zero_size() {
        let a = node_attrs(&node(7, NodeKind::Dir, 0o755, 4096), None);
        assert!(a.is_dir);
        assert_eq!(a.file_attributes, FILE_ATTRIBUTE_DIRECTORY);
        assert_eq!(a.size, 0);
        assert_eq!(a.index_number, 7);
    }

    #[test]
    fn writable_regular_file_has_no_attribute_bits() {
        let a = node_attrs(&node(9, NodeKind::Regular, 0o644, 123), None);
        assert!(!a.is_dir);
        assert_eq!(a.file_attributes, 0);
        assert_eq!(a.size, 123);
    }

    #[test]
    fn no_owner_write_mode_sets_readonly() {
        let a = node_attrs(&node(3, NodeKind::Regular, 0o444, 5), None);
        assert_eq!(a.file_attributes, FILE_ATTRIBUTE_READONLY);
    }

    #[test]
    fn timestamps_are_filetimes() {
        let a = node_attrs(&node(1, NodeKind::Regular, 0o644, 0), None);
        assert_eq!(a.last_write_time, unix_secs_to_filetime(1_700_000_000));
        assert_eq!(a.creation_time, unix_secs_to_filetime(1_700_000_002));
    }

    #[test]
    fn meta_errors_map_to_distinct_statuses() {
        assert_eq!(
            meta_err_to_status(MetaError::Exists),
            STATUS_OBJECT_NAME_COLLISION
        );
        assert_eq!(
            meta_err_to_status(MetaError::NotFound),
            STATUS_OBJECT_NAME_NOT_FOUND
        );
        assert_eq!(
            meta_err_to_status(MetaError::NotEmpty),
            STATUS_DIRECTORY_NOT_EMPTY
        );
        assert_eq!(
            meta_err_to_status(MetaError::Db("x".into())),
            STATUS_INTERNAL_ERROR
        );
        assert_eq!(
            meta_err_to_status(MetaError::Shard("x".into())),
            STATUS_BAD_NETWORK_PATH
        );
        // the status values are negative i32 (high bit set), as NTSTATUS requires
        const { assert!(STATUS_OBJECT_NAME_NOT_FOUND < 0) };
    }

    #[test]
    fn content_gate_is_stricter_than_tree_gate() {
        // Writable volume: both served.
        assert_eq!(refuse_mutation(false, false, Mutation::Tree), None);
        assert_eq!(refuse_mutation(false, false, Mutation::Content), None);
        // FORK (content read-only): the tree stays writable, the bytes do not.
        assert_eq!(refuse_mutation(false, true, Mutation::Tree), None);
        assert_eq!(
            refuse_mutation(false, true, Mutation::Content),
            Some(STATUS_MEDIA_WRITE_PROTECTED)
        );
        // Whole volume read-only (derived lens / --ro): both refused.
        assert_eq!(
            refuse_mutation(true, false, Mutation::Tree),
            Some(STATUS_MEDIA_WRITE_PROTECTED)
        );
        assert_eq!(
            refuse_mutation(true, true, Mutation::Content),
            Some(STATUS_MEDIA_WRITE_PROTECTED)
        );
    }

    #[test]
    fn known_status_codes_match_microsoft_values() {
        // Sanity guard against transcription slips on the constants we return.
        assert_eq!(STATUS_INVALID_DEVICE_REQUEST, -1073741808i32); // 0xC0000010
        assert_eq!(STATUS_OBJECT_NAME_NOT_FOUND, -1073741772i32); // 0xC0000034
        assert_eq!(STATUS_ACCESS_DENIED, -1073741790i32); // 0xC0000022
        assert_eq!(STATUS_BAD_NETWORK_PATH, -1073741634i32); // 0xC00000BE
    }

    // ---- the symlink path (needs a provider, so here is a tiny one) -------

    use grovefs::meta::{LockConflict, LockType};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Enough of [`MetaProvider`] to walk a tree. The mutating half is
    /// `unimplemented!` on purpose: a resolution test must not be able to write,
    /// and if one ever does, the panic names the test that tried.
    ///
    /// `lookups` counts the RPCs a walk actually sent, so a test can assert the
    /// cost of a resolution and not only its answer. Atomic, because
    /// [`MetaProvider`] is `Send + Sync`.
    struct Tree {
        nodes: HashMap<i64, NodeInfo>,
        lookups: AtomicUsize,
    }

    impl Tree {
        /// The lookups since the last `reset_lookups`.
        fn lookups(&self) -> usize {
            self.lookups.load(Ordering::Relaxed)
        }
        fn reset_lookups(&self) {
            self.lookups.store(0, Ordering::Relaxed);
        }
        fn add(&mut self, id: i64, parent: i64, name: &str, kind: NodeKind, link: Option<&str>) {
            let mut n = node(id, kind, 0o644, 7);
            n.parent_id = parent;
            n.name = name.to_string();
            // Only a real file owns bytes here — exactly like the view tree.
            n.data_ref = match kind {
                NodeKind::Regular => Some(format!("k{id}")),
                _ => None,
            };
            n.link_target = link.map(str::to_string);
            self.nodes.insert(id, n);
        }
    }

    impl MetaProvider for Tree {
        fn lookup(&self, parent: i64, name: &str) -> Option<NodeInfo> {
            self.lookups.fetch_add(1, Ordering::Relaxed);
            self.nodes
                .values()
                .find(|n| n.parent_id == parent && n.name == name)
                .cloned()
        }
        fn getattr(&self, ino: i64) -> Option<NodeInfo> {
            self.nodes.get(&ino).cloned()
        }
        fn readdir(&self, parent: i64) -> Vec<NodeInfo> {
            let mut v: Vec<NodeInfo> = self
                .nodes
                .values()
                .filter(|n| n.parent_id == parent)
                .cloned()
                .collect();
            v.sort_by_key(|n| n.id);
            v
        }
        fn create_node(
            &self,
            _p: i64,
            _n: &str,
            _d: bool,
            _r: Option<&str>,
            _m: u32,
            _u: u32,
            _g: u32,
        ) -> Result<i64, MetaError> {
            unimplemented!("resolution tests do not write")
        }
        fn create_symlink(
            &self,
            _p: i64,
            _n: &str,
            _t: &str,
            _u: u32,
            _g: u32,
        ) -> Result<i64, MetaError> {
            unimplemented!("resolution tests do not write")
        }
        fn link_node(&self, _i: i64, _p: i64, _n: &str) -> Result<i64, MetaError> {
            unimplemented!("resolution tests do not write")
        }
        fn unlink(&self, _p: i64, _n: &str) -> Result<Option<String>, MetaError> {
            unimplemented!("resolution tests do not write")
        }
        fn rename(
            &self,
            _p: i64,
            _n: &str,
            _q: i64,
            _m: &str,
            _r: bool,
        ) -> Result<Option<String>, MetaError> {
            unimplemented!("resolution tests do not write")
        }
        fn set_mode(&self, _i: i64, _m: u32) {
            unimplemented!("resolution tests do not write")
        }
        fn set_uid_gid(&self, _i: i64, _u: u32, _g: u32) {
            unimplemented!("resolution tests do not write")
        }
        fn set_times(&self, _i: i64, _a: Option<i64>, _m: Option<i64>) {
            unimplemented!("resolution tests do not write")
        }
        fn touch_mtime(&self, _i: i64) {
            unimplemented!("resolution tests do not write")
        }
        fn lock_op(
            &self,
            _i: i64,
            _o: u64,
            _s: u64,
            _e: u64,
            _t: LockType,
            _p: u32,
            _sid: u64,
        ) -> Result<Option<LockConflict>, MetaError> {
            unimplemented!("resolution tests do not lock")
        }
        fn get_lock(
            &self,
            _i: i64,
            _o: u64,
            _s: u64,
            _e: u64,
            _t: LockType,
        ) -> Option<LockConflict> {
            unimplemented!("resolution tests do not lock")
        }
        fn release_locks_of_owner(&self, _o: u64) {
            unimplemented!("resolution tests do not lock")
        }
        fn renew_locks(&self, _sid: u64) {
            unimplemented!("resolution tests do not lock")
        }
    }

    /// `a/f.txt`, and links that are relative, absolute, chained, self-referential,
    /// broken, `.`-shaped, and one that tries to walk out of the volume.
    fn linked() -> Tree {
        let mut t = Tree {
            nodes: HashMap::new(),
            lookups: AtomicUsize::new(0),
        };
        t.add(ROOT_INO, ROOT_INO, "", NodeKind::Dir, None);
        t.add(2, ROOT_INO, "a", NodeKind::Dir, None);
        t.add(3, 2, "f.txt", NodeKind::Regular, None);
        t.add(4, ROOT_INO, "l", NodeKind::Symlink, Some("a/f.txt"));
        t.add(5, ROOT_INO, "gone", NodeKind::Symlink, Some("nope"));
        t.add(6, ROOT_INO, "chain", NodeKind::Symlink, Some("l"));
        t.add(7, ROOT_INO, "abs", NodeKind::Symlink, Some("/a/f.txt"));
        t.add(8, ROOT_INO, "up", NodeKind::Symlink, Some("a/../a/f.txt"));
        t.add(9, 2, "here", NodeKind::Symlink, Some("."));
        t.add(10, ROOT_INO, "loop", NodeKind::Symlink, Some("loop"));
        t.add(
            11,
            ROOT_INO,
            "out",
            NodeKind::Symlink,
            Some("../../etc/passwd"),
        );
        t
    }

    fn parts(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_symlink_is_presented_as_the_entry_it_names() {
        let t = linked();
        let n = resolve(&t, &parts(&["l"])).expect("a relative link resolves");
        assert_eq!(n.kind, NodeKind::Regular);
        assert_eq!(n.id, 3);
        assert_eq!(
            n.data_ref.as_deref(),
            Some("k3"),
            "so the handle behind it has a key to read"
        );
        // Absolute, chained and `..`-bearing targets all land on the same file.
        assert_eq!(resolve(&t, &parts(&["abs"])).map(|n| n.id), Some(3));
        assert_eq!(resolve(&t, &parts(&["chain"])).map(|n| n.id), Some(3));
        assert_eq!(resolve(&t, &parts(&["up"])).map(|n| n.id), Some(3));
        // A link that names the directory it lives in resolves to that directory,
        // and a link in the middle of a path is traversable.
        let here = resolve(&t, &parts(&["a", "here"])).expect("`.` names a dir");
        assert_eq!((here.id, here.kind), (2, NodeKind::Dir));
        assert_eq!(
            resolve(&t, &parts(&["l", ".."])).map(|n| n.id),
            None,
            "`..` is not a name in the tree, and deref did not change that"
        );
    }

    #[test]
    fn a_broken_or_looping_link_is_not_a_file() {
        let t = linked();
        assert!(resolve(&t, &parts(&["gone"])).is_none(), "target missing");
        assert!(resolve(&t, &parts(&["loop"])).is_none(), "self-referential");
        assert!(
            resolve(&t, &parts(&["out"])).is_none(),
            "`..` stops at the view root, so a link cannot name outside the volume"
        );
        // The link itself is still in the parent's listing; only a lookup of it
        // answers "not there", which is what Windows does for a dangling link.
        assert_eq!(
            t.readdir(ROOT_INO)
                .into_iter()
                .filter(|n| n.kind == NodeKind::Symlink)
                .count(),
            7
        );
    }

    /// A rename's two parents resolved in one walk must answer exactly what two
    /// `parent_ino` calls answer — and for the case a move really is (same
    /// directory, or a shared top), send fewer lookups.
    #[test]
    fn rename_walks_the_shared_parent_only_once() {
        let mut t = Tree {
            nodes: HashMap::new(),
            lookups: AtomicUsize::new(0),
        };
        t.add(ROOT_INO, ROOT_INO, "", NodeKind::Dir, None);
        t.add(2, ROOT_INO, "d1", NodeKind::Dir, None);
        t.add(3, 2, "d2", NodeKind::Dir, None);
        t.add(4, 3, "d3", NodeKind::Dir, None);
        t.add(5, 2, "side", NodeKind::Dir, None);
        t.add(10, 4, "f.txt", NodeKind::Regular, None);

        let cases = [
            // A move inside one directory: the two parent chains are identical.
            (
                parts(&["d1", "d2", "d3", "f.txt"]),
                parts(&["d1", "d2", "d3", "g.txt"]),
            ),
            // A move into a sibling: only `d1` is shared.
            (
                parts(&["d1", "d2", "d3", "f.txt"]),
                parts(&["d1", "side", "g.txt"]),
            ),
            // Two names in the view root: nothing to walk on either side.
            (parts(&["f.txt"]), parts(&["g.txt"])),
            // A target whose parent chain does not exist.
            (
                parts(&["d1", "d2", "d3", "f.txt"]),
                parts(&["nope", "g.txt"]),
            ),
            // A source whose parent chain dies: the two-call shape errors out, and
            // so must one shared walk.
            (
                parts(&["d1", "gone", "f.txt"]),
                parts(&["d1", "side", "g.txt"]),
            ),
        ];
        for (a, b) in &cases {
            t.reset_lookups();
            // What `fs.rs` used to do: resolve each side on its own, and fail the
            // rename if either chain is absent.
            let two = match (parent_ino(&t, a), parent_ino(&t, b)) {
                (Some(x), Some(y)) => Some((x, y)),
                _ => None,
            };
            let cost_two = t.lookups();
            t.reset_lookups();
            let one = resolve_parents(&t, a, b);
            let cost_one = t.lookups();
            assert_eq!(
                one, two,
                "one shared walk must answer like two `parent_ino` calls: {a:?} -> {b:?}"
            );
            assert!(
                cost_one <= cost_two,
                "never more round trips than the two-call shape: {a:?} -> {b:?}"
            );
        }

        // The saving, spelled out: three components on each side of an in-place
        // move is six lookups as two walks, three as one.
        let a = parts(&["d1", "d2", "d3", "f.txt"]);
        let b = parts(&["d1", "d2", "d3", "g.txt"]);
        t.reset_lookups();
        assert_eq!(resolve_parents(&t, &a, &b), Some((4, 4)));
        assert_eq!(
            t.lookups(),
            3,
            "a move inside one directory walks its parent chain once, not twice"
        );
        t.reset_lookups();
        let _ = (parent_ino(&t, &a), parent_ino(&t, &b));
        assert_eq!(t.lookups(), 6, "which is what the two-call shape cost");
    }
}
