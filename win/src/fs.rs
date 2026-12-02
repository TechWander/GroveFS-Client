//! The WinFsp `FileSystemContext` that presents a GroveFS *view* as a native
//! Windows volume. This is the Windows mirror of the Linux `fuser` bridge in
//! `grovefs/src/fs_impl.rs`: instead of FUSE callbacks it implements the WinFsp
//! callbacks, and instead of a local backend it drives the SAME two traits over
//! the LAN — [`MetaProvider`] (the authoritative view tree, via `RemoteMeta`)
//! and [`StorageBackend`] (object bytes, via `RemoteBackend`). No NFS, no kernel
//! FUSE: WinFsp's signed driver forwards IRPs to this user-mode process.
//!
//! This file is intentionally thin and `#[cfg(windows)]`-only. Every decision
//! that does not require a WinFsp type — path parsing, time math, attribute and
//! NTSTATUS computation — lives in the host-testable [`crate::mapping`] module;
//! here we only marshal `U16CStr` names and WinFsp's `FileInfo`/`FileSecurity`
//! structs to and from those plain values.
//!
//! Namespace model: a Windows path `\a\b\file.txt` is resolved by walking the
//! view tree from `ROOT_INO` with `MetaProvider::lookup`. A resolved node's
//! `data_ref` is the opaque object key the `StorageBackend` reads/writes. Each
//! open handle becomes a [`GroveFileContext`]; since WinFsp hands it back only
//! as `&` across driver threads, the fields it mutates (the delete flag, the
//! driver-managed directory buffer) use interior mutability.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use grovefs::backend::StorageBackend;
use grovefs::meta::{MetaProvider, NodeInfo, NodeKind};

use winfsp::filesystem::{
    DirBuffer, DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, OpenFileInfo,
    VolumeInfo, WideNameInfo,
};
use winfsp::{FspError, Result, U16CStr};

use crate::mapping;

/// Wrap an NTSTATUS code (as computed in [`crate::mapping`]) as a WinFsp error.
/// `FspError::NTSTATUS` is a publicly-constructible variant, so we never need
/// the `windows` crate here.
fn nt(code: i32) -> FspError {
    FspError::NTSTATUS(code)
}

/// The filesystem context: one instance, shared across every callback and
/// thread (so it must be `Sync` — both trait objects are `Send + Sync`).
pub struct GroveWinFs {
    meta: Arc<dyn MetaProvider>,
    backend: Arc<dyn StorageBackend>,
    /// Client-side read-only mount (`--ro`) OR a server-derived lens: every
    /// mutating callback is refused with a write-protected status.
    read_only: bool,
    /// FORK view: the tree is ours to organize, the bytes are shared with the
    /// base view, so `write`/`set_file_size` are refused while create, delete,
    /// rename and attributes pass. The kernel mount enforces the identical
    /// split from the same `M_OPEN` ack byte (`grovefs/src/fs_impl.rs`), and it
    /// is a CLIENT-side gate — the server never gates the byte stream, so a
    /// platform client that ignored this byte would hand out a writable fork
    /// mount whose writes reach the base view's objects.
    content_ro: bool,
}

impl GroveWinFs {
    pub fn new(
        meta: Arc<dyn MetaProvider>,
        backend: Arc<dyn StorageBackend>,
        read_only: bool,
        content_ro: bool,
    ) -> Self {
        Self {
            meta,
            backend,
            read_only,
            content_ro,
        }
    }

    // ---- internal helpers ------------------------------------------------

    /// Decompose a WinFsp name (`\a\b\file`, UTF-16 C string) into path
    /// components, deferring all the string surgery to the host-tested
    /// [`mapping::path_parts`].
    fn parts(name: &U16CStr) -> Vec<String> {
        mapping::path_parts(&name.to_string_lossy())
    }

    /// Resolve a full path to a node (root when empty). `None` if missing.
    fn resolve(&self, name: &U16CStr) -> Option<NodeInfo> {
        mapping::resolve(&*self.meta, &Self::parts(name))
    }

