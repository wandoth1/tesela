//! Sending duplicate copies (PLAN.md §3.12), over files each test writes in its own `%TEMP%\tesela-test-<uuid>` folder.
//!
//! SAFETY: the Recycle Bin is a fake shell that moves files into a folder of the same sandbox; it uses the real event
//! receiver. The one test with the real Recycle Bin runs only with `TESELA_REAL_RECYCLE_TESTS=1`, on its own files.
#![allow(unsafe_code)]

use super::*;
use crate::basket::AddOutcome;
use crate::engine::test_hooks;
use crate::exec::{BinRoom, Elevation, RecycleShell};
use crate::log::LogWriter;
use crate::protect::ProtectionRoots;
use crate::recycle::bintest::{BinGuard, bin_usable, ids, is_mine};
use crate::roots::Roots;
use crate::rules::CategoryId;
use crate::testutil::{Sandbox, bin_lock, make_reparse_file};
use std::ffi::c_void;
use std::fs;
use std::sync::atomic::AtomicUsize;
use tesela_scanner::BrowserRoots;

const ROOMY: u64 = 1 << 40;

/// Moves what it is given into a folder of the sandbox, with the real receiver deciding what it may take.
struct Shell {
    bin: PathBuf,
    max: Mutex<Option<u64>>,
    used: Mutex<u64>,
    /// Delete permanently instead of moving.
    nuke: AtomicBool,
    /// Move another file that was put at the path.
    swap: AtomicBool,
    /// Move, without saying where to.
    hide: AtomicBool,
    ops: Mutex<Vec<Vec<PathBuf>>>,
}

impl Shell {
    fn ops(&self) -> usize {
        self.ops.lock().unwrap().len()
    }
}

impl RecycleShell for Shell {
    fn recycle(&self, items: &[recycle::SendItem]) -> recycle::BatchOutcome {
        let op = {
            let mut ops = self.ops.lock().unwrap();
            ops.push(items.iter().map(|i| i.path.clone()).collect());
            ops.len()
        };
        let core = recycle::SinkCore::for_send(items);
        for (i, item) in items.iter().enumerate() {
            let name = item.path.clone().into_os_string();
            if !core.pre_delete(name.clone()) {
                let _ = core.post_delete(
                    name,
                    windows::Win32::Foundation::E_ABORT.0,
                    recycle::BinState::Deleted,
                );
                break;
            }
            let state = if self.nuke.load(Ordering::SeqCst) {
                sys::delete_legacy_for_test(&item.path).unwrap();
                recycle::BinState::Deleted
            } else {
                let dest = self.bin.join(format!("R{op}-{i}"));
                if self.swap.load(Ordering::SeqCst) {
                    fs::rename(&item.path, item.path.with_extension("taken")).unwrap();
                    fs::write(&item.path, b"another file").unwrap();
                }
                fs::rename(&item.path, &dest).unwrap();
                if self.hide.load(Ordering::SeqCst) {
                    recycle::BinState::InBinUnknownPath
                } else {
                    recycle::BinState::InBin(dest)
                }
            };
            if core.post_delete(name, 0, state) {
                break;
            }
        }
        let (events, vetoed, sink_aborted) = core.finish();
        recycle::BatchOutcome {
            events,
            vetoed,
            sink_aborted,
            ..recycle::BatchOutcome::default()
        }
    }
    fn bin_room(&self, _root: &Path) -> BinRoom {
        BinRoom {
            max: *self.max.lock().unwrap(),
            used: Some(*self.used.lock().unwrap()),
        }
    }
    fn is_bin_path(&self, p: &Path) -> bool {
        PathKey::new(p).is_same_or_under(&PathKey::new(&self.bin))
    }
    fn fit(&self, _path: &Path, bytes: u64) -> Fit {
        match *self.max.lock().unwrap() {
            Some(max) if (bytes as u128) * 100 > (max as u128) * 90 => {
                Fit::Unfit(UnfitReason::TooBig)
            }
            _ => Fit::Fits,
        }
    }
}

struct Fixture {
    sb: Sandbox,
    c: Cleaner,
    shell: Arc<Shell>,
}

fn roots(sb: &Sandbox) -> Roots {
    for d in ["Temp", "Local", "Roaming", "Docs", "Prot"] {
        sb.mkdir(d);
    }
    Roots {
        user_temp: Some(sb.long("Temp")),
        windows_temp: None,
        browser: BrowserRoots {
            local_appdata: Some(sb.long("Local")),
            roaming_appdata: Some(sb.long("Roaming")),
        },
        downloads: None,
        startup_rejections: Vec::new(),
        protection: ProtectionRoots {
            denied: vec![sb.long("Prot")],
            untouchable: vec![sb.long("Local"), sb.long("Roaming")],
            content_roots: vec![sb.long("Docs")],
            exempt: vec![],
        },
    }
}

fn fixture() -> Fixture {
    let sb = Sandbox::new();
    let roots = roots(&sb);
    sb.mkdir("FakeBin");
    let shell = Arc::new(Shell {
        bin: sb.long("FakeBin"),
        max: Mutex::new(Some(ROOMY)),
        used: Mutex::new(0),
        nuke: AtomicBool::new(false),
        swap: AtomicBool::new(false),
        hide: AtomicBool::new(false),
        ops: Mutex::new(Vec::new()),
    });
    let c = Cleaner::new(roots).with_shell(shell.clone());
    Fixture { sb, c, shell }
}

/// A file with these contents and old times, so that any later change to it shows.
fn file(sb: &Sandbox, rel: &str, contents: &[u8]) -> PathBuf {
    let p = sb.path(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, contents).unwrap();
    sb.set_age(&p, 240);
    sb.long(rel)
}

fn contents(tag: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 249) as u8 ^ tag).collect()
}

fn copy(p: &Path) -> DupCopy {
    let h = sys::open_for_query(p).unwrap();
    DupCopy {
        path: p.to_path_buf(),
        identity: sys::meta(&h).unwrap().identity,
    }
}

fn group(data: &[u8], keep: &[&Path], send: &[&Path]) -> DupGroup {
    DupGroup {
        size: data.len() as u64,
        hash: *blake3::hash(data).as_bytes(),
        keep: keep.iter().map(|p| copy(p)).collect(),
        send: send.iter().map(|p| copy(p)).collect(),
    }
}

/// One group `Docs/<name>/{keep,send}.bin`.
fn pair(sb: &Sandbox, name: &str, tag: u8) -> (PathBuf, PathBuf, DupGroup) {
    let data = contents(tag, 3000);
    let keep = file(sb, &format!("Docs/{name}/keep.bin"), &data);
    let send = file(sb, &format!("Docs/{name}/send.bin"), &data);
    let g = group(&data, &[&keep], &[&send]);
    (keep, send, g)
}

fn no_cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

fn approve(f: &Fixture, groups: &[DupGroup]) -> DupPlan {
    f.c.approve_duplicates(groups, &Basket::new(), &no_cancel())
}

fn options(sb: &Sandbox) -> ExecOptions {
    ExecOptions {
        log: Some(Arc::new(
            LogWriter::create(&sb.path("logs"), false).unwrap(),
        )),
        ..ExecOptions::default()
    }
}

