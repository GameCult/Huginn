//! The reader's tests, in the crate because they move the reader's root with
//! the `#[cfg(test)]` seam: no caller outside the crate can. Every test works in
//! a temporary directory through the same file door the units use; nothing
//! touches `/etc`. They run as root in the verify container like the writer's.

use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeZone, Utc};
use cultcache_rs::{CultCache, DatabaseEntry, SingleFileMessagePackBackingStore};
use eureka_pipeline::Slug;

use super::*;

fn at(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
}

/// The store of the instance `eureka` under the root `dir`.
fn store_path(dir: &Path) -> PathBuf {
    dir.join("eureka").join("control.cc")
}

fn held(reason: HeldReason) -> Effective {
    Effective::Held { reason }
}

/// The real reader's answer for the store at `<root>/<instance>/control.cc`,
/// with the reader's root moved to `<root>` on this thread.
fn effective(path: &Path) -> Effective {
    let directory = path.parent().unwrap();
    let instance = Slug(directory.file_name().unwrap().to_str().unwrap().into());
    with_root(directory.parent().unwrap(), || read_effective(&instance))
}

#[test]
fn an_absent_store_reads_as_held() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(effective(&store_path(dir.path())), held(HeldReason::BrakeAbsent));
    assert!(!store_path(dir.path()).exists(), "reading must not create the store");
}

#[test]
fn a_path_that_cannot_be_read_as_a_file_reads_as_held() {
    let dir = tempfile::tempdir().unwrap();
    // A directory sits where the store should be: it exists and cannot be read as a file.
    let path = store_path(dir.path());
    std::fs::create_dir_all(&path).unwrap();
    assert_eq!(effective(&path), held(HeldReason::Undecodable));
}

#[test]
fn a_brake_payload_that_does_not_decode_makes_the_store_undecodable() {
    // Same type id as the brake, a different shape: the payload cannot decode as a Brake.
    #[derive(Clone, Debug, PartialEq, Eq, DatabaseEntry)]
    #[cultcache(type = "eureka.control.brake.v1", schema = "ControlBrake")]
    struct WrongBrake {
        #[cultcache(key = 0)]
        released: String,
    }
    let dir = tempfile::tempdir().unwrap();
    let path = store_path(dir.path());
    let mut cache = CultCache::new();
    cache.register_entry_type::<WrongBrake>().unwrap();
    cache.add_generic_backing_store(SingleFileMessagePackBackingStore::new(&path)).unwrap();
    cache.pull_all_backing_stores().unwrap();
    cache.put(BRAKE_KEY, &WrongBrake { released: "yes".into() }).unwrap();
    assert_eq!(effective(&path), held(HeldReason::Undecodable));
}

/// The swarm store with its brake released, and nothing else in it.
fn release_swarm(root: &Path) {
    SwarmWriter::open(swarm_path(root)).unwrap().set_brake(true, at(0), "op").unwrap();
}

/// A written instance store with its brake released, and a released swarm.
fn released_store(dir: &Path) -> PathBuf {
    let path = store_path(dir);
    ControlWriter::open(&path).unwrap().set_brake(true, at(0), "op").unwrap();
    release_swarm(dir);
    path
}

#[test]
fn both_brakes_released_is_a_grant_for_the_instance_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let path = released_store(dir.path());
    let Effective::Released(grant) = effective(&path) else { panic!("held") };
    assert_eq!(grant.instance(), &Slug("eureka".into()));
}

#[test]
fn either_held_brake_or_an_absent_one_holds_with_its_own_reason() {
    let dir = tempfile::tempdir().unwrap();
    let path = released_store(dir.path());
    SwarmWriter::open(swarm_path(dir.path())).unwrap().set_brake(false, at(1), "op").unwrap();
    assert_eq!(effective(&path), held(HeldReason::BrakeHeld), "a held swarm brake stops every instance");
    release_swarm(dir.path());
    ControlWriter::open(&path).unwrap().set_brake(false, at(2), "op").unwrap();
    assert_eq!(effective(&path), held(HeldReason::BrakeHeld), "a held instance brake stops her");
    let other = tempfile::tempdir().unwrap();
    ControlWriter::open(store_path(other.path())).unwrap().set_brake(true, at(0), "op").unwrap();
    assert_eq!(effective(&store_path(other.path())), held(HeldReason::BrakeAbsent), "no swarm store is no swarm brake");
}