    /// A directory search pattern (`\*.txt`) as a `String`. Same UTF-16 → UTF-8
    /// conversion the path helpers use; the matching itself is host-tested in
    /// [`mapping::name_matches`].
    fn pattern_text(name: &U16CStr) -> String {
        name.to_string_lossy().into_owned()
    }

    /// Copy a node's WinFsp-facing integers into a `FileInfo`, measuring the
    /// object first: the tree stores no length for a regular file (see
    /// [`mapping::node_attrs`]), so a fill that skipped the data plane handed
    /// the driver 0 for every file on the volume.
    fn fill(&self, node: &NodeInfo, fi: &mut FileInfo) {
        let a = mapping::node_attrs(node, self.object_len(node));
        fi.file_attributes = a.file_attributes;
        fi.reparse_tag = 0;
        fi.file_size = a.size;
        fi.allocation_size = a.size;
        fi.creation_time = a.creation_time;
        fi.last_access_time = a.last_access_time;
        fi.last_write_time = a.last_write_time;
        fi.change_time = a.change_time;
        fi.index_number = a.index_number;
        fi.hard_links = a.hard_links;
        fi.ea_size = 0;
    }

    /// The byte count of the object behind `node`, or `None` where there is no
    /// object to measure (a directory, a symlink, a node with no `data_ref`) or
    /// the data server did not answer. `read` treats the same silence as an
    /// empty file, so `None` — which falls back to the stored value, 0 — is the
    /// consistent answer for a file whose bytes are not there yet.
    fn object_len(&self, node: &NodeInfo) -> Option<u64> {
        match node.kind {
            NodeKind::Regular => node
                .data_ref
                .as_deref()
                .and_then(|k| self.backend.len(k).ok()),
            _ => None,
        }
    }

    /// Refuse a mutation of `m`'s kind, given this volume's two read-only flags.
    /// One place decides, so a callback cannot forget half of the contract.
    fn gate(&self, m: mapping::Mutation) -> Result<()> {
        match mapping::refuse_mutation(self.read_only, self.content_ro, m) {
            Some(code) => Err(nt(code)),
            None => Ok(()),
        }
    }

    /// Refuse a TREE mutation when the whole volume is mounted read-only.
    fn check_writable(&self) -> Result<()> {
        self.gate(mapping::Mutation::Tree)
    }

    /// Refuse a BYTES mutation: read-only volume OR a fork's content gate.
    fn check_content_writable(&self) -> Result<()> {
        self.gate(mapping::Mutation::Content)
    }

    fn open_ctx(node: &NodeInfo) -> GroveFileContext {
        GroveFileContext {
            ino: node.id,
            key: node.data_ref.as_ref().map(|k| k.as_str().into()),
            delete_pending: AtomicBool::new(false),
            dirbuffer: DirBuffer::new(),
        }
    }
}

/// A single open file/directory handle. Reached only behind `&` from driver
/// threads, so mutable state uses atomics / `DirBuffer`'s interior mutability.
pub struct GroveFileContext {
    /// The inode this handle was opened for (stable identity within the view).
    ino: i64,
    /// Object key for a regular file (`data_ref`), used by read/write. `None`
    /// for directories and symlinks (so those handles reject data IO by itself).
    key: Option<Arc<str>>,
    /// Set by `set_delete`; honoured in `cleanup` (WinFsp forbids deleting in
    /// `set_delete` itself).
    delete_pending: AtomicBool,
    /// Driver-managed enumeration buffer, only meaningful for directories.
    dirbuffer: DirBuffer,
}

impl GroveFileContext {
    /// The object key as a `&str`, or a `STATUS_INVALID_DEVICE_REQUEST` error
    /// for handles that have no data object (directories / symlinks).
    fn data_key(&self) -> Result<&str> {
        self.key
            .as_deref()
            .ok_or_else(|| nt(mapping::STATUS_INVALID_DEVICE_REQUEST))
    }
}