fn run(f: &Fixture, plan: &DupPlan) -> DupReport {
    f.c.execute_duplicates(plan, &Basket::new(), &options(&f.sb), &Progress::new())
        .unwrap()
}

/// Status of the copy whose path ends in `rel`.
fn status(rep: &DupReport, rel: &str) -> DupStatus {
    let end = rel.replace('/', "\\");
    rep.copies
        .iter()
        .find(|c| c.path.to_string_lossy().ends_with(&end))
        .unwrap_or_else(|| panic!("no copy {rel}: {:?}", rep.copies))
        .status
}

fn not_sent(r: DupReason) -> DupStatus {
    DupStatus::NotSent(r)
}

/// Changes the attributes and puts them back: size and last write time stay, the change time moves.
fn touch_metadata(p: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    let before = fs::metadata(p).unwrap();
    for attrs in [0x2u32, 0x20] {
        // SAFETY: `wide` is a NUL-terminated path that outlives the call.
        assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attrs) }, 0);
    }
    let after = fs::metadata(p).unwrap();
    assert_eq!(
        (before.len(), before.modified().unwrap()),
        (after.len(), after.modified().unwrap())
    );
}

fn set_attributes(p: &Path, attrs: u32) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated path that outlives the call.
    assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attrs) }, 0);
}

fn can_write(p: &Path) -> bool {
    fs::OpenOptions::new().write(true).open(p).is_ok()
}

#[test]
fn sends_the_other_copies_and_keeps_one() {
    let f = fixture();
    let data = contents(1, 700_000);
    let keep = file(&f.sb, "Docs/keep.bin", &data);
    let one = file(&f.sb, "Docs/a/one.bin", &data);
    let two = file(&f.sb, "Docs/b/two.bin", &data);
    let plan = approve(&f, &[group(&data, &[&keep], &[&one, &two])]);
    assert!(plan.rejected().is_empty(), "{:?}", plan.rejected());
    assert_eq!(
        (plan.groups(), plan.copies(), plan.unfit().len()),
        (1, 2, 0)
    );
    assert_eq!(plan.bytes_to_read(), 3 * data.len() as u64);
    assert!(plan.bytes() >= 2 * data.len() as u64);
    assert_eq!(plan.cloud_synced(), 0);

    let opts = options(&f.sb);
    let progress = Progress::new();
    let rep =
        f.c.execute_duplicates(&plan, &Basket::new(), &opts, &progress)
            .unwrap();
    assert_eq!(status(&rep, "a/one.bin"), DupStatus::Recycled);
    assert_eq!(status(&rep, "b/two.bin"), DupStatus::Recycled);
    assert!(keep.exists() && !one.exists() && !two.exists());
    assert_eq!(fs::read(&keep).unwrap(), data);
    assert_eq!((rep.recycled, rep.not_sent), (2, 0));
    assert!(rep.recycled_bytes >= 2 * data.len() as u64);
    for c in &rep.copies {
        assert_eq!(c.kept.as_deref(), Some(keep.as_path()));
        assert_eq!(c.removed.len(), 1);
        assert_eq!(c.removed[0].path, c.path);
        assert!(c.removed[0].removed && !c.removed[0].is_dir);
        assert_eq!(c.removed[0].logical, data.len() as u64);
    }
    assert_eq!(
        progress.bytes_hashed.load(Ordering::Relaxed),
        3 * data.len() as u64
    );
    assert_eq!(
        progress.bytes_to_hash.load(Ordering::Relaxed),
        3 * data.len() as u64
    );
    assert_eq!(progress.items_done.load(Ordering::Relaxed), 2);
    assert_eq!(progress.items_total.load(Ordering::Relaxed), 2);
    assert_eq!(progress.phase(), Phase::Done);

    let text = fs::read_to_string(opts.log.unwrap().path()).unwrap();
    let hex: String = blake3::hash(&data).to_hex().to_string();
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("no {needle} in {text}"))
    };
    assert!(at("duplicate-kept") < at("recycle-begin"));
    assert!(at("recycle-begin") < at("\"summary\""));
    assert!(
        text.contains(&format!("blake3={hex} bytes=700000")),
        "{text}"
    );
    assert!(text.contains("-> Recycled (hresult"), "{text}");
}

#[test]
fn a_dry_run_touches_nothing() {
    let f = fixture();
    let (keep, send, g) = pair(&f.sb, "a", 1);
    let plan = approve(&f, &[g]);
    let opts = ExecOptions {
        dry_run: true,
        ..ExecOptions::default()
    };
    let progress = Progress::new();
    let rep =
        f.c.execute_duplicates(&plan, &Basket::new(), &opts, &progress)
            .unwrap();
    assert!(rep.dry_run);
    assert_eq!(status(&rep, "a/send.bin"), DupStatus::WouldRecycle);
    assert_eq!(rep.copies[0].kept.as_deref(), Some(keep.as_path()));
    assert!(rep.copies[0].removed.is_empty());
    assert!(keep.exists() && send.exists());
    assert_eq!(f.shell.ops(), 0);
    assert_eq!(progress.bytes_hashed.load(Ordering::Relaxed), 6000);
    assert!(rep.freed_now.is_none() && rep.bin_total_after.is_none());
}

struct Elevated;
impl Elevation for Elevated {
    fn is_elevated(&self) -> bool {
        true
    }
}

#[test]
fn elevated_or_without_a_log_nothing_runs() {
    let mut f = fixture();
    let (keep, send, g) = pair(&f.sb, "a", 1);
    let plan = approve(&f, &[g]);
    let r = f.c.execute_duplicates(
        &plan,
        &Basket::new(),
        &ExecOptions::default(),
        &Progress::new(),
    );
    assert!(matches!(r, Err(ExecError::LogRequired)), "{r:?}");
    f.c = f.c.with_elevation(Arc::new(Elevated));
    let r =
        f.c.execute_duplicates(&plan, &Basket::new(), &options(&f.sb), &Progress::new());
    assert!(matches!(r, Err(ExecError::Elevated)), "{r:?}");
    assert!(keep.exists() && send.exists());
    assert_eq!(f.shell.ops(), 0);
}