#[test]
fn instance_brake_released_ignores_swarm_and_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let slug = Slug("eureka".into());
    let path = store_path(dir.path());

    // Absent instance store -> BrakeAbsent.
    assert_eq!(with_root(dir.path(), || instance_brake_released(&slug)), Err(HeldReason::BrakeAbsent));

    // Held instance brake -> BrakeHeld.
    ControlWriter::open(&path).unwrap().set_brake(false, at(0), "op").unwrap();
    assert_eq!(with_root(dir.path(), || instance_brake_released(&slug)), Err(HeldReason::BrakeHeld));

    // Released instance brake succeeds even when swarm.cc is absent or held.
    ControlWriter::open(&path).unwrap().set_brake(true, at(1), "op").unwrap();
    assert_eq!(with_root(dir.path(), || instance_brake_released(&slug)), Ok(()));
    SwarmWriter::open(swarm_path(dir.path())).unwrap().set_brake(false, at(2), "op").unwrap();
    assert_eq!(with_root(dir.path(), || instance_brake_released(&slug)), Ok(()));
    assert_eq!(effective(&path), held(HeldReason::BrakeHeld));

    // Undecodable instance store (directory or bad slug) -> Undecodable.
    let bad_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(store_path(bad_dir.path())).unwrap();
    assert_eq!(with_root(bad_dir.path(), || instance_brake_released(&slug)), Err(HeldReason::Undecodable));
    assert_eq!(with_root(dir.path(), || instance_brake_released(&Slug("../bad".into()))), Err(HeldReason::Undecodable));
}

/// A document of the dollar-metering days, standing in for what an old `swarm.cc` holds.
#[derive(Clone, Debug, PartialEq, Eq, DatabaseEntry)]
#[cultcache(type = "eureka.control.swarm_dial.v1", schema = "OldSwarmDial")]
struct OldDial {
    #[cultcache(key = 0)]
    heat: String,
}

#[derive(Clone, Debug, PartialEq, Eq, DatabaseEntry)]
#[cultcache(type = "eureka.control.share.v1", schema = "OldShare")]
struct OldShare {
    #[cultcache(key = 0)]
    weight: String,
}

#[test]
fn an_old_swarm_store_holding_a_dial_or_a_share_reads_as_held_undecodable_and_is_never_migrated() {
    for old in ["dial", "share"] {
        let dir = tempfile::tempdir().unwrap();
        let path = released_store(dir.path());
        let mut cache = CultCache::new();
        cache.register_entry_type::<Brake>().unwrap();
        cache.register_entry_type::<OldDial>().unwrap();
        cache.register_entry_type::<OldShare>().unwrap();
        cache.add_generic_backing_store(SingleFileMessagePackBackingStore::new(swarm_path(dir.path()))).unwrap();
        cache.pull_all_backing_stores().unwrap();
        match old {
            "dial" => {
                cache.put("dial", &OldDial { heat: "1".into() }).unwrap();
            }
            _ => {
                cache.put("eureka", &OldShare { weight: "1".into() }).unwrap();
            }
        }
        assert_eq!(effective(&path), held(HeldReason::Undecodable), "{old}: the brake in the same file does not rescue it");
        assert_eq!(read_swarm_for_test(dir.path()), SwarmEffective::Held(HeldReason::Undecodable));
    }
}

fn read_swarm_for_test(root: &Path) -> SwarmEffective {
    with_root(root, read_envelope)
}

