//! The operator's brakes, and the one reader of them.
//!
//! `Released` carries a `Grant`: it cannot be built outside this module, so it
//! exists only as the reading of a released instance brake and a released
//! swarm brake. The Grant names the
//! instance whose store was read and carries nothing else: no money, no cap. The store is at a fixed place, `CONTROL_ROOT`,
//! and the one reader takes the instance only: no function, argument, variable
//! or flag lets a caller choose a root, a path or a source, so a Grant is the
//! proof that this instance's own root-owned store released. Only a
//! `#[cfg(test)]` override inside this crate moves the root.
//!
//! State is a CultCache single-file store at
//! `/etc/gamecult/minds/<instance>/control.cc`, root-owned and world-readable.
//! The operator's CLI replaces a document whole; every organ that acts calls
//! `read_effective` before the consequence and takes its answer as given. Who wakes and when is the
//! heartbeat's.
//!
//! Fail closed: the reader's only route to `Released` is a decodable instance
//! store holding a released brake and a released swarm envelope. Anything else
//! (no file, no brake, a held brake, bytes that do not decode, a store
//! holding any document but a brake, a file that cannot be read) is `Held`, with the reason.
//!
//! The reader opens the file read-only through CultCache's read-only snapshot
//! door: it takes no lock and creates no sibling file, so the units she runs as
//! need no write authority anywhere under `/etc`. Writing is the operator's;
//! the filesystem is the authority. The writer only refuses to write through an
//! existing directory, lock or store that is not root's or that group or world
//! can write (`UnsafeStore`); it checks no caller identity.
//!
//! The swarm has one more store of the same kind, `CONTROL_ROOT/swarm.cc`: a
//! file beside the instance directories, so no instance name reaches it. It
//! holds the swarm's brake and nothing else: a store still holding a swarm dial
//! or a share from the dollar-metering days reads `Held(Undecodable)` and is
//! never migrated. `read_envelope` is its one reader, fail closed like
//! `read_effective`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use cultcache_rs::{CultCache, CultCacheEnvelope, DatabaseEntry, SingleFileMessagePackBackingStore};
use eureka_pipeline::Slug;

/// Where every instance's control directory lives. The reader reads only here;
/// the operator's CLI takes its own `--root` for writing and display.
pub const CONTROL_ROOT: &str = "/etc/gamecult/minds";

/// The one key each control document has in the store.
pub const BRAKE_KEY: &str = "brake";

/// The swarm's store, a file directly under `CONTROL_ROOT`.
pub const SWARM_FILE: &str = "swarm.cc";

/// `<root>/swarm.cc`.
pub fn swarm_path(root: &Path) -> PathBuf {
    root.join(SWARM_FILE)
}

/// `<root>/<instance>/control.cc`, after the leaf's slug grammar has passed, so
/// an instance name cannot walk out of the root.
pub fn control_path(root: &Path, instance: &Slug) -> Result<PathBuf> {
    instance.validate_slug().map_err(|_| anyhow::anyhow!("the instance is not a slug"))?;
    Ok(root.join(&instance.0).join("control.cc"))
}

/// The brake: released means the operator allows her to act.
#[derive(Clone, Debug, PartialEq, Eq, DatabaseEntry)]
#[cultcache(type = "eureka.control.brake.v1", schema = "ControlBrake")]
pub struct Brake {
    #[cultcache(key = 0)]
    pub released: bool,
    #[cultcache(key = 1)]
    pub set_at: DateTime<Utc>,
    #[cultcache(key = 2)]
    pub set_by: String,
}

/// Why the reader said held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldReason {
    BrakeAbsent,
    BrakeHeld,
    Undecodable,
}

/// What the operator's store allows right now.
#[derive(Debug, PartialEq, Eq)]
pub enum Effective {
    Held { reason: HeldReason },
    Released(Grant),
}