#[test]
fn approval_leaves_out_what_must_not_be_sent() {
    let f = fixture();
    let sb = &f.sb;
    let mut groups = Vec::new();
    // No kept copy.
    let (_, _, mut g) = pair(sb, "nokeep", 1);
    g.keep.clear();
    groups.push(g);
    // The kept copy and the copy to send are the same file under two names.
    let (keep, _, mut g) = pair(sb, "link-to-kept", 2);
    sb.hard_link("Docs/link-to-kept/keep.bin", "Docs/link-to-kept/name.bin");
    g.send = vec![copy(&sb.long("Docs/link-to-kept/name.bin"))];
    assert_eq!(g.send[0].identity, copy(&keep).identity);
    groups.push(g);
    // The same copy twice.
    let (_, send, mut g) = pair(sb, "twice", 3);
    g.send.push(copy(&send));
    groups.push(g);
    // The same file in two groups.
    let (_, shared, g) = pair(sb, "across-a", 4);
    groups.push(g);
    let (_, _, mut g) = pair(sb, "across-b", 4);
    g.send.push(copy(&shared));
    groups.push(g);
    // One group with a copy for each reason.
    let data = contents(5, 3000);
    let keep = file(sb, "Docs/many/keep.bin", &data);
    let linked = file(sb, "Docs/many/linked.bin", &data);
    sb.hard_link("Docs/many/linked.bin", "Docs/many/other-name.bin");
    let stream = file(sb, "Docs/many/stream.bin", &data);
    fs::write(format!("{}:extra", stream.display()), b"x").unwrap();
    let marked = file(sb, "Docs/many/marked.bin", &data);
    fs::write(
        format!("{}:Zone.Identifier", marked.display()),
        b"[ZoneTransfer]",
    )
    .unwrap();
    let offline = file(sb, "Docs/many/offline.bin", &data);
    set_attributes(&offline, 0x1000);
    let folder = sb.mkdir("Docs/many/folder.bin");
    let protected = file(sb, "Prot/protected.bin", &data);
    let resized = file(sb, "Docs/many/resized.bin", &data[..2000]);
    let replaced = file(sb, "Docs/many/replaced.bin", &data);
    let mut wrong = copy(&replaced);
    wrong.identity = copy(&keep).identity;
    wrong.identity.file_id ^= 0x5555_0000;
    let mut g = group(
        &data,
        &[&keep],
        &[
            &linked, &stream, &marked, &offline, &folder, &protected, &resized,
        ],
    );
    g.send.push(wrong);
    g.send.push(DupCopy {
        path: PathBuf::from(r"\\<server>\share\remote.bin"),
        identity: FileIdentity {
            volume_serial: copy(&keep).identity.volume_serial,
            file_id: 2,
        },
    });
    let reparse = sb.path("Docs/many/reparse.bin");
    assert!(make_reparse_file(&reparse, 3000), "needs NTFS");
    g.send.push(copy(&sb.long("Docs/many/reparse.bin")));
    groups.push(g);
    // The only kept copy is gone, or is in the Recycle Bin.
    let (keep, _, g) = pair(sb, "gone", 6);
    fs::remove_file(keep).unwrap();
    groups.push(g);
    let (_, _, mut g) = pair(sb, "binned", 7);
    g.keep = vec![copy(&file(sb, "FakeBin/kept.bin", &contents(7, 3000)))];
    groups.push(g);

    let plan = approve(&f, &groups);
    let why = |rel: &str| {
        let end = rel.replace('/', "\\");
        plan.rejected()
            .iter()
            .filter(|r| r.path.to_string_lossy().ends_with(&end))
            .map(|r| (r.reason, r.kept_problem))
            .next()
            .unwrap_or_else(|| panic!("{rel} was not rejected: {:?}", plan.rejected()))
    };
    use DupReason::*;
    for (rel, reason) in [
        ("nokeep/send.bin", NoKeptCopy),
        ("link-to-kept/name.bin", RepeatedIdentity),
        ("twice/send.bin", RepeatedIdentity),
        ("across-a/send.bin", RepeatedIdentity),
        ("across-b/send.bin", RepeatedIdentity),
        ("many/linked.bin", HardLinked),
        ("many/stream.bin", NamedStream),
        ("many/offline.bin", CloudOnly),
        ("many/folder.bin", Directory),
        ("Prot/protected.bin", Protected),
        ("many/resized.bin", Changed),
        ("many/replaced.bin", Changed),
        ("share/remote.bin", NotLocal),
    ] {
        assert_eq!(why(rel), (reason, None), "{rel}");
    }
    assert_eq!(why("many/reparse.bin"), (Reparse, None));
    assert_eq!(why("gone/send.bin"), (KeptUnavailable, Some(Missing)));
    assert_eq!(
        why("binned/send.bin"),
        (KeptUnavailable, Some(InRecycleBin))
    );
    // The download mark is not a reason.
    assert_eq!(plan.copies(), 1);
    let rep = run(&f, &plan);
    assert_eq!(status(&rep, "many/marked.bin"), DupStatus::Recycled);
    assert_eq!(rep.recycled, 1);
    assert_eq!(rep.copies.len(), plan.rejected().len() + 1);
    let text = fs::read_to_string(rep.log_path.unwrap()).unwrap();
    assert!(text.contains("Duplicate: NamedStream"), "{text}");
}

#[test]
fn a_file_without_identity_is_refused() {
    let f = fixture();
    let p = file(&f.sb, "Docs/a.bin", b"abc");
    let h = sys::open_for_query(&p).unwrap();
    let mut m = sys::meta(&h).unwrap();
    for id in [0, u128::MAX] {
        m.identity.file_id = id;
        assert_eq!(local_file(&m), Err(DupReason::NoIdentity));
    }
    for code in [1, 50, 87] {
        assert_eq!(identity_reason(code), DupReason::NoIdentity);
    }
}

#[test]
fn a_kept_copy_in_the_basket_rejects_its_group() {
    let f = fixture();
    let (keep, send, g) = pair(&f.sb, "a", 1);
    let dir = f.sb.long("Docs/a");
    let mut baskets = Vec::new();
    let mut b = Basket::new();
    b.add_path(keep.clone(), f.c.protection());
    baskets.push(("the file", b));
    let mut b = Basket::new();
    b.add_path(dir.clone(), f.c.protection());
    baskets.push(("its folder", b));
    let mut b = Basket::new();
    let added = b.add_contents_of(f.sb.long("Docs"), f.c.protection());
    assert!(matches!(added, AddOutcome::Added { .. }), "{added:?}");
    baskets.push(("the contents of its folder", b));
    for (what, b) in &baskets {
        let plan =
            f.c.approve_duplicates(std::slice::from_ref(&g), b, &no_cancel());
        assert!(plan.is_empty(), "{what}");
        assert_eq!(plan.rejected()[0].reason, DupReason::KeptInBasket, "{what}");
    }
    // A category covers its folder, even for files too recent for its rule.
    let data = contents(2, 100);
    let temp_keep = f.sb.write("Temp/kept.bin", 100);
    fs::write(&temp_keep, &data).unwrap();
    let other = file(&f.sb, "Docs/other.bin", &data);
    let g2 = group(&data, &[&f.sb.long("Temp/kept.bin")], &[&other]);
    let mut b = Basket::new();
    b.set_category(CategoryId::UserTemp, true);
    let plan = f.c.approve_duplicates(&[g2], &b, &no_cancel());
    assert_eq!(plan.rejected()[0].reason, DupReason::KeptInBasket);
    // A copy to send that is in the basket is no problem for the group.
    let mut b = Basket::new();
    b.add_path(send, f.c.protection());
    let plan = f.c.approve_duplicates(&[g], &b, &no_cancel());
    assert_eq!(plan.copies(), 1);
}