#[test]
fn the_stores_are_written_world_readable_and_root_only_writable() {
    let dir = tempfile::tempdir().unwrap();
    let path = released_store(dir.path());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in [path.as_path(), swarm_path(dir.path()).as_path()] {
            assert_eq!(std::fs::metadata(file).unwrap().permissions().mode() & 0o777, 0o644, "{}", file.display());
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[test]
fn a_writer_refuses_to_open_over_a_store_holding_a_record_it_does_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = store_path(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut cache = CultCache::new();
    cache.register_entry_type::<OldDial>().unwrap();
    cache.add_generic_backing_store(SingleFileMessagePackBackingStore::new(&path)).unwrap();
    cache.pull_all_backing_stores().unwrap();
    cache.put("dial", &OldDial { heat: "1".into() }).unwrap();
    let before = std::fs::read(&path).unwrap();
    let refusal = ControlWriter::open(&path).err().expect("a foreign record refuses the open").to_string();
    assert!(refusal.contains("does not read"), "{refusal}");
    assert_eq!(std::fs::read(&path).unwrap(), before, "the refused open leaves the store bytes alone");
}

#[test]
fn a_swarm_writer_refuses_to_open_over_a_store_holding_a_record_it_does_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = swarm_path(dir.path());
    let mut cache = CultCache::new();
    cache.register_entry_type::<OldDial>().unwrap();
    cache.add_generic_backing_store(SingleFileMessagePackBackingStore::new(&path)).unwrap();
    cache.pull_all_backing_stores().unwrap();
    cache.put("dial", &OldDial { heat: "1".into() }).unwrap();
    let before = std::fs::read(&path).unwrap();
    let refusal = SwarmWriter::open(&path).err().expect("a foreign record refuses the open").to_string();
    assert!(refusal.contains("does not read"), "{refusal}");
    assert_eq!(std::fs::read(&path).unwrap(), before, "the refused open leaves the store bytes alone");
}

#[cfg(unix)]
#[test]
fn prepare_store_and_set_mode_reject_dangling_and_live_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let inst_dir = dir.path().join("eureka");
    std::fs::create_dir_all(&inst_dir).unwrap();
    let target = dir.path().join("victim");

    // Dangling symlink at control.cc.lock must be refused without creating victim.
    let path = inst_dir.join("control.cc");
    let lock = inst_dir.join("control.cc.lock");
    std::os::unix::fs::symlink(&target, &lock).unwrap();
    let err = prepare_store(&path).unwrap_err().to_string();
    assert!(err.contains("symlink"), "{err}");
    assert!(!target.exists(), "dangling lock symlink must not be followed");
    std::fs::remove_file(&lock).unwrap();

    // Dangling symlink at control.cc must be refused without creating victim.
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let err = prepare_store(&path).unwrap_err().to_string();
    assert!(err.contains("symlink"), "{err}");
    assert!(!target.exists(), "dangling store symlink must not be followed");
    let mode_err = set_mode_world_readable(&path).unwrap_err().to_string();
    assert!(mode_err.contains("symlink"), "{mode_err}");
    std::fs::remove_file(&path).unwrap();

    // Live symlink as an ancestor directory must be refused without writing through it.
    let real_parent = dir.path().join("real");
    std::fs::create_dir_all(&real_parent).unwrap();
    let link_parent = dir.path().join("linked");
    std::os::unix::fs::symlink(&real_parent, &link_parent).unwrap();
    let err = prepare_store(&link_parent.join("nested").join("control.cc")).unwrap_err().to_string();
    assert!(err.contains("symlink"), "{err}");
    assert!(!real_parent.join("nested").exists(), "symlink ancestor must not be traversed");
}

#[cfg(unix)]
#[test]
fn set_brake_uses_0o022_umask_and_restores_previous_umask() {
    use rustix::fs::Mode;
    use std::os::unix::fs::PermissionsExt;

    struct ExclusiveUmaskTestGuard {
        prev: Mode,
        _write: std::sync::RwLockWriteGuard<'static, ()>,
    }

    impl Drop for ExclusiveUmaskTestGuard {
        fn drop(&mut self) {
            let _ = rustix::process::umask(self.prev);
            OWNS_TEST_UMASK.set(false);
        }
    }

    let write = TEST_UMASK_RW.write().unwrap_or_else(|e| e.into_inner());
    OWNS_TEST_UMASK.set(true);
    let prev = rustix::process::umask(Mode::from_raw_mode(0o077));
    let _guard = ExclusiveUmaskTestGuard { prev, _write: write };

    let dir = tempfile::tempdir().unwrap();
    let path = store_path(dir.path());
    ControlWriter::open(&path).unwrap().set_brake(true, at(0), "op").unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o644);
    assert_eq!(std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o755);
    assert_eq!(rustix::process::umask(Mode::from_raw_mode(0o077)), Mode::from_raw_mode(0o077));

    let swarm = swarm_path(dir.path());
    SwarmWriter::open(&swarm).unwrap().set_brake(true, at(0), "op").unwrap();
    assert_eq!(std::fs::metadata(&swarm).unwrap().permissions().mode() & 0o777, 0o644);
}