/// The proof that the instance brake and the swarm brake were released when
/// read, in the root-owned stores of `instance`. Its fields are private and only
/// `read_effective` makes one.
///
/// Outside this crate the type system leaves no way to make one: the fields are
/// private, there is no public constructor, and the derives give no path (no
/// `Default`, `Clone`, `Deserialize` or `From`). Each way is tried here and
/// refused:
///
/// ```compile_fail,E0451
/// use mind_body::control::Grant;
/// // a struct literal
/// let _ = Grant { instance: eureka_pipeline::Slug("eureka".into()) };
/// ```
///
/// ```compile_fail,E0277
/// // not Default
/// let _: mind_body::control::Grant = Default::default();
/// ```
///
/// ```compile_fail,E0599
/// // not Clone, so a reading cannot be copied
/// fn copy(grant: &mind_body::control::Grant) -> mind_body::control::Grant {
///     grant.clone()
/// }
/// ```
///
/// ```compile_fail,E0277
/// // not Deserialize
/// fn read<T: serde::de::DeserializeOwned>() {}
/// read::<mind_body::control::Grant>();
/// ```
///
/// ```compile_fail,E0277
/// // not From its parts
/// use mind_body::control::Grant;
/// let _ = Grant::from(eureka_pipeline::Slug("eureka".into()));
/// ```
#[derive(Debug, PartialEq, Eq)]
pub struct Grant {
    instance: Slug,
}

impl Grant {
    /// The instance whose control store this was read from.
    pub fn instance(&self) -> &Slug {
        &self.instance
    }
}

/// The instance store's contents, decoded and not yet judged.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ControlState {
    pub brake: Option<Brake>,
}

impl ControlState {
    /// The one derivation. Order: the instance brake, then the swarm brake;
    /// each failing rung is its own reason.
    pub(crate) fn effective(&self, instance: &Slug, swarm: SwarmEffective) -> Effective {
        let held = |reason| Effective::Held { reason };
        let Some(brake) = &self.brake else {
            return held(HeldReason::BrakeAbsent);
        };
        if !brake.released {
            return held(HeldReason::BrakeHeld);
        }
        match swarm {
            SwarmEffective::Held(reason) => held(reason),
            SwarmEffective::Released => Effective::Released(Grant { instance: instance.clone() }),
        }
    }
}

/// The reader's port: the store's envelopes as one snapshot. An absent store is
/// an empty snapshot; an unreadable one is an error.
pub trait ControlSource {
    fn snapshot(&self) -> Result<Vec<CultCacheEnvelope>>;
}

/// The real source: the control file, read without locks and without writes.
pub struct FileSource {
    path: PathBuf,
}

impl FileSource {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl ControlSource for FileSource {
    fn snapshot(&self) -> Result<Vec<CultCacheEnvelope>> {
        // Guard against symlinks and FIFOs (blocking open DoS) before handing
        // the path to CultCache's read-only snapshot reader.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut opts = std::fs::OpenOptions::new();
            opts.read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            match opts.open(&self.path) {
                Ok(file) => {
                    let meta = file.metadata().with_context(|| {
                        format!("failed to stat control store {}", self.path.display())
                    })?;
                    if !meta.is_file() {
                        bail!(
                            "control store {} is not a regular file",
                            self.path.display()
                        );
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("failed to open control store {}", self.path.display())
                    });
                }
            }
        }
        SingleFileMessagePackBackingStore::new(&self.path).pull_all_read_only_snapshot()
    }
}

fn registered_cache() -> Result<CultCache> {
    let mut cache = CultCache::new();
    cache.register_entry_type::<Brake>()?;
    Ok(cache)
}

fn swarm_cache() -> Result<CultCache> {
    let mut cache = CultCache::new();
    cache.register_entry_type::<Brake>()?;
    Ok(cache)
}

/// Decodes the instance store into its brake. Any envelope the cache does not
/// know, or any payload that does not decode, is an error: a store the reader
/// cannot fully read is not one it may act on.
pub fn load_state(source: &impl ControlSource) -> Result<ControlState> {
    let mut cache = registered_cache()?;
    for envelope in source.snapshot().context("control store cannot be read")? {
        cache.put_raw_envelope(envelope)?;
    }
    Ok(ControlState { brake: cache.get::<Brake>(BRAKE_KEY)? })
}