#[test]
fn what_does_not_fit_stays_whatever_the_options_say() {
    let f = fixture();
    let (keep, send, g) = pair(&f.sb, "a", 1);
    *f.shell.max.lock().unwrap() = Some(1000);
    let plan = approve(&f, std::slice::from_ref(&g));
    assert!(plan.is_empty());
    assert_eq!(plan.unfit(), [(send.as_path(), UnfitReason::TooBig)]);
    let opts = ExecOptions {
        allow_unfit_permanent: true,
        allow_local_mail_permanent: true,
        ..options(&f.sb)
    };
    let progress = Progress::new();
    let rep =
        f.c.execute_duplicates(&plan, &Basket::new(), &opts, &progress)
            .unwrap();
    assert_eq!(
        status(&rep, "a/send.bin"),
        not_sent(DupReason::DoesNotFit(UnfitReason::TooBig))
    );
    assert!(keep.exists() && send.exists());
    assert_eq!(f.shell.ops(), 0);
    assert_eq!(progress.bytes_hashed.load(Ordering::Relaxed), 0);
    // A plan made when it fitted is not executed once it no longer does, and the other way round.
    *f.shell.max.lock().unwrap() = Some(ROOMY);
    let r =
        f.c.execute_duplicates(&plan, &Basket::new(), &opts, &Progress::new());
    assert!(
        matches!(&r, Err(ExecError::NeedsReconfirm(v)) if v.len() == 1),
        "{r:?}"
    );
    assert!(send.exists());
}

#[test]
fn a_bin_that_has_filled_up_since_leaves_the_copy() {
    let f = fixture();
    let (keep, send, g) = pair(&f.sb, "a", 1);
    let plan = approve(&f, &[g]);
    *f.shell.used.lock().unwrap() = ROOMY;
    let rep = run(&f, &plan);
    assert_eq!(status(&rep, "a/send.bin"), not_sent(DupReason::NoRoom));
    assert!(keep.exists() && send.exists());
    assert_eq!(f.shell.ops(), 0);
}

#[test]
fn a_permanent_deletion_by_the_shell_stops_everything() {
    let f = fixture();
    let pairs: Vec<_> = (0..=GROUP_BATCH)
        .map(|i| pair(&f.sb, &format!("g{i}"), i as u8))
        .collect();
    let groups: Vec<DupGroup> = pairs.iter().map(|p| p.2.clone()).collect();
    let plan = approve(&f, &groups);
    f.shell.nuke.store(true, Ordering::SeqCst);
    let rep = run(&f, &plan);
    assert_eq!(status(&rep, "g0/send.bin"), DupStatus::DeletedUnexpectedly);
    assert_eq!(status(&rep, "g1/send.bin"), not_sent(DupReason::Stopped));
    let last = format!("g{GROUP_BATCH}/send.bin");
    assert_eq!(status(&rep, &last), not_sent(DupReason::Stopped));
    assert!(rep.recycle_stopped);
    assert_eq!(rep.stop_reason, Some(StopReason::DeletedUnexpectedly));
    assert_eq!(f.shell.ops(), 1);
    assert!(pairs.iter().all(|p| p.0.exists()));
    assert!(pairs.iter().skip(1).all(|p| p.1.exists()));
    assert!(rep.deleted_bytes >= 3000);
    let text = fs::read_to_string(rep.log_path.unwrap()).unwrap();
    let said = format!("definitivo {} B;", rep.deleted_bytes);
    assert!(text.contains(&said), "{text}");
    assert!(text.contains("borrados por la shell 1;"), "{text}");
}

#[test]
fn a_kept_copy_that_no_longer_holds_leaves_its_group_alone() {
    let mut f = fixture();
    let names = ["rewritten", "gone", "replaced", "writer", "moved"];
    let pairs: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, n)| pair(&f.sb, n, i as u8))
        .collect();
    let (ok_keep, ok_send, ok) = pair(&f.sb, "fine", 9);
    let mut groups: Vec<DupGroup> = pairs.iter().map(|p| p.2.clone()).collect();
    groups.push(ok);
    let plan = approve(&f, &groups);
    assert!(plan.rejected().is_empty(), "{:?}", plan.rejected());
    // Same size, other bytes, same file.
    fs::write(&pairs[0].0, contents(100, 3000)).unwrap();
    fs::remove_file(&pairs[1].0).unwrap();
    // Another file with the same contents at the same path.
    fs::rename(&pairs[2].0, f.sb.path("Docs/replaced/old.bin")).unwrap();
    fs::write(&pairs[2].0, contents(2, 3000)).unwrap();
    let writer = fs::OpenOptions::new()
        .write(true)
        .open(&pairs[3].0)
        .unwrap();
    // The folder becomes a junction to where the same file now is.
    fs::rename(f.sb.path("Docs/moved"), f.sb.path("Docs/moved-away")).unwrap();
    f.sb.junction("Docs/moved", "Docs/moved-away");

    let rep = run(&f, &plan);
    drop(writer);
    for (name, problem) in names.iter().zip([
        DupReason::DifferentContents,
        DupReason::Missing,
        DupReason::Changed,
        DupReason::InUse,
        DupReason::Changed,
    ]) {
        let c = rep
            .copies
            .iter()
            .find(|c| c.path.to_string_lossy().contains(&format!("\\{name}\\")))
            .unwrap();
        assert_eq!(c.status, not_sent(DupReason::KeptUnavailable), "{name}");
        assert_eq!(c.kept_problem, Some(problem), "{name}");
        assert!(c.kept.is_none());
    }
    assert!(pairs.iter().take(4).all(|p| p.1.exists()));
    assert!(f.sb.path("Docs/moved-away/send.bin").exists());
    assert_eq!(status(&rep, "fine/send.bin"), DupStatus::Recycled);
    assert!(ok_keep.exists() && !ok_send.exists());
    let text = fs::read_to_string(rep.log_path.unwrap()).unwrap();
    assert!(
        text.contains("-> KeptUnavailable (DifferentContents)"),
        "{text}"
    );
}

#[test]
fn the_next_kept_copy_protects_the_group_when_the_first_fails() {
    let f = fixture();
    let data = contents(1, 3000);
    let first = file(&f.sb, "Docs/first.bin", &data);
    let second = file(&f.sb, "Docs/second.bin", &data);
    let send = file(&f.sb, "Docs/send.bin", &data);
    let plan = approve(&f, &[group(&data, &[&first, &second], &[&send])]);
    fs::write(&first, contents(2, 3000)).unwrap();
    let progress = Progress::new();
    let rep =
        f.c.execute_duplicates(&plan, &Basket::new(), &options(&f.sb), &progress)
            .unwrap();
    assert_eq!(status(&rep, "send.bin"), DupStatus::Recycled);
    assert_eq!(rep.copies[0].kept.as_deref(), Some(second.as_path()));
    assert!(first.exists() && second.exists());
    assert_eq!(
        progress.bytes_hashed.load(Ordering::Relaxed),
        progress.bytes_to_hash.load(Ordering::Relaxed)
    );
}

