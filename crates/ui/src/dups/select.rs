//! What is ticked in the results, and what may be. Pure: no files, no drawing.
//!
//! A ticked copy is one to send to the Recycle Bin. Nothing starts ticked. In every group, on every volume with a ticked
//! copy, at least one copy stays: not ticked and not covered by the basket (a kept copy only protects the copies on its
//! own volume). Copies with other hard links are never ticked, but they do stay.

use std::cell::OnceCell;
use std::cmp::Reverse;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tesela_cleaner::duplicates::{DupCopy, DupGroup};
use tesela_cleaner::paths::PathKey;
use tesela_cleaner::sys::FileIdentity;
use tesela_dupes::Group;
use tesela_model::NodeId;

/// One file of a group.
#[derive(Clone, Debug)]
pub(crate) struct FileCopy {
    pub node: NodeId,
    pub path: PathBuf,
    key: PathKey,
    identity: FileIdentity,
    /// It has other hard links: removing this name frees nothing.
    pub linked: bool,
    pub modified: SystemTime,
    /// Bytes on disk.
    pub alloc: u64,
    /// The basket would delete it.
    pub in_basket: bool,
    /// To be sent to the Recycle Bin.
    pub ticked: bool,
}

impl FileCopy {
    /// Comparison key of its path.
    pub fn key(&self) -> &PathKey {
        &self.key
    }

    fn volume(&self) -> u64 {
        self.identity.volume_serial
    }

    /// Its date is not known.
    pub fn undated(&self) -> bool {
        self.modified <= UNIX_EPOCH
    }

    /// Stays on the disk whatever happens here: it can protect the others.
    fn stays(&self) -> bool {
        !self.ticked && !self.in_basket
    }
}

/// Files with identical contents.
#[derive(Clone, Debug)]
pub(crate) struct Set {
    /// Stable while the results live (widget ids).
    pub id: u32,
    /// Logical size of each file.
    pub size: u64,
    hash: [u8; 32],
    /// The volume can share clusters between files: the recoverable figure is an upper bound.
    pub may_share: bool,
    /// Ordered by path.
    pub copies: Vec<FileCopy>,
    /// Expanded in the list.
    pub open: bool,
}

/// Why a copy cannot be ticked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Blocked {
    /// The basket already covers it.
    InBasket,
    /// It has other hard links.
    Linked,
    /// It is the copy that stays.
    LastCopy,
}

/// Which copy a helper keeps. With equal dates, the shortest path and then the first path; a copy with no date never
/// wins over one that has it, neither as the oldest nor as the newest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keep {
    Oldest,
    Newest,
    ShortestPath,
}

impl Keep {
    pub const ALL: [Keep; 3] = [Keep::Oldest, Keep::Newest, Keep::ShortestPath];
}