/// The only reader every acting organ uses (the heartbeat, the Persona organ).
/// The stores are `instance`'s own brake at `CONTROL_ROOT/<instance>/control.cc`
/// and the swarm's at `CONTROL_ROOT/swarm.cc`; the caller supplies neither a
/// root, a path nor a source. An instance that is not a slug reads as held.
///
/// Nothing outside this crate can name another place:
///
/// ```compile_fail
/// use eureka_pipeline::Slug;
/// // a root is not an argument
/// let _ = mind_body::control::read_effective(std::path::Path::new("/tmp"), &Slug("eureka".into()));
/// ```
///
/// ```compile_fail
/// // there is no reader over a source of the caller's
/// let _ = mind_body::control::read_effective_from;
/// ```
///
/// The same preamble with the real call compiles:
///
/// ```
/// use eureka_pipeline::Slug;
/// let _ = mind_body::control::read_effective(&Slug("eureka".into()));
/// ```
pub fn read_effective(instance: &Slug) -> Effective {
    let root = control_root();
    match control_path(&root, instance) {
        Ok(path) => derive(&FileSource::new(path), &FileSource::new(swarm_path(&root)), instance),
        Err(_) => Effective::Held { reason: HeldReason::Undecodable },
    }
}

/// Checks only `<CONTROL_ROOT>/<instance>/control.cc` without consulting `swarm.cc`.
/// Used by the 1-Mind Face driver so Nibu can run while `swarm.cc` holds legacy units.
pub(crate) fn instance_brake_released(instance: &Slug) -> std::result::Result<(), HeldReason> {
    let root = control_root();
    let Ok(path) = control_path(&root, instance) else {
        return Err(HeldReason::Undecodable);
    };
    let Ok(state) = load_state(&FileSource::new(path)) else {
        return Err(HeldReason::Undecodable);
    };
    match state.brake {
        None => Err(HeldReason::BrakeAbsent),
        Some(brake) if !brake.released => Err(HeldReason::BrakeHeld),
        Some(_) => Ok(()),
    }
}

#[cfg(not(test))]
fn control_root() -> PathBuf {
    PathBuf::from(CONTROL_ROOT)
}

// The test seam: this crate's own tests move the root for their thread. It
// does not exist in a library build, and it is not a cargo feature.
#[cfg(test)]
thread_local! {
    static TEST_ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn control_root() -> PathBuf {
    TEST_ROOT.with(|root| root.borrow().clone()).unwrap_or_else(|| PathBuf::from(CONTROL_ROOT))
}

/// Runs `body` with the reader pointed at `root` on this thread.
#[cfg(test)]
pub(crate) fn with_root<T>(root: &Path, body: impl FnOnce() -> T) -> T {
    let before = TEST_ROOT.with(|cell| cell.replace(Some(root.to_path_buf())));
    let result = body();
    TEST_ROOT.with(|cell| cell.replace(before));
    result
}

/// The derivation over any two sources, the instance's and the swarm's. The
/// reader, the organs' gates and the CLI's `show` (display only: its output is
/// text) are its callers; nothing public returns its result for a source of the
/// caller's.
pub(crate) fn derive(source: &impl ControlSource, swarm: &impl ControlSource, instance: &Slug) -> Effective {
    match load_state(source) {
        Ok(state) => state.effective(instance, derive_swarm(swarm)),
        Err(_) => Effective::Held { reason: HeldReason::Undecodable },
    }
}

#[cfg(test)]
mod tests;

/// The operator's writer over one control file. Each setter replaces its
/// document whole; the other document is untouched. The file is created on the
/// first write.
pub struct ControlWriter {
    cache: CultCache,
    path: PathBuf,
}

/// The modes the store is created with, whatever the operator's umask: the
/// directory and the files under it are world-readable and writable by their
/// owner alone, which is what makes the filesystem the write authority.
const DIR_MODE: u32 = 0o755;
const FILE_MODE: u32 = 0o644;

#[cfg(unix)]
pub(crate) fn set_mode_world_readable(path: &Path) -> Result<()> {
    set_mode(path, FILE_MODE)
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use rustix::fs::{CWD, FileType, Mode, OFlags, fchmod, fstat, openat};
    let meta = std::fs::symlink_metadata(path).with_context(|| format!("failed to inspect {}", path.display()))?;
    if meta.file_type().is_symlink() {
        bail!("refusing to set mode on symlink {}", path.display());
    }
    let expect_dir = meta.is_dir();
    let flags = if expect_dir {
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::DIRECTORY
    } else {
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK
    };
    let fd = openat(CWD, path, flags, Mode::empty())
        .with_context(|| format!("failed to open {} without following symlinks", path.display()))?;
    let st = fstat(&fd).with_context(|| format!("failed to fstat {}", path.display()))?;
    if rustix::process::geteuid().is_root() && st.st_uid != 0 {
        bail!("refusing to set mode on non-root path {}", path.display());
    }
    let ftype = FileType::from_raw_mode(st.st_mode);
    if expect_dir && ftype != FileType::Directory {
        bail!("refusing to set mode on non-directory {}", path.display());
    }
    if !expect_dir && ftype != FileType::RegularFile {
        bail!("refusing to set mode on non-regular file {}", path.display());
    }
    fchmod(&fd, Mode::from_raw_mode(mode)).with_context(|| format!("failed to set the mode of {}", path.display()))
}

#[cfg(unix)]
static UMASK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) static TEST_UMASK_RW: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[cfg(test)]
thread_local! {
    pub(crate) static OWNS_TEST_UMASK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(unix)]