impl FileSystemContext for GroveWinFs {
    type FileContext = GroveFileContext;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        _security_descriptor: Option<&mut [c_void]>,
        _reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> Result<FileSecurity> {
        // GroveFS carries no NT ACLs: report only existence + attributes. A
        // missing node is signalled by STATUS_OBJECT_NAME_NOT_FOUND, which is
        // how WinFsp learns "does not exist yet, but the parent does" so a
        // following `create` is allowed.
        match self.resolve(file_name) {
            Some(node) => Ok(FileSecurity {
                reparse: false,
                sz_security_descriptor: 0,
                // `None`, not a measurement: a security descriptor carries
                // existence and attribute bits only, and the mode-derived
                // read-only flag is the half of `node_attrs` that needs no
                // object — so this hot path (WinFsp calls it on every open)
                // stays free of a data-plane round trip.
                attributes: mapping::node_attrs(&node, None).file_attributes,
            }),
            None => Err(nt(mapping::STATUS_OBJECT_NAME_NOT_FOUND)),
        }
    }

    fn open(
        &self,
        file_name: &U16CStr,
        _create_options: u32,
        _granted_access: u32,
        file_info: &mut OpenFileInfo,
    ) -> Result<Self::FileContext> {
        let node = self
            .resolve(file_name)
            .ok_or_else(|| nt(mapping::STATUS_OBJECT_NAME_NOT_FOUND))?;
        self.fill(&node, file_info.as_mut());
        Ok(Self::open_ctx(&node))
    }