impl Set {
    fn volumes(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self.copies.iter().map(FileCopy::volume).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Why copy `i` cannot be ticked, if it cannot. A ticked copy can always be unticked.
    pub fn blocked(&self, i: usize) -> Option<Blocked> {
        let c = &self.copies[i];
        if c.in_basket {
            return Some(Blocked::InBasket);
        }
        if c.linked {
            return Some(Blocked::Linked);
        }
        let another = self
            .copies
            .iter()
            .enumerate()
            .any(|(j, o)| j != i && o.volume() == c.volume() && o.stays());
        (!c.ticked && !another).then_some(Blocked::LastCopy)
    }

    /// Ticks or unticks copy `i`. Says whether anything changed.
    pub fn toggle(&mut self, i: usize) -> bool {
        if self.copies[i].ticked {
            self.copies[i].ticked = false;
            return true;
        }
        if self.blocked(i).is_some() {
            return false;
        }
        self.copies[i].ticked = true;
        true
    }

    /// Keeps the copy `how` chooses (one per volume) and ticks every other copy that can be ticked.
    pub fn keep(&mut self, how: Keep) {
        for volume in self.volumes() {
            let candidates = self
                .copies
                .iter()
                .enumerate()
                .filter(|(_, c)| c.volume() == volume && !c.in_basket);
            let len = |c: &FileCopy| c.key.as_str().chars().count();
            let chosen = match how {
                Keep::Oldest => {
                    candidates.min_by_key(|(_, c)| (c.undated(), c.modified, len(c), &c.key))
                }
                Keep::Newest => candidates
                    .min_by_key(|(_, c)| (c.undated(), Reverse(c.modified), len(c), &c.key)),
                Keep::ShortestPath => candidates.min_by_key(|(_, c)| (len(c), &c.key)),
            };
            let chosen = chosen.map(|(i, _)| i);
            for (i, c) in self.copies.iter_mut().enumerate() {
                if c.volume() == volume {
                    c.ticked = chosen.is_some_and(|k| k != i) && !c.in_basket && !c.linked;
                }
            }
        }
    }

    pub fn clear(&mut self) {
        for c in &mut self.copies {
            c.ticked = false;
        }
    }

    /// The most bytes on disk that can be ticked while one copy (per volume) stays. A copy the basket covers neither
    /// counts nor stays. A copy with other hard links counts as 0, and it can be the one that stays.
    pub fn recoverable(&self) -> u64 {
        self.most(|c| c.linked)
    }

    /// [`Set::recoverable`], taking `linked` as the copies that cannot go.
    fn most(&self, linked: impl Fn(&FileCopy) -> bool) -> u64 {
        self.volumes()
            .into_iter()
            .map(|volume| {
                let on = || {
                    self.copies
                        .iter()
                        .filter(move |c| c.volume() == volume && !c.in_basket)
                };
                let total = on()
                    .filter(|c| !linked(c))
                    .fold(0u64, |a, c| a.saturating_add(c.alloc));
                if on().any(&linked) {
                    total
                } else {
                    total.saturating_sub(on().map(|c| c.alloc).min().unwrap_or(0))
                }
            })
            .fold(0u64, u64::saturating_add)
    }

    /// Nothing can be recovered only because of hard links.
    pub fn nothing_because_of_links(&self) -> bool {
        self.recoverable() == 0 && self.most(|_| false) > 0
    }

    /// Drops ticks that the rules no longer allow. A volume left without a copy that stays loses all its ticks: choosing
    /// which one to keep is the user's call.
    fn enforce(&mut self) {
        for c in &mut self.copies {
            if c.in_basket || c.linked {
                c.ticked = false;
            }
        }
        for volume in self.volumes() {
            if !self
                .copies
                .iter()
                .any(|c| c.volume() == volume && c.stays())
            {
                for c in self.copies.iter_mut().filter(|c| c.volume() == volume) {
                    c.ticked = false;
                }
            }
        }
    }

    /// The request for this group, if anything in it is ticked.
    fn request(&self) -> Option<DupGroup> {
        let copies = |keep: bool| {
            self.copies
                .iter()
                .filter(|c| if keep { c.stays() } else { c.ticked })
                .map(|c| DupCopy {
                    path: c.path.clone(),
                    identity: c.identity,
                })
                .collect::<Vec<_>>()
        };
        let send = copies(false);
        (!send.is_empty()).then(|| DupGroup {
            size: self.size,
            hash: self.hash,
            keep: copies(true),
            send,
        })
    }
}

/// The groups of a search.
#[derive(Clone, Debug, Default)]
pub(crate) struct Results {
    /// Ordered by recoverable bytes, largest first.
    sets: Vec<Set>,
    /// What is worked out from all of `sets`: emptied by every change, filled when asked.
    figures: OnceCell<Figures>,
    /// How many times it was filled.
    #[cfg(test)]
    pub computed: std::cell::Cell<u32>,
}

/// What the screen needs from all the groups on every frame.
#[derive(Clone, Debug, Default)]
pub(crate) struct Figures {
    /// The sum of [`Set::recoverable`].
    pub recoverable: u64,
    /// Some group is on a volume that can share clusters.
    pub may_share: bool,
    /// Ticked copies and their bytes on disk.
    pub ticked: (usize, u64),
    /// The rows of the list: a group (`None`) or, while it is open, one of its copies. By position.
    pub rows: Vec<(usize, Option<usize>)>,
}

fn order(sets: &mut [Set]) {
    sets.sort_by_cached_key(|s| {
        (
            Reverse(s.recoverable()),
            Reverse(s.size),
            s.copies[0].key.clone(),
        )
    });
}

impl Results {
    pub fn new(groups: &[Group]) -> Results {
        let mut sets: Vec<Set> = groups
            .iter()
            .enumerate()
            .map(|(id, g)| {
                let mut copies: Vec<FileCopy> = g
                    .files
                    .iter()
                    .map(|f| FileCopy {
                        node: f.node,
                        path: f.path.clone(),
                        key: PathKey::new(&f.path),
                        identity: FileIdentity {
                            volume_serial: f.identity.volume_serial,
                            file_id: f.identity.file_id,
                        },
                        linked: f.links > 1,
                        modified: f.modified,
                        alloc: f.alloc,
                        in_basket: false,
                        ticked: false,
                    })
                    .collect();
                copies.sort_by(|a, b| a.key.cmp(&b.key));
                Set {
                    id: id as u32,
                    size: g.size,
                    hash: g.hash,
                    may_share: g.may_share_clusters,
                    copies,
                    open: true,
                }
            })
            .filter(|s| s.copies.len() > 1)
            .collect();
        order(&mut sets);
        Results {
            sets,
            ..Results::default()
        }
    }