struct UmaskGuard {
    previous: rustix::fs::Mode,
    _lock: std::sync::MutexGuard<'static, ()>,
    #[cfg(test)]
    _test_read: Option<std::sync::RwLockReadGuard<'static, ()>>,
}

#[cfg(unix)]
impl UmaskGuard {
    fn new(mask: u32) -> Self {
        #[cfg(test)]
        let test_read = if OWNS_TEST_UMASK.get() {
            None
        } else {
            Some(TEST_UMASK_RW.read().unwrap_or_else(|e| e.into_inner()))
        };
        let lock = UMASK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = rustix::process::umask(rustix::fs::Mode::from_raw_mode(mask));
        Self {
            previous,
            _lock: lock,
            #[cfg(test)]
            _test_read: test_read,
        }
    }
}

#[cfg(unix)]
impl Drop for UmaskGuard {
    fn drop(&mut self) {
        let _ = rustix::process::umask(self.previous);
    }
}

#[cfg(not(unix))]
struct UmaskGuard;

#[cfg(not(unix))]
impl UmaskGuard {
    fn new(_mask: u32) -> Self {
        Self
    }
}

/// A control path the writer will not write through: it is not root's, or
/// group or world can write it. Names the path, its mode and its owner.
#[derive(Debug)]
pub struct UnsafeStore {
    pub path: PathBuf,
    pub mode: u32,
    pub uid: u32,
}

impl std::fmt::Display for UnsafeStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "refusing to write: {} is mode {:04o} owned by uid {}; it must be owned by root (uid 0) and not group- or world-writable",
            self.path.display(),
            self.mode,
            self.uid
        )
    }
}

impl std::error::Error for UnsafeStore {}

#[cfg(unix)]
fn require_root_only_writable(path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).with_context(|| format!("failed to inspect {}", path.display()))?;
    if meta.file_type().is_symlink() {
        bail!("refusing to write through symlink {}", path.display());
    }
    let (mode, uid) = (meta.mode() & 0o7777, meta.uid());
    if uid != 0 || mode & 0o022 != 0 {
        return Err(UnsafeStore { path: path.to_path_buf(), mode, uid }.into());
    }
    Ok(())
}

#[cfg(not(unix))]
fn require_root_only_writable(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn set_mode_world_readable(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn require_root_only_writable_ancestor(path: &Path, allow_sticky: bool) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).with_context(|| format!("failed to inspect {}", path.display()))?;
    if meta.file_type().is_symlink() {
        bail!("refusing to write through symlink {}", path.display());
    }
    let (mode, uid) = (meta.mode() & 0o7777, meta.uid());
    let sticky_ok = allow_sticky && (mode & 0o1000) != 0;
    if uid != 0 || ((mode & 0o022) != 0 && !sticky_ok) {
        return Err(UnsafeStore { path: path.to_path_buf(), mode, uid }.into());
    }
    Ok(())
}

#[cfg(not(unix))]
fn require_root_only_writable_ancestor(_path: &Path, _allow_sticky: bool) -> Result<()> {
    Ok(())
}

/// Resolves a control path lexically to an absolute path (prepending
/// `current_dir()` when relative, dropping `.`, and refusing empty or `..`
/// components) WITHOUT following symlinks, so ancestor checks always inspect
/// the complete chain from `/` down to the store directory.
fn resolve_lexical_absolute(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        bail!("refusing empty control path");
    }
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .context("failed to read current working directory for relative control path")?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                bail!("refusing to traverse '..' in control path {}", path.display());
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Ok(normalized)
}