#[test]
fn a_copy_that_changed_after_approval_is_not_sent() {
    let f = fixture();
    let names = [
        "contents",
        "grown",
        "gone",
        "replaced",
        "kept-link",
        "linked",
        "stream",
        "offline",
        "open",
        "writer",
    ];
    let pairs: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, n)| pair(&f.sb, n, i as u8))
        .collect();
    let groups: Vec<DupGroup> = pairs.iter().map(|p| p.2.clone()).collect();
    let plan = approve(&f, &groups);
    assert_eq!(plan.copies(), names.len());
    let send = |i: usize| pairs[i].1.clone();
    fs::write(send(0), contents(100, 3000)).unwrap();
    fs::write(send(1), contents(1, 3001)).unwrap();
    fs::remove_file(send(2)).unwrap();
    fs::rename(send(3), f.sb.path("Docs/replaced/old.bin")).unwrap();
    fs::write(send(3), contents(3, 3000)).unwrap();
    fs::remove_file(send(4)).unwrap();
    f.sb.hard_link("Docs/kept-link/keep.bin", "Docs/kept-link/send.bin");
    f.sb.hard_link("Docs/linked/send.bin", "Docs/linked/other.bin");
    fs::write(format!("{}:extra", send(6).display()), b"x").unwrap();
    set_attributes(&send(7), 0x1000);
    let open = fs::File::open(send(8)).unwrap();
    let writer = fs::OpenOptions::new().write(true).open(send(9)).unwrap();

    let progress = Progress::new();
    let rep =
        f.c.execute_duplicates(&plan, &Basket::new(), &options(&f.sb), &progress)
            .unwrap();
    drop((open, writer));
    use DupReason::*;
    for (name, reason) in names.iter().zip([
        DifferentContents,
        DifferentContents,
        Missing,
        Changed,
        RepeatedIdentity,
        HardLinked,
        NamedStream,
        CloudOnly,
        InUse,
        InUse,
    ]) {
        assert_eq!(
            status(&rep, &format!("{name}/send.bin")),
            not_sent(reason),
            "{name}"
        );
    }
    assert_eq!(f.shell.ops(), 0);
    assert!(pairs.iter().all(|p| p.0.exists()));
    assert!(
        (0..names.len())
            .filter(|&i| i != 2)
            .all(|i| send(i).exists())
    );
    assert_eq!(
        progress.bytes_hashed.load(Ordering::Relaxed),
        progress.bytes_to_hash.load(Ordering::Relaxed)
    );
}

#[test]
fn a_folder_swapped_for_a_junction_keeps_the_copy() {
    let mut f = fixture();
    let data = contents(1, 3000);
    let keep = file(&f.sb, "Docs/keep.bin", &data);
    let send = file(&f.sb, "Docs/sub/send.bin", &data);
    let plan = approve(&f, &[group(&data, &[&keep], &[&send])]);
    fs::rename(f.sb.path("Docs/sub"), f.sb.path("Docs/sub-away")).unwrap();
    f.sb.junction("Docs/sub", "Docs/sub-away");
    let rep = run(&f, &plan);
    assert_eq!(status(&rep, "sub/send.bin"), not_sent(DupReason::Protected));
    assert!(f.sb.path("Docs/sub-away/send.bin").exists());
    assert_eq!(f.shell.ops(), 0);
}

#[test]
fn the_kept_copy_stays_locked_until_the_last_copy_is_judged() {
    let f = fixture();
    let data = contents(1, 2000);
    let keep = file(&f.sb, "Docs/kept/keep.bin", &data);
    // More copies than one shell operation takes.
    let sends: Vec<PathBuf> = (0..35)
        .map(|i| file(&f.sb, &format!("Docs/send/{i:02}.bin"), &data))
        .collect();
    let refs: Vec<&Path> = sends.iter().map(PathBuf::as_path).collect();
    let plan = approve(&f, &[group(&data, &[&keep], &refs)]);
    let seen = Arc::new(AtomicUsize::new(0));
    let broken = Arc::new(AtomicUsize::new(0));
    let (k, s, b) = (keep.clone(), seen.clone(), broken.clone());
    let (folder, elsewhere) = (f.sb.long("Docs/kept"), f.sb.long("Docs").join("elsewhere"));
    let _hook = test_hooks::install_before_pre_delete(f.sb.long("Docs/send"), move |_| {
        s.fetch_add(1, Ordering::SeqCst);
        let ways = [
            can_write(&k),
            fs::rename(&k, k.with_extension("moved")).is_ok(),
            fs::remove_file(&k).is_ok(),
            fs::rename(&folder, &elsewhere).is_ok(),
        ];
        b.fetch_add(ways.iter().filter(|w| **w).count(), Ordering::SeqCst);
    });
    let rep = run(&f, &plan);
    assert_eq!(rep.recycled, 35, "{:?}", rep.copies);
    assert!(f.shell.ops() >= 2);
    assert_eq!(seen.load(Ordering::SeqCst), 35);
    assert_eq!(broken.load(Ordering::SeqCst), 0);
    assert_eq!(fs::read(&keep).unwrap(), data);
    assert!(can_write(&keep), "released at the end");
}

#[test]
fn groups_are_locked_in_batches() {
    let f = fixture();
    let n = GROUP_BATCH * 2 + 3;
    let pairs: Vec<_> = (0..n)
        .map(|i| pair(&f.sb, &format!("g{i:02}"), i as u8))
        .collect();
    let groups: Vec<DupGroup> = pairs.iter().map(|p| p.2.clone()).collect();
    let plan = approve(&f, &groups);
    let keeps: Vec<PathBuf> = pairs.iter().map(|p| p.0.clone()).collect();
    // As each copy is about to go: is its own kept copy locked, and is the first group's?
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let _hook = test_hooks::install_before_pre_delete(f.sb.long("Docs"), move |p| {
        let own = p.with_file_name("keep.bin");
        log.lock()
            .unwrap()
            .push((can_write(&own), can_write(&keeps[0])));
    });
    let rep = run(&f, &plan);
    assert_eq!(rep.recycled, n as u64, "{:?}", rep.copies);
    assert_eq!(f.shell.ops(), 3);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), n);
    assert!(seen.iter().all(|(own_open, _)| !own_open));
    assert!(seen.iter().take(GROUP_BATCH).all(|(_, first)| !first));
    assert!(seen.iter().skip(GROUP_BATCH).all(|(_, first)| *first));
}

#[test]
fn nobody_can_write_a_copy_once_it_is_hashed() {
    let f = fixture();
    let (_, send, g) = pair(&f.sb, "a", 1);
    let plan = approve(&f, &[g]);
    let wrote = Arc::new(AtomicUsize::new(0));
    let tried = Arc::new(AtomicUsize::new(0));
    let (w, t) = (wrote.clone(), tried.clone());
    let _hook = test_hooks::install_before_shell(send.clone(), move |p| {
        t.fetch_add(1, Ordering::SeqCst);
        if can_write(p) {
            w.fetch_add(1, Ordering::SeqCst);
        }
    });
    let rep = run(&f, &plan);
    assert_eq!(tried.load(Ordering::SeqCst), 1);
    assert_eq!(wrote.load(Ordering::SeqCst), 0);
    assert_eq!(status(&rep, "a/send.bin"), DupStatus::Recycled);
}