    #[allow(clippy::too_many_arguments)]
    fn create(
        &self,
        file_name: &U16CStr,
        _create_options: u32,
        _granted_access: u32,
        file_attributes: u32,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> Result<Self::FileContext> {
        // A tree mutation on purpose: a FORK (content_ro) may create files —
        // laying out its own shape is exactly what it is for — and is refused
        // at the first BYTES by `write`/`set_file_size` below.
        self.check_writable()?;

        let parts = Self::parts(file_name);
        let name = parts
            .last()
            .cloned()
            .ok_or_else(|| nt(mapping::STATUS_INVALID_PARAMETER))?;
        // The parent directory must already exist; a one-component path lives
        // in the root.
        let parent_ino = mapping::parent_ino(&*self.meta, &parts)
            .ok_or_else(|| nt(mapping::STATUS_OBJECT_PATH_NOT_FOUND))?;

        // FILE_ATTRIBUTE_DIRECTORY on the create request means "make a dir".
        // (`FILE_FLAGS_AND_ATTRIBUTES` is a `u32` alias, so mask directly.)
        let want_dir = (file_attributes & mapping::FILE_ATTRIBUTE_DIRECTORY) != 0;

        let node = if want_dir {
            let ino = self
                .meta
                .create_node(parent_ino, &name, true, None, 0o755, 0, 0)
                .map_err(|e| nt(mapping::meta_err_to_status(e)))?;
            self.meta
                .getattr(ino)
                .ok_or_else(|| nt(mapping::STATUS_INTERNAL_ERROR))?
        } else {
            // A fresh object: mint a uuid key, register the empty object with
            // the backend, and bind it to a new regular-file node.
            //
            // Object first, node second, because the two failure shapes are not
            // symmetric. If the node call fails (name collision, meta-server
            // error) what is left is an unreferenced zero-byte object: nothing in
            // any tree names it, the application got its error, and an
            // admin-run `gc --apply` reclaims it past the grace window. If the
            // order were flipped, a failing object call would leave a node that
            // DOES occupy the tree and DOES answer reads (an absent object reads
            // as empty, see `read` below) while the application was told the
            // create failed — a half-made file is a worse lie than a spare blob.
            //
            // Hence no `backend.remove(&key)` in this failure path, tempting as
            // it looks: an Err out of `create_node` does not prove nothing was
            // persisted (a request that timed out after the server applied it
            // answers with an error too), and deleting on that assumption would
            // pull the bytes out from under a real entry. Deletion is GC's job
            // by the trait's own contract (`StorageBackend::remove`).
            let key: Arc<str> = self
                .backend
                .new_key(&uuid::Uuid::new_v4().simple().to_string())
                .into();
            self.backend.create(&key).map_err(FspError::from)?;
            let ino = self
                .meta
                .create_node(parent_ino, &name, false, Some(&*key), 0o644, 0, 0)
                .map_err(|e| nt(mapping::meta_err_to_status(e)))?;
            self.meta
                .getattr(ino)
                .ok_or_else(|| nt(mapping::STATUS_INTERNAL_ERROR))?
        };

        self.fill(&node, file_info.as_mut());
        Ok(Self::open_ctx(&node))
    }

    fn read(&self, context: &Self::FileContext, buffer: &mut [u8], offset: u64) -> Result<u32> {
        let key = context.data_key()?;
        let data = match self.backend.read(key, offset, buffer.len()) {
            Ok(d) => d,
            // A node can name an object nobody has written yet — GroveFS creates
            // the node first and lets the first write materialize the bytes, so a
            // file another client `touch`ed is legitimately empty here. Answer it
            // as end-of-file, which is what the kernel mount answers it as; any
            // other backend failure still has to reach the application.
            Err(e) if mapping::object_never_written(&e) => Vec::new(),
            Err(e) => return Err(FspError::from(e)),
        };
        let n = data.len().min(buffer.len());
        buffer[..n].copy_from_slice(&data[..n]);
        Ok(n as u32)
    }

    fn write(
        &self,
        context: &Self::FileContext,
        buffer: &[u8],
        offset: u64,
        _write_to_eof: bool,
        _constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> Result<u32> {
        self.check_content_writable()?;
        let key = context.data_key()?;
        let written = self
            .backend
            .write(key, offset, buffer)
            .map_err(FspError::from)? as u64;
        // Reflect the fresh size/mtime so the driver caches the updated view.
        if let Some(node) = self.meta.getattr(context.ino) {
            self.fill(&node, file_info);
        } else {
            file_info.file_size = offset + written;
            file_info.last_write_time = mapping::unix_secs_to_filetime(mapping::now_unix_secs());
        }
        Ok(written as u32)
    }

    fn get_file_info(&self, context: &Self::FileContext, file_info: &mut FileInfo) -> Result<()> {
        let node = self
            .meta
            .getattr(context.ino)
            .ok_or_else(|| nt(mapping::STATUS_OBJECT_NAME_NOT_FOUND))?;
        self.fill(&node, file_info);
        Ok(())
    }

    fn read_directory(
        &self,
        context: &Self::FileContext,
        pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> Result<u32> {
        // First call of an enumeration (no marker yet): rebuild the listing
        // into the driver-managed buffer. Later calls just drain from `marker`.
        if marker.is_none() {
            // We are the ones who have to honour the pattern: the entries we
            // write here are what the application gets back, so ignoring it
            // turned `FindFirstFile("*.txt")` into a full directory dump.
            let pattern = pattern.map(Self::pattern_text);
            let lock = context.dirbuffer.acquire(true, None)?;
            for node in self.meta.readdir(context.ino) {
                if !mapping::name_matches(pattern.as_deref(), &node.name) {
                    continue;
                }
                // 255 = the crate's default DirInfo name-buffer size; the const
                // generic does not participate in inference and must be pinned.
                let mut di = DirInfo::<255>::new();
                self.fill(&node, di.file_info_mut());
                di.set_name(&node.name)?;
                lock.write(&mut di)?;
            }
        }
        // Stream buffered entries back to the caller from the marker position.
        Ok(context.dirbuffer.read(marker, buffer))
    }

    fn set_file_size(
        &self,
        context: &Self::FileContext,
        new_size: u64,
        _set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        self.check_content_writable()?;
        let key = context.data_key()?;
        self.backend
            .truncate(key, new_size)
            .map_err(FspError::from)?;
        if let Some(node) = self.meta.getattr(context.ino) {
            self.fill(&node, file_info);
        } else {
            file_info.file_size = new_size;
            file_info.allocation_size = new_size;
            file_info.last_write_time = mapping::unix_secs_to_filetime(mapping::now_unix_secs());
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn set_basic_info(
        &self,
        context: &Self::FileContext,
        _file_attributes: u32,
        _creation_time: u64,
        last_access_time: u64,
        last_write_time: u64,
        _last_change_time: u64,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        self.check_writable()?;
        // Convert the timestamps the caller actually set and persist them. A
        // null FILETIME is WinFsp's "unchanged", so it must not reach the tree
        // as an epoch timestamp, and the access time keeps its own value rather
        // than being written from the write time (see `mapping::basic_info_times`
        // for the request shape this comes from).
        let (atime, mtime) = mapping::basic_info_times(last_access_time, last_write_time);
        self.meta.set_times(context.ino, atime, mtime);
        if let Some(node) = self.meta.getattr(context.ino) {
            self.fill(&node, file_info);
        }
        Ok(())
    }

    fn set_delete(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        delete_file: bool,
    ) -> Result<()> {
        self.check_writable()?;
        // WinFsp: never delete here — only record the intent, honoured in
        // `cleanup` when the last handle closes. Interior mutability via the
        // atomic flag (we only have `&context`).
        context.delete_pending.store(delete_file, Ordering::SeqCst);
        Ok(())
    }

    fn rename(
        &self,
        _context: &Self::FileContext,
        file_name: &U16CStr,
        new_file_name: &U16CStr,
        replace_if_exists: bool,
    ) -> Result<()> {
        self.check_writable()?;
        let old_parts = Self::parts(file_name);
        let old_name = old_parts
            .last()
            .cloned()
            .ok_or_else(|| nt(mapping::STATUS_INVALID_PARAMETER))?;
        let new_parts = Self::parts(new_file_name);
        let new_name = new_parts
            .last()
            .cloned()
            .ok_or_else(|| nt(mapping::STATUS_INVALID_PARAMETER))?;
        // Both parents in one walk: a move inside one directory is the common
        // case, and two `parent_ino` calls would send that identical chain to
        // the meta-server twice. A missing chain on either side still answers
        // `STATUS_OBJECT_PATH_NOT_FOUND`, as before.
        let (old_parent, new_parent) =
            mapping::resolve_parents(&*self.meta, &old_parts, &new_parts)
                .ok_or_else(|| nt(mapping::STATUS_OBJECT_PATH_NOT_FOUND))?;
        // GroveFS rename: pass the caller's own intent through. `MoveFileEx`
        // without MOVEFILE_REPLACE_EXISTING (and plain `MoveFile`) means "fail if
        // the target exists"; hardcoding `noreplace = false` here used to
        // destroy that target file silently. See `mapping::rename_noreplace`.
        self.meta
            .rename(
                old_parent,
                &old_name,
                new_parent,
                &new_name,
                mapping::rename_noreplace(replace_if_exists),
            )
            .map_err(|e| nt(mapping::meta_err_to_status(e)))?;
        Ok(())
    }

    fn flush(&self, context: Option<&Self::FileContext>, _file_info: &mut FileInfo) -> Result<()> {
        if let Some(ctx) = context {
            if let Ok(key) = ctx.data_key() {
                // No object means nothing was ever written, which means the flush
                // has already succeeded — the same verdict the kernel mount's
                // `fsync` gives an absent object. Every other error still fails.
                if let Err(e) = self.backend.fsync(key) {
                    if !mapping::object_never_written(&e) {
                        return Err(FspError::from(e));
                    }
                }
            }
        }
        Ok(())
    }

    fn cleanup(&self, context: &Self::FileContext, _file_name: Option<&U16CStr>, _flags: u32) {
        // Perform the deferred delete requested via `set_delete`.
        if !context.delete_pending.load(Ordering::SeqCst) || self.read_only {
            return;
        }
        if let Some(node) = self.meta.getattr(context.ino) {
            // The returned key (if the last reference went away) is GC'd by the
            // data plane; here we only drop the namespace entry.
            let _ = self.meta.unlink(node.parent_id, &node.name);
        }
    }

    fn close(&self, _context: Self::FileContext) {
        // The view tree and object store own their state; nothing per-handle to
        // release. `DirBuffer` (inside the context) drops with the value.
    }

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> Result<()> {
        let st = self.backend.statvfs().map_err(FspError::from)?;
        // `VolumeInfo` sizes are BYTES (not sectors): total and free capacity.
        out_volume_info.total_size = st.tblocks.saturating_mul(st.bsize);
        out_volume_info.free_size = st.bavail.saturating_mul(st.bsize);
        Ok(())
    }
}