/// Validates existing control path, lock file, directory, and every existing
/// ancestor BEFORE opening or pulling any backing store as root.
fn validate_existing_store_paths(path: &Path) -> Result<()> {
    let abs_path = resolve_lexical_absolute(path)?;
    let directory = abs_path.parent().context("control path has no directory")?;
    let mut lock_name = abs_path.file_name().context("control path has no file name")?.to_os_string();
    lock_name.push(".lock");
    let lock = abs_path.with_file_name(lock_name);
    for existing in [directory, lock.as_path(), abs_path.as_path()] {
        match std::fs::symlink_metadata(existing) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    bail!("refusing to write through symlink {}", existing.display());
                }
                if existing == directory && !meta.is_dir() {
                    bail!("refusing to write: {} is not a directory", existing.display());
                }
                if existing != directory && !meta.is_file() {
                    bail!("refusing to write: {} is not a regular file", existing.display());
                }
                require_root_only_writable(existing)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("failed to inspect {}", existing.display())),
        }
    }
    let mut saw_missing = false;
    let mut checked_deepest_existing = false;
    for ancestor in directory.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    bail!("refusing to write through symlink {}", ancestor.display());
                }
                if !meta.is_dir() {
                    bail!("refusing to write: {} is not a directory", ancestor.display());
                }
                // Neither the store directory itself nor the deepest existing
                // ancestor under which missing directories will be created may
                // be a world-writable sticky directory (such as /tmp).
                let allow_sticky = if ancestor == directory {
                    false
                } else if saw_missing && !checked_deepest_existing {
                    checked_deepest_existing = true;
                    false
                } else {
                    true
                };
                require_root_only_writable_ancestor(ancestor, allow_sticky)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                saw_missing = true;
            }
            Err(err) => return Err(err).with_context(|| format!("failed to inspect {}", ancestor.display())),
        }
    }
    Ok(())
}

/// Before the first write: the control directory exists at 0755 and the
/// lock file at 0644, set explicitly because creation takes the umask.
/// A directory, lock or store that already exists must be root's and not
/// group- or world-writable, else the write is refused (`UnsafeStore`): the
/// operator fixes the install. Called after a setter's own refusals, so a
/// refused write creates nothing.
fn prepare_store(path: &Path) -> Result<()> {
    validate_existing_store_paths(path)?;
    let abs_path = resolve_lexical_absolute(path)?;
    let directory = abs_path.parent().context("control path has no directory")?;
    let mut lock_name = abs_path.file_name().context("control path has no file name")?.to_os_string();
    lock_name.push(".lock");
    let lock = abs_path.with_file_name(lock_name);
    // Every directory this write creates is 0755, ancestors included: a
    // restrictive process umask would otherwise leave /etc/gamecult/minds
    // untraversable by the units that only read.
    let mut missing = Vec::new();
    let mut checked_deepest_existing = false;
    for ancestor in directory.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    bail!("refusing to write through symlink {}", ancestor.display());
                }
                if !meta.is_dir() {
                    bail!("refusing to write: {} is not a directory", ancestor.display());
                }
                let allow_sticky = if ancestor == directory {
                    false
                } else if !missing.is_empty() && !checked_deepest_existing {
                    checked_deepest_existing = true;
                    false
                } else {
                    true
                };
                require_root_only_writable_ancestor(ancestor, allow_sticky)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                missing.push(ancestor);
            }
            Err(err) => return Err(err).with_context(|| format!("failed to inspect {}", ancestor.display())),
        }
    }
    if !missing.is_empty() {
        let _umask = UmaskGuard::new(0o022);
        std::fs::create_dir_all(directory).with_context(|| format!("failed to create {}", directory.display()))?;
        for created in missing {
            set_mode(created, DIR_MODE)?;
        }
    }
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(FILE_MODE).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let lock_file = opts.open(&lock).with_context(|| format!("failed to open {}", lock.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let fmeta = lock_file.metadata().with_context(|| format!("failed to fstat {}", lock.display()))?;
            if !fmeta.is_file() {
                bail!("refusing to write: lock {} is not a regular file", lock.display());
            }
            lock_file
                .set_permissions(std::fs::Permissions::from_mode(FILE_MODE))
                .with_context(|| format!("failed to set the mode of {}", lock.display()))?;
        }
        let _ = lock_file;
    }
    Ok(())
}