    pub fn sets(&self) -> &[Set] {
        &self.sets
    }

    /// Group at position `i`, to change it.
    pub fn set_mut(&mut self, i: usize) -> &mut Set {
        self.figures = OnceCell::new();
        &mut self.sets[i]
    }

    /// The group with identifier `id`, to change it.
    pub fn by_id_mut(&mut self, id: u32) -> Option<&mut Set> {
        let i = self.sets.iter().position(|s| s.id == id)?;
        Some(self.set_mut(i))
    }

    /// Worked out once after each change.
    pub fn figures(&self) -> &Figures {
        self.figures.get_or_init(|| {
            #[cfg(test)]
            self.computed.set(self.computed.get() + 1);
            let mut f = Figures::default();
            for (s, set) in self.sets.iter().enumerate() {
                f.recoverable = f.recoverable.saturating_add(set.recoverable());
                f.may_share |= set.may_share;
                for c in set.copies.iter().filter(|c| c.ticked) {
                    f.ticked.0 += 1;
                    f.ticked.1 = f.ticked.1.saturating_add(c.alloc);
                }
                f.rows.push((s, None));
                if set.open {
                    f.rows.extend((0..set.copies.len()).map(|c| (s, Some(c))));
                }
            }
            f
        })
    }

    pub fn recoverable(&self) -> u64 {
        self.figures().recoverable
    }

    pub fn may_share(&self) -> bool {
        self.figures().may_share
    }

    /// Ticked copies and their bytes on disk.
    pub fn selection(&self) -> (usize, u64) {
        self.figures().ticked
    }

    pub fn keep_all(&mut self, how: Keep) {
        self.figures = OnceCell::new();
        for s in &mut self.sets {
            s.keep(how);
        }
    }

    pub fn clear(&mut self) {
        self.figures = OnceCell::new();
        for s in &mut self.sets {
            s.clear();
        }
    }

    /// Marks the copies the basket covers, drops the ticks that no longer hold and orders the groups again.
    pub fn apply_basket(&mut self, covered: impl Fn(&FileCopy) -> bool) {
        self.figures = OnceCell::new();
        for s in &mut self.sets {
            for c in &mut s.copies {
                c.in_basket = covered(c);
            }
            s.enforce();
        }
        order(&mut self.sets);
    }

    /// Removes the copies that `gone` names, and then the groups left with a single copy.
    pub fn remove(&mut self, gone: impl Fn(&FileCopy) -> bool) {
        self.figures = OnceCell::new();
        for s in &mut self.sets {
            s.copies.retain(|c| !gone(c));
        }
        self.sets.retain(|s| s.copies.len() > 1);
        for s in &mut self.sets {
            s.enforce();
        }
        order(&mut self.sets);
    }