/// Size and last write time stay as they were; only the change time tells.
#[test]
fn a_copy_touched_after_hashing_is_not_sent() {
    let data = contents(1, 3000);
    // 0: before its fresh measurement (while the next copy is prepared). 1: just before the shell call. 2: inside the
    // shell operation, just before `PreDeleteItem` checks it.
    for stage in 0..3 {
        let f = fixture();
        let keep = file(&f.sb, "Docs/keep.bin", &data);
        let one = file(&f.sb, "Docs/one.bin", &data);
        let two = file(&f.sb, "Docs/two.bin", &data);
        let plan = approve(&f, &[group(&data, &[&keep], &[&one, &two])]);
        let victim = one.clone();
        let _hook = match stage {
            0 => test_hooks::install(two.clone(), move |_| touch_metadata(&victim)),
            1 => test_hooks::install_before_shell(one.clone(), touch_metadata),
            _ => test_hooks::install_before_pre_delete(one.clone(), touch_metadata),
        };
        let rep = run(&f, &plan);
        assert_eq!(
            status(&rep, "one.bin"),
            not_sent(DupReason::Changed),
            "stage {stage}"
        );
        assert!(one.exists(), "stage {stage}");
        if stage == 2 {
            // A veto in the shell stops the rest, as for the basket.
            assert_eq!(status(&rep, "two.bin"), not_sent(DupReason::Stopped));
            assert_eq!(rep.stop_reason, Some(StopReason::Changed));
            assert!(two.exists());
        } else {
            assert_eq!(
                status(&rep, "two.bin"),
                DupStatus::Recycled,
                "stage {stage}"
            );
        }
        assert!(keep.exists());
    }
}

#[test]
fn cancelling_stops_before_the_next_copy_goes() {
    // While a group is being hashed: nothing of it goes.
    let f = fixture();
    let data = contents(1, 3000);
    let keep = file(&f.sb, "Docs/keep.bin", &data);
    let one = file(&f.sb, "Docs/one.bin", &data);
    let two = file(&f.sb, "Docs/two.bin", &data);
    let plan = approve(&f, &[group(&data, &[&keep], &[&one, &two])]);
    let progress = Progress::new();
    let p = progress.clone();
    let hook = test_hooks::install(two.clone(), move |_| p.cancel());
    let rep =
        f.c.execute_duplicates(&plan, &Basket::new(), &options(&f.sb), &progress)
            .unwrap();
    drop(hook);
    assert!(rep.cancelled);
    for name in ["one.bin", "two.bin"] {
        assert_eq!(status(&rep, name), not_sent(DupReason::Cancelled));
    }
    assert!(one.exists() && two.exists() && keep.exists());
    assert_eq!(f.shell.ops(), 0);

    // While a batch is in the shell: that operation ends, the next batch does not start.
    let f = fixture();
    let pairs: Vec<_> = (0..=GROUP_BATCH)
        .map(|i| pair(&f.sb, &format!("g{i}"), i as u8))
        .collect();
    let groups: Vec<DupGroup> = pairs.iter().map(|p| p.2.clone()).collect();
    let plan = approve(&f, &groups);
    let progress = Progress::new();
    let p = progress.clone();
    let _hook = test_hooks::install_before_pre_delete(f.sb.long("Docs"), move |_| p.cancel());
    let rep =
        f.c.execute_duplicates(&plan, &Basket::new(), &options(&f.sb), &progress)
            .unwrap();
    assert_eq!(rep.recycled, GROUP_BATCH as u64);
    assert_eq!(rep.not_sent, 1);
    assert!(pairs[GROUP_BATCH].1.exists());
}

/// With the real shell: the guard handles (no write sharing) must let it move two copies in one operation, leave the kept
/// copy alone, and each move must be verified.
#[test]
fn the_real_shell_moves_guarded_copies_to_the_recycle_bin() {
    let _lock = bin_lock();
    if !bin_usable() {
        return;
    }
    let before = ids();
    {
        let sb = Sandbox::new();
        let uuid = sb.uuid();
        let _guard = BinGuard { uuid: uuid.clone() };
        let owner = uuid.clone();
        let c = Cleaner::new(roots(&sb)).with_bin_filter(Arc::new(move |i| is_mine(i, &owner)));
        let data = contents(1, 3000);
        let keep = file(&sb, "Docs/keep.bin", &data);
        let one = file(&sb, "Docs/one.bin", &data);
        let two = file(&sb, "Docs/two.bin", &data);
        let g = group(&data, &[&keep], &[&one, &two]);
        let plan = c.approve_duplicates(std::slice::from_ref(&g), &Basket::new(), &no_cancel());
        assert_eq!(plan.copies(), 2, "{plan:?}");
        let rep = c
            .execute_duplicates(&plan, &Basket::new(), &options(&sb), &Progress::new())
            .unwrap();
        for name in ["one.bin", "two.bin"] {
            assert_eq!(status(&rep, name), DupStatus::Recycled, "{rep:?}");
        }
        assert!(!one.exists() && !two.exists());
        assert_eq!(fs::read(&keep).unwrap(), data);
        assert_eq!(copy(&keep), g.keep[0]);
        // One operation took both.
        let text = fs::read_to_string(rep.log_path.unwrap()).unwrap();
        let intents: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("recycle-begin"))
            .collect();
        assert_eq!(intents.len(), 1, "{text}");
        assert!(intents[0].contains("one.bin") && intents[0].contains("two.bin"));
        // Both are in the Bin as themselves; nothing else of this test is.
        let mine: Vec<_> = recycle::list_bin()
            .unwrap()
            .into_iter()
            .filter(|i| is_mine(i, &uuid))
            .collect();
        assert_eq!(mine.len(), 2);
        for sent in &g.send {
            assert!(mine.iter().any(|i| i.data_id == Some(sent.identity)));
        }
    }
    assert_eq!(
        ids(),
        before,
        "only this test's items were added, and purged"
    );
}

#[test]
fn a_kept_copy_named_another_way_in_the_basket_rejects_its_group() {
    let mut f = fixture();
    let data = contents(1, 3000);
    let keep = file(&f.sb, "Docs/real folder name/kept copy.bin", &data);
    let send = file(&f.sb, "Docs/send.bin", &data);
    f.sb.junction("Docs/alias", "Docs/real folder name");
    let alias = f.sb.long("Docs/alias").join("kept copy.bin");
    let g = group(&data, &[&keep], &[&send]);
    let rejected = |g: &DupGroup, named: &Path| {
        let mut b = Basket::new();
        let added = b.add_path(named.to_path_buf(), f.c.protection());
        assert!(matches!(added, AddOutcome::Added { .. }), "{added:?}");
        let plan =
            f.c.approve_duplicates(std::slice::from_ref(g), &b, &no_cancel());
        assert!(plan.is_empty(), "{}", named.display());
        assert_eq!(plan.rejected()[0].reason, DupReason::KeptInBasket);
    };
    // The basket names the file through a link above it.
    rejected(&g, &alias);
    // The request does: only the comparison of the final path can see it.
    let through = group(&data, &[&alias], &[&send]);
    rejected(&through, &keep);
    // The basket has the short (8.3) name, where the volume gives one.
    let short = short_name(&keep);
    if short != keep {
        rejected(&g, &short);
    }
}