impl ControlWriter {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        validate_existing_store_paths(&path)?;
        let mut cache = registered_cache()?;
        cache.add_generic_backing_store(SingleFileMessagePackBackingStore::new(&path))?;
        cache.pull_all_backing_stores()?;
        // A pull carries a record no registered type claims instead of refusing it; the writer still must not write beside one.
        if !cache.foreign_records().is_empty() {
            bail!("{} holds a record this control store does not read: archive it, nothing migrates it", path.display());
        }
        Ok(Self { cache, path })
    }

    fn prepare(&self) -> Result<()> {
        prepare_store(&self.path)
    }

    /// After a write: the store file the atomic rename put in place takes the
    /// umask-free mode. CultCache stages with the process umask and offers no
    /// way to pass a mode, so this is where the mode can be set.
    fn settle(&self) -> Result<()> {
        set_mode(&self.path, FILE_MODE)
    }

    pub fn set_brake(&mut self, released: bool, set_at: DateTime<Utc>, set_by: &str) -> Result<()> {
        let brake = Brake { released, set_at, set_by: set_by.to_string() };
        self.prepare()?;
        let _umask = UmaskGuard::new(0o022);
        self.cache.put(BRAKE_KEY, &brake)?;
        drop(_umask);
        self.settle()
    }
}

// ---------------------------------------------------------------------------
// The swarm store: `CONTROL_ROOT/swarm.cc`.
// ---------------------------------------------------------------------------

/// The swarm store's contents, decoded and not yet judged.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SwarmState {
    pub brake: Option<Brake>,
}

/// What the swarm store allows right now.
#[derive(Debug, PartialEq, Eq)]
pub enum SwarmEffective {
    Held(HeldReason),
    Released,
}

impl SwarmState {
    /// The one derivation: the swarm brake, released.
    pub(crate) fn effective(&self) -> SwarmEffective {
        match &self.brake {
            None => SwarmEffective::Held(HeldReason::BrakeAbsent),
            Some(brake) if !brake.released => SwarmEffective::Held(HeldReason::BrakeHeld),
            Some(_) => SwarmEffective::Released,
        }
    }
}

/// Decodes the swarm store. An envelope the cache does not know, or a payload
/// that does not decode, is an error.
pub fn load_swarm_state(source: &impl ControlSource) -> Result<SwarmState> {
    let mut cache = swarm_cache()?;
    for envelope in source.snapshot().context("swarm store cannot be read")? {
        cache.put_raw_envelope(envelope)?;
    }
    Ok(SwarmState { brake: cache.get::<Brake>(BRAKE_KEY)? })
}

/// The one reader of the swarm store, at `CONTROL_ROOT/swarm.cc`; the caller
/// supplies neither a root, a path nor a source. Anything but a decodable store
/// holding a released brake is `Held`, with the reason.
pub fn read_envelope() -> SwarmEffective {
    derive_swarm(&FileSource::new(swarm_path(&control_root())))
}

/// The derivation over any source; the CLI's `show` is its other caller.
pub(crate) fn derive_swarm(source: &impl ControlSource) -> SwarmEffective {
    match load_swarm_state(source) {
        Ok(state) => state.effective(),
        Err(_) => SwarmEffective::Held(HeldReason::Undecodable),
    }
}

/// The operator's writer over the swarm file, with the same root-only refusals
/// as `ControlWriter`.
pub struct SwarmWriter {
    cache: CultCache,
    path: PathBuf,
}

impl SwarmWriter {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        validate_existing_store_paths(&path)?;
        let mut cache = swarm_cache()?;
        cache.add_generic_backing_store(SingleFileMessagePackBackingStore::new(&path))?;
        cache.pull_all_backing_stores()?;
        // A pull carries a record no registered type claims instead of refusing it; the writer still must not write beside one.
        if !cache.foreign_records().is_empty() {
            bail!("{} holds a record this swarm store does not read: archive it, nothing migrates it", path.display());
        }
        Ok(Self { cache, path })
    }

    fn settle(&self) -> Result<()> {
        set_mode(&self.path, FILE_MODE)
    }

    pub fn set_brake(&mut self, released: bool, set_at: DateTime<Utc>, set_by: &str) -> Result<()> {
        let brake = Brake { released, set_at, set_by: set_by.to_string() };
        prepare_store(&self.path)?;
        let _umask = UmaskGuard::new(0o022);
        self.cache.put(BRAKE_KEY, &brake)?;
        drop(_umask);
        self.settle()
    }
}
