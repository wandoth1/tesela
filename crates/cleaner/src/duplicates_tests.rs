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
                fs::rename(&item.path, &dest).unwrap();
                recycle::BinState::InBin(dest)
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
    f.c.execute_duplicates(plan, &options(&f.sb), &Progress::new())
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
    let rep = f.c.execute_duplicates(&plan, &opts, &progress).unwrap();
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
    let rep = f.c.execute_duplicates(&plan, &opts, &progress).unwrap();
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
    let r =
        f.c.execute_duplicates(&plan, &ExecOptions::default(), &Progress::new());
    assert!(matches!(r, Err(ExecError::LogRequired)), "{r:?}");
    f.c = f.c.with_elevation(Arc::new(Elevated));
    let r =
        f.c.execute_duplicates(&plan, &options(&f.sb), &Progress::new());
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
            volume_serial: 1,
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
    let rep = f.c.execute_duplicates(&plan, &opts, &progress).unwrap();
    assert_eq!(
        status(&rep, "a/send.bin"),
        not_sent(DupReason::DoesNotFit(UnfitReason::TooBig))
    );
    assert!(keep.exists() && send.exists());
    assert_eq!(f.shell.ops(), 0);
    assert_eq!(progress.bytes_hashed.load(Ordering::Relaxed), 0);
    // A plan made when it fitted is not executed once it no longer does, and the other way round.
    *f.shell.max.lock().unwrap() = Some(ROOMY);
    let r = f.c.execute_duplicates(&plan, &opts, &Progress::new());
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
        f.c.execute_duplicates(&plan, &options(&f.sb), &progress)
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
        f.c.execute_duplicates(&plan, &options(&f.sb), &progress)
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
        f.c.execute_duplicates(&plan, &options(&f.sb), &progress)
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
        f.c.execute_duplicates(&plan, &options(&f.sb), &progress)
            .unwrap();
    assert_eq!(rep.recycled, GROUP_BATCH as u64);
    assert_eq!(rep.not_sent, 1);
    assert!(pairs[GROUP_BATCH].1.exists());
}

/// With the real shell: the guard handle (no write sharing) must let it move the copy, and the move must be verified.
#[test]
fn the_real_shell_moves_a_guarded_copy_to_the_recycle_bin() {
    let _lock = bin_lock();
    if !bin_usable() {
        return;
    }
    let before = ids();
    {
        let sb = Sandbox::new();
        let uuid = sb.uuid();
        let _guard = BinGuard { uuid: uuid.clone() };
        let c = Cleaner::new(roots(&sb)).with_bin_filter(Arc::new(move |i| is_mine(i, &uuid)));
        let (keep, send, g) = pair(&sb, "a", 1);
        let plan = c.approve_duplicates(&[g], &Basket::new(), &no_cancel());
        assert_eq!(plan.copies(), 1, "{plan:?}");
        let rep = c
            .execute_duplicates(&plan, &options(&sb), &Progress::new())
            .unwrap();
        assert_eq!(status(&rep, "a/send.bin"), DupStatus::Recycled, "{rep:?}");
        assert!(keep.exists() && !send.exists());
    }
    assert_eq!(ids(), before, "only this test's item was added, and purged");
}