fn short_name(p: &Path) -> PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut out = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated; `out` is writable for the length given.
    let n = unsafe { GetShortPathNameW(wide.as_ptr(), out.as_mut_ptr(), 1024) };
    assert!(n > 0 && n < 1024);
    PathBuf::from(std::ffi::OsString::from_wide(&out[..n as usize]))
}

#[test]
fn the_basket_is_checked_again_before_each_group_is_locked() {
    let f = fixture();
    let (keep, send, g) = pair(&f.sb, "added-later", 1);
    let (_, other_send, other) = pair(&f.sb, "other", 2);
    let plan = approve(&f, &[g, other]);
    assert_eq!(plan.copies(), 2);
    let mut basket = Basket::new();
    basket.add_path(keep.clone(), f.c.protection());
    let progress = Progress::new();
    let rep =
        f.c.execute_duplicates(&plan, &basket, &options(&f.sb), &progress)
            .unwrap();
    assert_eq!(
        status(&rep, "added-later/send.bin"),
        not_sent(DupReason::KeptInBasket)
    );
    assert_eq!(status(&rep, "other/send.bin"), DupStatus::Recycled);
    assert!(keep.exists() && send.exists() && !other_send.exists());
    assert_eq!(progress.bytes_hashed.load(Ordering::Relaxed), 6000);
    assert_eq!(progress.bytes_to_hash.load(Ordering::Relaxed), 6000);
}

/// There is one volume to test on, so "another volume" is claimed by the request.
#[test]
fn a_kept_copy_only_protects_copies_on_its_own_volume() {
    let f = fixture();
    let data = contents(1, 3000);
    let keep = file(&f.sb, "Docs/keep.bin", &data);
    let near = file(&f.sb, "Docs/near.bin", &data);
    let far = file(&f.sb, "Docs/far.bin", &data);
    let mut g = group(&data, &[&keep], &[&near, &far]);
    g.send[1].identity.volume_serial ^= 1;
    let plan = approve(&f, std::slice::from_ref(&g));
    assert_eq!((plan.copies(), plan.groups()), (1, 1));
    assert_eq!(plan.rejected()[0].reason, DupReason::OtherVolume);
    assert_eq!(plan.rejected()[0].path, far);
    // A kept copy on that volume that cannot be used says why.
    let mut gone = g.keep[0].clone();
    gone.identity.volume_serial ^= 1;
    gone.identity.file_id ^= 0x5555_0000;
    g.keep.push(gone);
    let plan = approve(&f, &[g]);
    assert_eq!(plan.copies(), 1);
    assert_eq!(plan.rejected()[0].reason, DupReason::KeptUnavailable);
    assert_eq!(plan.rejected()[0].kept_problem, Some(DupReason::Changed));
}

#[test]
fn a_log_that_fails_stops_the_run() {
    let f = fixture();
    let pairs: Vec<_> = (0..=GROUP_BATCH)
        .map(|i| pair(&f.sb, &format!("g{i}"), i as u8))
        .collect();
    let groups: Vec<DupGroup> = pairs.iter().map(|p| p.2.clone()).collect();
    let plan = approve(&f, &groups);
    // Room for the first line only: the note about the first kept copy fails.
    let log = LogWriter::create_failing_after(&f.sb.path("logs"), false, 120).unwrap();
    let opts = ExecOptions {
        log: Some(Arc::new(log)),
        ..ExecOptions::default()
    };
    let progress = Progress::new();
    let rep =
        f.c.execute_duplicates(&plan, &Basket::new(), &opts, &progress)
            .unwrap();
    assert!(rep.log_failed && !rep.cancelled);
    assert!(progress.is_cancelled());
    assert_eq!(rep.not_sent, pairs.len() as u64);
    assert_eq!(f.shell.ops(), 0);
    // Nothing more was read after the failure: one kept copy.
    assert_eq!(progress.bytes_hashed.load(Ordering::Relaxed), 3000);
    assert!(pairs.iter().all(|p| p.0.exists() && p.1.exists()));
}

#[test]
fn a_change_after_the_intent_line_is_still_seen() {
    let f = fixture();
    let data = contents(1, 3000);
    let keep = file(&f.sb, "Docs/keep.bin", &data);
    let one = file(&f.sb, "Docs/one.bin", &data);
    let two = file(&f.sb, "Docs/two.bin", &data);
    let plan = approve(&f, &[group(&data, &[&keep], &[&one, &two])]);
    let _hook = test_hooks::install_after_intent(one.clone(), touch_metadata);
    let rep = run(&f, &plan);
    assert_eq!(status(&rep, "one.bin"), not_sent(DupReason::Changed));
    assert_eq!(status(&rep, "two.bin"), DupStatus::Recycled);
    assert!(one.exists() && !two.exists());
    assert_eq!(*f.shell.ops.lock().unwrap(), [vec![two]]);
    let text = fs::read_to_string(rep.log_path.unwrap()).unwrap();
    let intent = text.lines().find(|l| l.contains("recycle-begin")).unwrap();
    assert!(intent.contains("one.bin"), "{intent}");
}

#[test]
fn a_copy_that_stops_fitting_while_it_is_read_stays() {
    for dry_run in [false, true] {
        let f = fixture();
        let (keep, send, g) = pair(&f.sb, "a", 1);
        let plan = approve(&f, &[g]);
        let shell = f.shell.clone();
        let _hook = test_hooks::install_after_verified(send.clone(), move |_| {
            *shell.max.lock().unwrap() = Some(1000);
        });
        let opts = ExecOptions {
            dry_run,
            allow_unfit_permanent: true,
            ..options(&f.sb)
        };
        let rep =
            f.c.execute_duplicates(&plan, &Basket::new(), &opts, &Progress::new())
                .unwrap();
        assert_eq!(
            status(&rep, "a/send.bin"),
            not_sent(DupReason::DoesNotFit(UnfitReason::TooBig)),
            "dry run {dry_run}"
        );
        assert!(keep.exists() && send.exists());
        assert_eq!(f.shell.ops(), 0);
    }
    // Noticed before anything is read, the request has to be approved again.
    let f = fixture();
    let (_, send, g) = pair(&f.sb, "a", 1);
    let plan = approve(&f, &[g]);
    *f.shell.max.lock().unwrap() = Some(1000);
    let r =
        f.c.execute_duplicates(&plan, &Basket::new(), &options(&f.sb), &Progress::new());
    assert!(
        matches!(&r, Err(ExecError::NeedsReconfirm(v)) if v.len() == 1),
        "{r:?}"
    );
    assert!(send.exists());
}