    /// The deletion request: one entry per group with something ticked.
    pub fn request(&self) -> Vec<DupGroup> {
        self.sets.iter().filter_map(Set::request).collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};
    use tesela_dupes::{FileEntry, FileIdentity as SeenIdentity};

    /// A file of a test group: `(name, age in seconds, links, volume)`.
    fn entry(i: usize, name: &str, modified: u64, links: u32, volume: u64) -> FileEntry {
        FileEntry {
            node: i as NodeId + 1,
            path: PathBuf::from(format!("C:\\t\\{name}")),
            identity: SeenIdentity {
                volume_serial: volume,
                file_id: i as u128 + 1,
            },
            links,
            modified: UNIX_EPOCH + Duration::from_secs(modified),
            created: UNIX_EPOCH,
            alloc: 100,
        }
    }

    pub(crate) fn group(files: &[(&str, u64, u32, u64)]) -> Group {
        Group {
            size: 100,
            hash: [7; 32],
            files: files
                .iter()
                .enumerate()
                .map(|(i, &(n, m, l, v))| entry(i, n, m, l, v))
                .collect(),
            may_share_clusters: false,
        }
    }

    fn one(files: &[(&str, u64, u32, u64)]) -> Results {
        Results::new(&[group(files)])
    }

    fn ticked(s: &Set) -> Vec<String> {
        s.copies
            .iter()
            .filter(|c| c.ticked)
            .map(|c| c.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    const THREE: [(&str, u64, u32, u64); 3] = [
        ("b.bin", 20, 1, 1),
        ("a.bin", 30, 1, 1),
        ("long-name.bin", 10, 1, 1),
    ];

    #[test]
    fn nothing_starts_ticked_and_all_but_one_can_be_ticked() {
        let mut r = one(&THREE);
        assert_eq!(r.selection(), (0, 0));
        assert!(r.request().is_empty());
        let s = r.set_mut(0);
        assert!((0..3).all(|i| s.blocked(i).is_none()));
        assert!(s.toggle(0));
        assert!(s.toggle(1));
        assert_eq!(s.blocked(2), Some(Blocked::LastCopy));
        assert!(!s.toggle(2), "the last copy cannot be ticked");
        assert_eq!(ticked(s).len(), 2);
        // A ticked copy can be unticked, and then the last one is free again.
        assert!(s.toggle(0));
        assert!(s.blocked(2).is_none());
        assert_eq!(r.selection(), (1, 100));
        let req = r.request();
        assert_eq!((req[0].keep.len(), req[0].send.len()), (2, 1));
        assert_eq!((req[0].size, req[0].hash), (100, [7; 32]));
    }

    #[test]
    fn a_single_copy_on_its_volume_is_the_last_one() {
        let r = one(&[("a", 1, 1, 1), ("b", 1, 1, 1), ("c", 1, 1, 2)]);
        let s = &r.sets()[0];
        assert_eq!(s.blocked(2), Some(Blocked::LastCopy));
        assert!(s.blocked(0).is_none());
        let mut r = r.clone();
        r.keep_all(Keep::Oldest);
        assert_eq!(ticked(&r.sets()[0]), ["b"]);
    }

    #[test]
    fn the_helpers_keep_one_copy_and_break_ties_by_path() {
        let mut r = one(&THREE);
        r.keep_all(Keep::Oldest);
        assert_eq!(ticked(&r.sets()[0]), ["a.bin", "b.bin"]);
        r.keep_all(Keep::Newest);
        assert_eq!(ticked(&r.sets()[0]), ["b.bin", "long-name.bin"]);
        r.keep_all(Keep::ShortestPath);
        // `a.bin` and `b.bin` are equally long: the first path stays.
        assert_eq!(ticked(&r.sets()[0]), ["b.bin", "long-name.bin"]);
        r.clear();
        assert_eq!(r.selection(), (0, 0));

        // Same date for all: the first path stays, whatever the order they came in.
        for files in [
            [("z", 5, 1, 1), ("m", 5, 1, 1), ("c", 5, 1, 1)],
            [("c", 5, 1, 1), ("z", 5, 1, 1), ("m", 5, 1, 1)],
        ] {
            for how in [Keep::Oldest, Keep::Newest] {
                let mut r = one(&files);
                r.keep_all(how);
                assert_eq!(ticked(&r.sets()[0]), ["m", "z"], "{how:?}");
            }
        }
    }

    /// Copies of an Explorer copy keep the date, so ties are the normal case.
    #[test]
    fn with_equal_dates_the_shortest_path_stays_and_an_undated_copy_never_wins() {
        for files in [
            [
                ("aaa (1).bin", 5, 1, 1),
                ("b.bin", 5, 1, 1),
                ("cc.bin", 5, 1, 1),
            ],
            [
                ("cc.bin", 5, 1, 1),
                ("aaa (1).bin", 5, 1, 1),
                ("b.bin", 5, 1, 1),
            ],
        ] {
            for how in Keep::ALL {
                let mut r = one(&files);
                r.keep_all(how);
                assert_eq!(ticked(&r.sets()[0]), ["aaa (1).bin", "cc.bin"], "{how:?}");
            }
        }
        // Undated (0): the shortest path of all, and still not kept by date.
        let files = [
            ("a", 0, 1, 1),
            ("older.bin", 10, 1, 1),
            ("newer.bin", 20, 1, 1),
        ];
        let mut r = one(&files);
        r.keep_all(Keep::Oldest);
        assert_eq!(ticked(&r.sets()[0]), ["a", "newer.bin"]);
        r.keep_all(Keep::Newest);
        assert_eq!(ticked(&r.sets()[0]), ["a", "older.bin"]);
        // All undated: the shortest path.
        let mut r = one(&[("long.bin", 0, 1, 1), ("s", 0, 1, 1)]);
        r.keep_all(Keep::Newest);
        assert_eq!(ticked(&r.sets()[0]), ["long.bin"]);
    }

    #[test]
    fn the_figure_counts_only_what_can_be_ticked_now() {
        let mut r = one(&THREE);
        assert_eq!(r.recoverable(), 200);
        r.apply_basket(|c| c.path.ends_with("a.bin"));
        assert_eq!(r.recoverable(), 100, "one of the two left has to stay");
        r.apply_basket(|c| !c.path.ends_with("b.bin"));
        assert_eq!(r.recoverable(), 0);
        assert!(!r.sets()[0].nothing_because_of_links());
        r.apply_basket(|_| true);
        assert_eq!(r.recoverable(), 0);
        // With a linked name that stays, the others can all go; in the basket, it does not stay.
        let mut r = one(&[("a", 1, 2, 1), ("b", 2, 1, 1), ("c", 3, 1, 1)]);
        assert_eq!(r.recoverable(), 200);
        r.apply_basket(|c| c.path.ends_with("a"));
        assert_eq!(r.recoverable(), 100);
    }

    #[test]
    fn groups_are_ordered_again_when_the_basket_changes_their_figure() {
        let pair = group(&[("p", 1, 1, 1), ("q", 1, 1, 1)]);
        let mut r = Results::new(&[pair, group(&THREE)]);
        let first = r.sets()[0].id;
        r.apply_basket(|c| c.path.ends_with("a.bin") || c.path.ends_with("b.bin"));
        assert_ne!(r.sets()[0].id, first);
        assert_eq!(r.recoverable(), 100);
    }

    #[test]
    fn thousands_of_groups_are_worked_out_once_per_change() {
        let groups: Vec<Group> = (0..3000)
            .map(|_| group(&[("p", 1, 1, 1), ("q", 1, 1, 1)]))
            .collect();
        let mut r = Results::new(&groups);
        for _ in 0..100 {
            assert_eq!(r.selection(), (0, 0));
            assert_eq!(r.recoverable(), 300_000);
            assert_eq!(r.figures().rows.len(), 9000);
        }
        assert_eq!(r.computed.get(), 1);
        r.set_mut(5).toggle(0);
        for _ in 0..100 {
            assert_eq!(r.selection(), (1, 100));
        }
        assert_eq!(r.computed.get(), 2);
        r.set_mut(5).open = false;
        assert_eq!(r.figures().rows.len(), 8998);
        assert_eq!(r.computed.get(), 3);
        r.apply_basket(|_| false);
        r.figures();
        r.figures();
        assert_eq!(r.computed.get(), 4);
    }

    #[test]
    fn a_hard_linked_copy_is_never_ticked_but_it_stays() {
        let mut r = one(&[("a", 1, 2, 1), ("b", 2, 1, 1), ("c", 3, 1, 1)]);
        let s = r.set_mut(0);
        assert_eq!(s.blocked(0), Some(Blocked::Linked));
        assert!(!s.toggle(0));
        // With the linked name staying, both others can go.
        assert!(s.toggle(1) && s.toggle(2));
        assert_eq!(s.recoverable(), 200);
        for how in Keep::ALL {
            r.keep_all(how);
            assert!(!ticked(&r.sets()[0]).contains(&"a".to_string()), "{how:?}");
        }
        r.keep_all(Keep::Newest);
        assert_eq!(ticked(&r.sets()[0]), ["b"]);

        // Only linked names: removing any frees nothing, and the group says why.
        let r = one(&[("a", 1, 2, 1), ("b", 2, 3, 1)]);
        assert_eq!(r.sets()[0].recoverable(), 0);
        assert!(r.sets()[0].nothing_because_of_links());
        let r = one(&[("a", 1, 1, 1), ("b", 2, 1, 1)]);
        assert_eq!(r.recoverable(), 100);
        assert!(!r.sets()[0].nothing_because_of_links());
    }

    #[test]
    fn what_the_basket_covers_cannot_be_ticked_and_does_not_stay() {
        let mut r = one(&THREE);
        r.set_mut(0).toggle(0);
        r.set_mut(0).toggle(1);
        // The basket takes the only copy that was staying: the ticks cannot hold.
        r.apply_basket(|c| c.path.ends_with("long-name.bin"));
        assert_eq!(r.selection(), (0, 0));
        let s = r.set_mut(0);
        assert_eq!(s.blocked(2), Some(Blocked::InBasket));
        assert!(!s.toggle(2));
        assert!(s.toggle(0));
        assert_eq!(s.blocked(1), Some(Blocked::LastCopy));
        // The request never offers a copy in the basket as the one that stays.
        let req = r.request();
        assert_eq!(req[0].keep.len(), 1);
        assert!(req[0].keep[0].path.ends_with("b.bin"));
        // Helpers skip it too.
        r.keep_all(Keep::Oldest);
        assert_eq!(ticked(&r.sets()[0]), ["a.bin"]);
        // Covered and ticked: unticked. Uncovered again: free.
        r.apply_basket(|c| c.path.ends_with("a.bin"));
        assert!(ticked(&r.sets()[0]).is_empty());
        r.apply_basket(|_| false);
        assert!(r.sets()[0].blocked(0).is_none());
    }

    #[test]
    fn pruning_drops_what_is_gone_and_groups_with_one_copy() {
        let pair = group(&[("p", 1, 1, 1), ("q", 1, 1, 1)]);
        let three = group(&THREE);
        let mut r = Results::new(&[pair, three]);
        assert_eq!(r.sets()[0].copies.len(), 3, "largest recoverable first");
        r.set_mut(0).toggle(0);
        r.set_mut(0).toggle(1);
        r.remove(|c| c.path.ends_with("long-name.bin") || c.path.ends_with("q"));
        assert_eq!(r.sets().len(), 1);
        assert_eq!(r.sets()[0].copies.len(), 2);
        // The copy that stayed is gone: no tick survives.
        assert_eq!(r.selection(), (0, 0));
    }
}