#[test]
fn a_shell_that_moves_something_else_or_hides_where_is_reported() {
    let f = fixture();
    let (keep, send, g) = pair(&f.sb, "a", 1);
    let plan = approve(&f, &[g]);
    f.shell.swap.store(true, Ordering::SeqCst);
    let rep = run(&f, &plan);
    assert_eq!(status(&rep, "a/send.bin"), DupStatus::RecycledOther);
    assert_eq!((rep.recycled, rep.recycled_other), (0, 1));
    assert!(rep.copies[0].removed.is_empty());
    assert!(keep.exists() && send.with_extension("taken").exists());
    let text = fs::read_to_string(rep.log_path.unwrap()).unwrap();
    assert!(text.contains("otro objeto en la papelera 1;"), "{text}");

    let f = fixture();
    let pairs: Vec<_> = (0..=GROUP_BATCH)
        .map(|i| pair(&f.sb, &format!("g{i}"), i as u8))
        .collect();
    let groups: Vec<DupGroup> = pairs.iter().map(|p| p.2.clone()).collect();
    let plan = approve(&f, &groups);
    f.shell.hide.store(true, Ordering::SeqCst);
    let rep = run(&f, &plan);
    assert_eq!(status(&rep, "g0/send.bin"), DupStatus::Unverified);
    assert_eq!(status(&rep, "g1/send.bin"), not_sent(DupReason::Stopped));
    let last = format!("g{GROUP_BATCH}/send.bin");
    assert_eq!(status(&rep, &last), not_sent(DupReason::Stopped));
    assert_eq!(rep.stop_reason, Some(StopReason::Unverified));
    assert_eq!(f.shell.ops(), 1);
    let text = fs::read_to_string(rep.log_path.unwrap()).unwrap();
    assert!(text.contains("sin verificar 1"), "{text}");
}

#[test]
fn contents_are_read_while_nobody_can_write_the_file() {
    let f = fixture();
    let (keep, send, g) = pair(&f.sb, "a", 1);
    let plan = approve(&f, &[g]);
    let tries = Arc::new(Mutex::new(Vec::new()));
    let _hooks: Vec<_> = [keep, send]
        .into_iter()
        .map(|p| {
            let tries = tries.clone();
            test_hooks::install_while_hashing(p, move |p| {
                tries.lock().unwrap().push(can_write(p));
            })
        })
        .collect();
    let rep = run(&f, &plan);
    assert_eq!(status(&rep, "a/send.bin"), DupStatus::Recycled);
    assert_eq!(*tries.lock().unwrap(), [false, false]);
}

#[test]
fn a_dry_run_notices_a_change_too() {
    // 0: while the copy is read. 1: after it was verified, before it is measured again.
    for stage in 0..2 {
        let f = fixture();
        let (_, send, g) = pair(&f.sb, "a", 1);
        let plan = approve(&f, &[g]);
        let _hook = match stage {
            0 => test_hooks::install_while_hashing(send.clone(), touch_metadata),
            _ => test_hooks::install_after_verified(send.clone(), touch_metadata),
        };
        let opts = ExecOptions {
            dry_run: true,
            ..ExecOptions::default()
        };
        let rep =
            f.c.execute_duplicates(&plan, &Basket::new(), &opts, &Progress::new())
                .unwrap();
        assert_eq!(
            status(&rep, "a/send.bin"),
            not_sent(DupReason::Changed),
            "stage {stage}"
        );
        assert!(send.exists());
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileMappingW(
        file: *mut c_void,
        attributes: *const c_void,
        protect: u32,
        size_high: u32,
        size_low: u32,
        name: *const u16,
    ) -> *mut c_void;
    fn MapViewOfFile(
        mapping: *mut c_void,
        access: u32,
        offset_high: u32,
        offset_low: u32,
        bytes: usize,
    ) -> *mut c_void;
    fn UnmapViewOfFile(base: *const c_void) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

/// A writable view of a whole file, whose file and mapping handles are already closed.
struct View(*mut c_void);

impl View {
    fn of(p: &Path) -> View {
        use std::os::windows::io::AsRawHandle;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(p)
            .unwrap();
        // SAFETY: the file handle is live; no attributes or name; PAGE_READWRITE over the file's current size.
        let mapping = unsafe {
            CreateFileMappingW(
                file.as_raw_handle().cast(),
                std::ptr::null(),
                4,
                0,
                0,
                std::ptr::null(),
            )
        };
        assert!(!mapping.is_null());
        // SAFETY: `mapping` was just created; FILE_MAP_WRITE over all of it.
        let view = unsafe { MapViewOfFile(mapping, 2, 0, 0, 0) };
        // SAFETY: closed only here; the view keeps the section alive.
        unsafe { CloseHandle(mapping) };
        assert!(!view.is_null());
        View(view)
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: the address `MapViewOfFile` returned, unmapped once.
        unsafe { UnmapViewOfFile(self.0) };
    }
}

#[test]
fn a_writable_view_with_no_handle_left_is_refused() {
    let f = fixture();
    let (kept_viewed, _, first) = pair(&f.sb, "kept", 1);
    let (_, copy_viewed, second) = pair(&f.sb, "copy", 2);
    let plan = approve(&f, &[first, second]);
    let views = [View::of(&kept_viewed), View::of(&copy_viewed)];
    for p in [&kept_viewed, &copy_viewed] {
        let refused = |r: Result<sys::Handle, sys::Win32>| r.err() == Some(sys::SHARING_VIOLATION);
        assert!(refused(sys::open_guard_deny_write(p)), "guard");
        assert!(refused(sys::open_kept(p)), "kept lock");
    }
    let rep = run(&f, &plan);
    assert_eq!(
        status(&rep, "kept/send.bin"),
        not_sent(DupReason::KeptUnavailable)
    );
    assert_eq!(rep.copies[0].kept_problem, Some(DupReason::InUse));
    assert_eq!(status(&rep, "copy/send.bin"), not_sent(DupReason::InUse));
    assert_eq!(f.shell.ops(), 0);
    drop(views);
}

#[test]
fn the_preview_describes_the_plan_and_a_simulated_approval_runs_nothing() {
    use crate::{Backend, DupApproval};
    let f = fixture();
    let (keep, send, g) = pair(&f.sb, "a", 1);
    let approval =
        Backend::approve_duplicates(&f.c, std::slice::from_ref(&g), &Basket::new(), &no_cancel());
    let preview = approval.preview();
    let plan = approve(&f, &[g]);
    assert_eq!(*preview, plan.preview());
    assert_eq!(preview.groups, 1);
    assert_eq!(preview.items.len(), 1);
    assert_eq!(preview.items[0].path, send);
    assert_eq!(preview.items[0].group, 0);
    assert_eq!(preview.bytes(), plan.bytes());
    assert_eq!(preview.bytes_to_read, plan.bytes_to_read());
    assert!(preview.unfit.is_empty() && preview.rejected.is_empty());

    // The same description, without the plan: nothing to execute.
    let simulated = DupApproval::simulated(preview.clone());
    let r = Backend::execute_duplicates(
        &f.c,
        &simulated,
        &Basket::new(),
        &options(&f.sb),
        &Progress::new(),
    );
    assert!(matches!(r, Err(ExecError::NeedsReconfirm(_))), "{r:?}");
    assert!(keep.exists() && send.exists());
    assert_eq!(f.shell.ops(), 0);
}
