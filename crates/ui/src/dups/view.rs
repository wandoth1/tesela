//! Drawing of the duplicates screen: setup, search, results (a virtualised list), its action bar, the confirmation,
//! the progress window and the summary. It looks like the cleaning screens and reuses their pieces.

use crate::app::Env;
use crate::args;
use crate::clean::{note_line, unfit_reason_key};
use crate::dups::flow::{Confirm, LeftOut, MIN_SIZES, Opener, Page, Running, Stage};
use crate::dups::select::{Blocked, FileCopy, Keep, Results, Set};
use crate::dups::source::Denial;
use crate::explore::Explore;
use crate::icons::Icon;
use crate::theme::{self, Palette};
use crate::widgets::{self, ButtonStyle};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Key, Layout, Margin, Modifiers, Rect, RichText,
    Sense, Stroke, Ui, pos2, vec2,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};
use tesela_cleaner::duplicates::{DupPreview, DupReason, DupReport, DupStatus};
use tesela_cleaner::{Phase, StopReason};
use tesela_dupes::{Phase as SearchPhase, RootRejection, SkipReason};
use tesela_model::{NodeId, View};

/// Height of every row of the results.
pub(crate) const ROW_H: f32 = 48.0;
/// Height of a row of the lists in the confirmation and in the detail of what was left out.
const LINE_H: f32 = 28.0;
/// Height of a row of the copies that cannot be sent: the path and, under it, why.
const REJECTED_H: f32 = 46.0;
/// Largest copies listed in the confirmation before "see the full list".
const LARGEST: usize = 6;
/// Width of the setup form.
const FORM_W: f32 = 620.0;

/// A row of the results: a group (`None`) or one of its copies.
pub(crate) type RowKey = (u32, Option<NodeId>);

/// What the list remembers between frames.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ListState {
    /// Row the keyboard is moving to.
    pub focus: Option<RowKey>,
    /// Row that had the focus in the last frame: it is drawn even out of sight, or the focus would be lost.
    pub focused: Option<RowKey>,
}

/// Something pressed in the list, applied once it is drawn.
enum ListAction {
    Toggle(u32, NodeId),
    Open(u32, bool),
    Keep(u32, Keep),
    Clear(u32),
    Reveal(PathBuf),
    Copy(PathBuf),
}

fn keep_key(how: Keep) -> &'static str {
    match how {
        Keep::Oldest => "dup-keep-oldest",
        Keep::Newest => "dup-keep-newest",
        Keep::ShortestPath => "dup-keep-shortest",
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn folder_of(path: &Path) -> String {
    path.parent()
        .map_or_else(String::new, |p| p.display().to_string())
}

fn unix_seconds(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_secs()).unwrap_or(i64::MAX),
    }
}

/// `text` shortened in the middle so that it takes at most `max_w`: the start and the end of a path tell it apart.
pub(crate) fn elide_middle(
    painter: &egui::Painter,
    text: &str,
    font: &FontId,
    max_w: f32,
) -> String {
    let width = |s: &str| {
        painter
            .layout_no_wrap(s.to_string(), font.clone(), Color32::PLACEHOLDER)
            .size()
            .x
    };
    if width(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let cut = |keep: usize| {
        let head = keep * 2 / 5;
        let mut s: String = chars[..head].iter().collect();
        s.push('…');
        s.extend(&chars[chars.len() - (keep - head)..]);
        s
    };
    let (mut low, mut high) = (0, chars.len().saturating_sub(1));
    while low < high {
        let mid = (low + high).div_ceil(2);
        if width(&cut(mid)) <= max_w {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    cut(low)
}

/// A title, big, read by screen readers as written.
fn title(ui: &mut Ui, pal: &Palette, text: &str, size: f32) {
    let l = ui.add(
        egui::Label::new(
            RichText::new(text)
                .font(theme::font_semibold(size))
                .color(pal.text),
        )
        .wrap(),
    );
    l.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text.to_string()));
}

fn muted(ui: &mut Ui, pal: &Palette, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).color(pal.text_muted)).wrap());
}

/// A check row of the setup form; a row that is not `enabled` says why in its detail. Returns true when pressed.
#[allow(clippy::too_many_arguments)]
fn check_row(
    ui: &mut Ui,
    env: &mut Env,
    name: &str,
    detail: Option<&str>,
    size: &str,
    on: bool,
    enabled: bool,
    hover: &str,
) -> bool {
    let pal = env.pal;
    let h = if detail.is_some() { 44.0 } else { 32.0 };
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), sense);
    let label = match detail {
        Some(d) => format!("{name}, {d}, {size}"),
        None => format!("{name}, {size}"),
    };
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::CheckBox, enabled, on, label.clone())
    });
    if ui.is_rect_visible(rect) {
        if enabled && resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(6), pal.surface_alt);
        }
        let cy = rect.center().y;
        let check = Rect::from_center_size(pos2(rect.left() + 16.0, cy), vec2(16.0, 16.0));
        if enabled {
            crate::multisel::paint_checkbox(ui.painter(), env, check, on);
        } else {
            ui.painter().rect_filled(
                check.shrink(0.75),
                CornerRadius::same(4),
                theme::mix(pal.track, pal.bg, 0.3),
            );
        }
        let x = rect.left() + 36.0;
        let size_w = 90.0;
        let w = rect.right() - x - size_w;
        let top = if detail.is_some() { cy - 9.0 } else { cy };
        widgets::clipped_text(
            ui.painter(),
            pos2(x, top),
            Align2::LEFT_CENTER,
            name,
            FontId::proportional(14.0),
            if enabled { pal.text } else { pal.text_muted },
            w,
        );
        if let Some(d) = detail {
            let font = FontId::proportional(12.0);
            let shown = elide_middle(ui.painter(), d, &font, w);
            ui.painter().text(
                pos2(x, cy + 10.0),
                Align2::LEFT_CENTER,
                shown,
                font,
                pal.text_muted,
            );
        }
        ui.painter().text(
            pos2(rect.right() - 8.0, cy),
            Align2::RIGHT_CENTER,
            size,
            FontId::proportional(13.0),
            pal.text_muted,
        );
        if resp.has_focus() {
            widgets::focus_ring(ui.painter(), &pal, rect, 6);
        }
    }
    let clicked = enabled && resp.clicked();
    resp.on_hover_text(hover);
    clicked
}

/// A small square button with an icon, for a row. `rect` is where it goes.
fn row_button(
    ui: &mut Ui,
    env: &mut Env,
    id: egui::Id,
    rect: Rect,
    icon: Icon,
    label: &str,
    enabled: bool,
) -> bool {
    let pal = env.pal;
    let resp = ui.interact(
        rect,
        id,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label.to_string()));
    if enabled && resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), pal.accent_soft);
    }
    let color = if enabled {
        pal.text_muted
    } else {
        theme::mix(pal.text_muted, pal.bg, 0.45)
    };
    env.icons.paint(
        ui.painter(),
        Rect::from_center_size(rect.center(), vec2(16.0, 16.0)),
        icon,
        color,
    );
    if resp.has_focus() {
        widgets::focus_ring(ui.painter(), &pal, rect, 6);
    }
    let clicked = enabled && resp.clicked();
    resp.on_hover_text(label);
    clicked
}

/// The chevron of a group: points down when open.
fn chevron(painter: &egui::Painter, center: egui::Pos2, open: bool, color: Color32) {
    let points = if open {
        [vec2(-4.0, -2.0), vec2(0.0, 2.0), vec2(4.0, -2.0)]
    } else {
        [vec2(-2.0, -4.0), vec2(2.0, 0.0), vec2(-2.0, 4.0)]
    };
    let stroke = Stroke::new(1.5, color);
    painter.line_segment([center + points[0], center + points[1]], stroke);
    painter.line_segment([center + points[1], center + points[2]], stroke);
}

/// Scrolls the area being drawn with the keyboard: arrows, Page Up and Down, Home and End.
fn keyboard_scroll(ui: &mut Ui) {
    let page = ui.clip_rect().height() * 0.9;
    let far = 1e9;
    let by = ui.input_mut(|i| {
        let mut take = |key| i.consume_key(Modifiers::NONE, key);
        if take(Key::ArrowDown) {
            -LINE_H
        } else if take(Key::ArrowUp) {
            LINE_H
        } else if take(Key::PageDown) {
            -page
        } else if take(Key::PageUp) {
            page
        } else if take(Key::Home) {
            far
        } else if take(Key::End) {
            -far
        } else {
            0.0
        }
    });
    if by != 0.0 {
        ui.scroll_with_delta_animation(vec2(0.0, by), egui::style::ScrollAnimation::none());
    }
}

/// Keeps the up and down arrows from moving the focus: they scroll.
fn hold_vertical_arrows(ui: &Ui) {
    ui.memory_mut(|m| {
        if let Some(id) = m.focused() {
            m.set_focus_lock_filter(
                id,
                egui::EventFilter {
                    vertical_arrows: true,
                    ..Default::default()
                },
            );
        }
    });
}

/// `n` rows of height `h`, drawing only the ones in sight.
fn rows_in_sight(ui: &mut Ui, n: usize, h: f32, mut row: impl FnMut(&mut Ui, usize)) {
    let width = ui.available_width();
    let (all, _) = ui.allocate_exact_size(vec2(width, n as f32 * h), Sense::hover());
    let clip = ui.clip_rect();
    let first = ((clip.top() - all.top()) / h).floor().max(0.0) as usize;
    let last = (((clip.bottom() - all.top()) / h).ceil().max(0.0) as usize).min(n);
    for i in first.min(last)..last {
        let rect = Rect::from_min_size(pos2(all.left(), all.top() + i as f32 * h), vec2(width, h));
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt(i).max_rect(rect));
        child.spacing_mut().item_spacing.y = 0.0;
        row(&mut child, i);
    }
}

/// Gives the focus back to `resp` if a window it opened has just closed.
fn take_focus_back(
    ctx: &egui::Context,
    pending: Option<(Opener, u8)>,
    opener: Opener,
    resp: &egui::Response,
) {
    if pending.is_some_and(|(to, _)| to == opener) && resp.enabled() {
        resp.request_focus();
        ctx.request_repaint();
    }
}

fn row_key(results: &Results, row: (usize, Option<usize>)) -> RowKey {
    let set = &results.sets()[row.0];
    (set.id, row.1.map(|c| set.copies[c].node))
}

/// The row the pressed navigation key leads to from `from`, consuming the key.
fn key_target(i: &mut egui::InputState, from: usize, n: usize) -> Option<usize> {
    let last = n.saturating_sub(1);
    let mut take = |key| i.consume_key(Modifiers::NONE, key);
    if take(Key::ArrowDown) {
        Some((from + 1).min(last))
    } else if take(Key::ArrowUp) {
        Some(from.saturating_sub(1))
    } else if take(Key::PageDown) {
        Some((from + 8).min(last))
    } else if take(Key::PageUp) {
        Some(from.saturating_sub(8))
    } else if take(Key::Home) {
        Some(0)
    } else if take(Key::End) {
        Some(last)
    } else {
        None
    }
}

impl Explore {
    /// The central area of the duplicates view.
    pub(crate) fn duplicates_ui(&mut self, ui: &mut Ui, env: &mut Env) {
        if self.dups.is_searching() {
            self.dup_searching(ui, env);
        } else if self.dups.page == Page::Results && self.dups.outcome.is_some() {
            self.dup_results(ui, env);
        } else {
            self.dup_setup(ui, env);
        }
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Setup and search
    // -----------------------------------------------------------------------------------------------------------------

    fn dup_setup(&mut self, ui: &mut Ui, env: &mut Env) {
        let pal = env.pal;
        let tree = self.tree.clone();
        let overlay = self.overlay.clone();
        let view = View::new(&tree, overlay.as_deref());
        let protection = self.protection.clone();
        let current = self.root.node;
        let folders = self.dups.folders(view, &protection);
        let extra = self.dups.extra(view, &protection, current);
        let ready = !self.dups.roots(view, &protection, current).is_empty();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(FORM_W.min(ui.available_width()));
                ui.add_space(4.0);
                title(ui, &pal, &env.tr.t("dup-setup-title"), 28.0);
                muted(ui, &pal, &env.tr.t("dup-setup-text"));
                if self.dups.send_failed {
                    ui.add_space(4.0);
                    note_line(ui, &pal, &env.tr.t("dup-send-failed"), true);
                }
                if self.info.cancelled {
                    ui.add_space(4.0);
                    note_line(ui, &pal, &env.tr.t("dup-partial-scan"), true);
                }
                ui.add_space(8.0);
                widgets::section_label(ui, &pal, &env.tr.t("dup-where"));
                ui.spacing_mut().item_spacing.y = 2.0;
                if folders.is_empty() {
                    muted(ui, &pal, &env.tr.t("dup-no-folders"));
                }
                for (folder, id, why) in &folders {
                    let on = why.is_none() && !self.dups.unticked.contains(id);
                    let name = env.tr.t(folder.name_key());
                    let size = env.tr.size(view.alloc(*id));
                    let path = tree.path_lossy(*id);
                    let why = why.map(|w: Denial| env.tr.t(w.key()));
                    let enabled = why.is_none();
                    let why = why.as_deref();
                    if check_row(ui, env, &name, why, &size, on, enabled, &path) {
                        if on {
                            self.dups.unticked.insert(*id);
                        } else {
                            self.dups.unticked.remove(id);
                        }
                    }
                }
                if let Some(id) = extra {
                    let on = self.dups.extra_ticked == Some(id);
                    let path = tree.path_lossy(id);
                    // The root of the scan is named as what it is; a folder, with where it is under its name.
                    let (name, detail) = if id == tree.root() {
                        let name = env.tr.ta("dup-whole-scan", args!["name" => path.clone()]);
                        (name, None)
                    } else {
                        let name = crate::describe::crumb_name(&tree, id, env.tr);
                        (name, Some(path.as_str()))
                    };
                    let size = env.tr.size(view.alloc(id));
                    if check_row(ui, env, &name, detail, &size, on, true, &path) {
                        self.dups.extra_ticked = (!on).then_some(id);
                    }
                }
                ui.add_space(8.0);
                ui.spacing_mut().item_spacing.y = 6.0;
                widgets::section_label(ui, &pal, &env.tr.t("dup-min-size"));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 28.0;
                    for (bytes, key) in MIN_SIZES {
                        ui.radio_value(&mut self.dups.min_size, bytes, env.tr.t(key));
                    }
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let label = env.tr.t("dup-search");
                    let r = widgets::button(
                        ui,
                        env,
                        ButtonStyle::Primary,
                        Some(Icon::Search),
                        &label,
                        ready,
                    );
                    if !ready {
                        r.clone().on_hover_text(env.tr.t("dup-search-none"));
                    }
                    if r.clicked() {
                        let ctx = ui.ctx().clone();
                        self.dups.start_search(
                            &ctx,
                            &self.tree,
                            &self.overlay,
                            &self.protection,
                            current,
                        );
                    }
                    if self.dups.outcome.is_some() {
                        let label = env.tr.t("dup-back-to-results");
                        if widgets::button(ui, env, ButtonStyle::Ghost, None, &label, true)
                            .clicked()
                        {
                            self.dups.page = Page::Results;
                        }
                    }
                });
            });
    }

    fn dup_searching(&mut self, ui: &mut Ui, env: &mut Env) {
        let pal = env.pal;
        let Some(p) = self.dups.search_progress() else {
            return;
        };
        let phase = env.tr.t(match p.phase() {
            SearchPhase::Selecting => "dup-phase-selecting",
            SearchPhase::Ends => "dup-phase-ends",
            SearchPhase::Contents => "dup-phase-contents",
            SearchPhase::Idle | SearchPhase::Done => "run-phase-preparing",
        });
        let c = &p.counters;
        let (done, total) = (
            c.files_done.load(Ordering::Relaxed),
            c.files_total.load(Ordering::Relaxed),
        );
        let (read, bytes) = (
            c.bytes_read.load(Ordering::Relaxed),
            c.bytes_total.load(Ordering::Relaxed),
        );
        let mut cancel = false;
        ui.set_max_width(FORM_W.min(ui.available_width()));
        ui.add_space(4.0);
        title(ui, &pal, &env.tr.t("dup-searching-title"), 28.0);
        muted(ui, &pal, &env.tr.t("dup-searching-text"));
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            widgets::busy(ui, env.animate, 18.0, pal.accent);
            ui.label(RichText::new(phase).color(pal.text));
        });
        ui.add_space(6.0);
        let frac = if bytes == 0 {
            0.0
        } else {
            (read.min(bytes) as f64 / bytes as f64) as f32
        };
        widgets::progress_bar(ui, &pal, frac, pal.accent, 8.0, false, None);
        ui.add_space(4.0);
        muted(
            ui,
            &pal,
            &env.tr.ta(
                "dup-searching-files",
                args!["done" => env.tr.int(done), "total" => env.tr.int(total)],
            ),
        );
        muted(
            ui,
            &pal,
            &env.tr.ta(
                "dup-searching-bytes",
                args!["done" => env.tr.size(read), "total" => env.tr.size(bytes)],
            ),
        );
        ui.add_space(14.0);
        let label = env.tr.t("cancel");
        if widgets::button(ui, env, ButtonStyle::Secondary, None, &label, true).clicked() {
            cancel = true;
        }
        if cancel {
            self.dups.cancel_search();
            self.dups.page = Page::Setup;
        }
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Results
    // -----------------------------------------------------------------------------------------------------------------

    fn dup_results(&mut self, ui: &mut Ui, env: &mut Env) {
        let pal = env.pal;
        let Some(mut outcome) = self.dups.outcome.take() else {
            return;
        };
        let now = ui.input(|i| i.time);
        let mut actions: Vec<ListAction> = Vec::new();
        let mut new_search = false;
        let mut details = false;
        let mut keep_all = None;
        egui::ScrollArea::vertical()
            .id_salt("dup-results")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(4.0);
                let results = &outcome.results;
                let n = results.sets().len() as u64;
                let free = results.recoverable();
                let headline = if n == 0 {
                    env.tr.t("dup-none-title")
                } else if free == 0 {
                    env.tr.t("dup-zero-title")
                } else {
                    env.tr
                        .ta("dup-headline", args!["size" => env.tr.size(free)])
                };
                let label = env.tr.t("dup-new-search");
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.set_max_width((ui.available_width() - 190.0).max(240.0));
                        title(ui, &pal, &headline, 28.0);
                        if n > 0 {
                            muted(
                                ui,
                                &pal,
                                &env.tr
                                    .ta("dup-subtitle", args!["n" => n, "count" => env.tr.int(n)]),
                            );
                        } else {
                            muted(ui, &pal, &env.tr.t("dup-none-text"));
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        let r = widgets::button(
                            ui,
                            env,
                            ButtonStyle::Secondary,
                            Some(Icon::Search),
                            &label,
                            true,
                        );
                        new_search = r.clicked();
                    });
                });
                if results.may_share() {
                    note_line(ui, &pal, &env.tr.t("dup-may-share"), true);
                }
                if self.info.cancelled {
                    note_line(ui, &pal, &env.tr.t("dup-partial-scan"), true);
                }
                if !outcome.left_out.is_empty() {
                    let line = left_out_line(env, &outcome.left_out);
                    let r = ui.link(line);
                    take_focus_back(ui.ctx(), self.dups.return_focus, Opener::LeftOut, &r);
                    if r.has_focus() {
                        widgets::focus_ring(ui.painter(), &pal, r.rect.expand2(vec2(3.0, 1.0)), 4);
                    }
                    details = r.clicked();
                }
                if n == 0 {
                    return;
                }
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(env.tr.t("dup-all-groups")).color(pal.text_muted));
                    for how in Keep::ALL {
                        let label = env.tr.t(keep_key(how));
                        if widgets::button(ui, env, ButtonStyle::Secondary, None, &label, true)
                            .clicked()
                        {
                            keep_all = Some(how);
                        }
                    }
                });
                ui.label(
                    RichText::new(env.tr.t("dup-by-date"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
                ui.add_space(8.0);
                self.dup_rows(ui, env, &outcome.results, &mut actions);
            });
        let results = &mut outcome.results;
        if let Some(how) = keep_all {
            results.keep_all(how);
        }
        for a in actions {
            match a {
                ListAction::Toggle(id, node) => {
                    if let Some(s) = results.by_id_mut(id)
                        && let Some(c) = s.copies.iter().position(|c| c.node == node)
                    {
                        s.toggle(c);
                    }
                }
                ListAction::Open(id, open) => {
                    if let Some(s) = results.by_id_mut(id) {
                        s.open = open;
                    }
                }
                ListAction::Keep(id, how) => {
                    if let Some(s) = results.by_id_mut(id) {
                        s.keep(how);
                    }
                }
                ListAction::Clear(id) => {
                    if let Some(s) = results.by_id_mut(id) {
                        s.clear();
                    }
                }
                ListAction::Reveal(path) => self.reveal(&path, env.tr, now),
                ListAction::Copy(path) => {
                    ui.ctx().copy_text(path.display().to_string());
                    self.toast = Some((env.tr.t("path-copied"), now + 2.0));
                }
            }
        }
        self.dups.outcome = Some(outcome);
        if new_search {
            self.dups.page = Page::Setup;
        }
        if details {
            self.dups.left_out_open = true;
        }
    }

    /// The virtualised list: only the rows in sight (and the one the keyboard is going to) are drawn.
    fn dup_rows(
        &mut self,
        ui: &mut Ui,
        env: &mut Env,
        results: &Results,
        actions: &mut Vec<ListAction>,
    ) {
        let rows = &results.figures().rows;
        let width = ui.available_width();
        let (all, _) =
            ui.allocate_exact_size(vec2(width, rows.len() as f32 * ROW_H), Sense::hover());
        let row_rect = |i: usize| {
            Rect::from_min_size(
                pos2(all.left(), all.top() + i as f32 * ROW_H),
                vec2(width, ROW_H),
            )
        };
        let clip = ui.clip_rect();
        let first = ((clip.top() - all.top()) / ROW_H).floor().max(0.0) as usize;
        let last = (((clip.bottom() - all.top()) / ROW_H).ceil().max(0.0) as usize).min(rows.len());
        let index =
            |k: Option<RowKey>| k.and_then(|k| rows.iter().position(|&r| row_key(results, r) == k));
        let target = index(self.dups.list.focus.take());
        let mut drawn: Vec<usize> = (first.min(last)..last).collect();
        for i in [target, index(self.dups.list.focused.take())]
            .into_iter()
            .flatten()
        {
            if !drawn.contains(&i) {
                drawn.push(i);
            }
        }
        drawn.sort_unstable();
        let mut focused = None;
        for i in drawn {
            let (s, c) = rows[i];
            let set = &results.sets()[s];
            let rect = row_rect(i);
            let id = egui::Id::unique(("dup-row", set.id, c.map(|c| set.copies[c].node)));
            let resp = match c {
                None => self.dup_group_row(ui, env, set, rect, id, actions),
                Some(c) => self.dup_copy_row(ui, env, set, c, rect, id, actions),
            };
            if target == Some(i) {
                resp.request_focus();
                ui.scroll_to_rect(rect, None);
            }
            if resp.gained_focus() {
                ui.scroll_to_rect(rect, None);
            }
            if resp.has_focus() {
                focused = Some((i, resp.id));
            }
        }
        let Some((from, focus_id)) = focused else {
            return;
        };
        self.dups.list.focused = Some(row_key(results, rows[from]));
        // Arrows move between rows, not between the widgets egui would pick.
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                focus_id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    ..Default::default()
                },
            );
        });
        let (s, c) = rows[from];
        let set = &results.sets()[s];
        let mut to = ui.input_mut(|i| key_target(i, from, rows.len()));
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowRight)) && c.is_none() {
            actions.push(ListAction::Open(set.id, true));
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowLeft)) {
            if c.is_none() {
                actions.push(ListAction::Open(set.id, false));
            } else {
                to = rows.iter().position(|&r| r == (s, None));
            }
        }
        if let Some(to) = to
            && to != from
        {
            self.dups.list.focus = Some(row_key(results, rows[to]));
            ui.ctx().request_repaint();
        }
    }

    fn dup_group_row(
        &mut self,
        ui: &mut Ui,
        env: &mut Env,
        set: &Set,
        rect: Rect,
        id: egui::Id,
        actions: &mut Vec<ListAction>,
    ) -> egui::Response {
        let pal = env.pal;
        let resp = ui.interact(rect, id, Sense::click());
        let copies = set.copies.len() as u64;
        let name = file_name(&set.copies[0].path);
        // Size on disk, like every other figure of the program.
        let each = set.copies[0].alloc;
        let detail = env.tr.ta(
            "dup-group-detail",
            args!["n" => copies, "count" => env.tr.int(copies), "size" => env.tr.size(each)],
        );
        let free = set.recoverable();
        // A sentence instead of a figure, drawn quieter.
        let none = free == 0;
        let figure = if set.nothing_because_of_links() {
            env.tr.t("dup-group-links")
        } else if none {
            env.tr.t("dup-group-none")
        } else {
            env.tr
                .ta("dup-group-upto", args!["size" => env.tr.size(free)])
        };
        let label = format!("{name}, {detail}, {figure}");
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label.clone()));
        let open = set.open;
        ui.ctx()
            .accesskit_node_builder(resp.id, |node| node.set_expanded(open));
        if resp.clicked() {
            actions.push(ListAction::Open(set.id, !open));
        }
        // The button of the helpers, on the right.
        let menu_label = env.tr.t("dup-keep-menu");
        let menu_w = ui
            .painter()
            .layout_no_wrap(
                menu_label.clone(),
                theme::font_semibold(14.0),
                Color32::PLACEHOLDER,
            )
            .size()
            .x
            + 24.0;
        let menu_rect = Rect::from_min_size(
            pos2(rect.right() - menu_w - 2.0, rect.center().y - 17.0),
            vec2(menu_w, 34.0),
        );
        let hovered = ui.rect_contains_pointer(rect);
        ui.painter().rect_filled(
            rect.shrink2(vec2(0.0, 1.0)),
            CornerRadius::same(8),
            if hovered {
                pal.surface_alt
            } else {
                pal.surface
            },
        );
        let cy = rect.center().y;
        chevron(
            ui.painter(),
            pos2(rect.left() + 16.0, cy),
            open,
            pal.text_muted,
        );
        let x = rect.left() + 32.0;
        let figure_right = menu_rect.left() - 12.0;
        let figure_galley = ui.painter().layout_no_wrap(
            figure.clone(),
            if none {
                FontId::proportional(12.0)
            } else {
                theme::font_semibold(14.0)
            },
            Color32::PLACEHOLDER,
        );
        let figure_left = figure_right - figure_galley.size().x;
        ui.painter().galley(
            pos2(figure_left, cy - figure_galley.size().y / 2.0),
            figure_galley,
            if none { pal.text_muted } else { pal.text },
        );
        let w = (figure_left - 12.0 - x).max(40.0);
        widgets::clipped_text(
            ui.painter(),
            pos2(x, cy - 9.0),
            Align2::LEFT_CENTER,
            &name,
            theme::font_semibold(14.0),
            pal.text,
            w,
        );
        widgets::clipped_text(
            ui.painter(),
            pos2(x, cy + 10.0),
            Align2::LEFT_CENTER,
            &detail,
            FontId::proportional(12.0),
            pal.text_muted,
            w,
        );
        if resp.has_focus() {
            widgets::focus_ring(ui.painter(), &pal, rect.shrink2(vec2(0.0, 1.0)), 8);
        }
        let mut menu_ui = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(menu_rect));
        let r = widgets::button(
            &mut menu_ui,
            env,
            ButtonStyle::Ghost,
            None,
            &menu_label,
            true,
        );
        egui::Popup::menu(&r).show(|ui| {
            for how in Keep::ALL {
                if ui.button(env.tr.t(keep_key(how))).clicked() {
                    actions.push(ListAction::Keep(set.id, how));
                }
            }
            ui.separator();
            if ui.button(env.tr.t("dup-clear")).clicked() {
                actions.push(ListAction::Clear(set.id));
            }
        });
        resp.on_hover_text(set.copies[0].path.display().to_string())
    }

    #[allow(clippy::too_many_arguments)]
    fn dup_copy_row(
        &mut self,
        ui: &mut Ui,
        env: &mut Env,
        set: &Set,
        i: usize,
        rect: Rect,
        id: egui::Id,
        actions: &mut Vec<ListAction>,
    ) -> egui::Response {
        let pal = env.pal;
        let c: &FileCopy = &set.copies[i];
        let blocked = set.blocked(i);
        let resp = ui.interact(rect, id, Sense::click());
        let name = file_name(&c.path);
        let folder = folder_of(&c.path);
        let date = if c.undated() {
            env.tr.t("dup-no-date")
        } else {
            let (y, m, d) = self.dups.source.date(unix_seconds(c.modified));
            env.tr.date(y, m, d)
        };
        let (status, why) = match blocked {
            Some(Blocked::LastCopy) => (env.tr.t("dup-stays"), env.tr.t("dup-stays-why")),
            Some(Blocked::InBasket) => (env.tr.t("details-in-basket"), env.tr.t("dup-basket-why")),
            Some(Blocked::Linked) => (env.tr.t("dup-linked"), env.tr.t("dup-linked-why")),
            None => (String::new(), String::new()),
        };
        let modified = if c.undated() {
            date.clone()
        } else {
            env.tr.ta("dup-modified", args!["detail" => date.clone()])
        };
        let mut label = format!("{name}, {folder}, {modified}");
        if !status.is_empty() {
            label = format!("{label}, {status}. {why}");
        }
        let ticked = c.ticked;
        resp.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::CheckBox,
                blocked.is_none(),
                ticked,
                label.clone(),
            )
        });
        if resp.clicked() {
            actions.push(ListAction::Toggle(set.id, c.node));
        }
        let hovered = ui.rect_contains_pointer(rect);
        if ticked {
            ui.painter().rect_filled(
                rect,
                CornerRadius::same(6),
                crate::multisel::mark_tint(&pal).gamma_multiply(0.45),
            );
        } else if hovered {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(6), pal.surface_alt);
        }
        ui.painter().hline(
            rect.x_range(),
            rect.bottom(),
            Stroke::new(1.0, pal.border.gamma_multiply(0.6)),
        );
        let cy = rect.center().y;
        let check = Rect::from_center_size(pos2(rect.left() + 40.0, cy), vec2(16.0, 16.0));
        if blocked.is_none() {
            crate::multisel::paint_checkbox(ui.painter(), env, check, ticked);
        } else {
            // A box that cannot be ticked: faint, and the reason is written on the right.
            ui.painter().rect_filled(
                check.shrink(0.75),
                CornerRadius::same(4),
                theme::mix(pal.track, pal.bg, 0.3),
            );
        }
        let copy_rect = Rect::from_min_size(pos2(rect.right() - 34.0, cy - 14.0), vec2(28.0, 28.0));
        let open_rect = copy_rect.translate(vec2(-32.0, 0.0));
        let date_right = open_rect.left() - 10.0;
        let date_left = date_right - 76.0;
        let x = rect.left() + 58.0;
        // The status has its own column only when there is one: names get the room otherwise.
        let status_w = if status.is_empty() {
            0.0
        } else {
            ui.painter()
                .layout_no_wrap(status.clone(), theme::font_semibold(12.0), pal.text)
                .size()
                .x
                + 16.0
        };
        let w = (date_left - 8.0 - x - status_w).max(40.0);
        // Elided in the middle, so that the extension stays in sight.
        let font = FontId::proportional(14.0);
        let shown = elide_middle(ui.painter(), &name, &font, w);
        ui.painter().text(
            pos2(x, cy - 9.0),
            Align2::LEFT_CENTER,
            shown,
            font,
            pal.text,
        );
        let small = FontId::proportional(12.0);
        let shown = elide_middle(ui.painter(), &folder, &small, w);
        ui.painter().text(
            pos2(x, cy + 10.0),
            Align2::LEFT_CENTER,
            shown,
            small.clone(),
            pal.text_muted,
        );
        if !status.is_empty() {
            ui.painter().text(
                pos2(date_left - 8.0, cy),
                Align2::RIGHT_CENTER,
                &status,
                theme::font_semibold(12.0),
                pal.text,
            );
        }
        ui.painter().text(
            pos2(date_right, cy),
            Align2::RIGHT_CENTER,
            &date,
            small,
            pal.text_muted,
        );
        if resp.has_focus() {
            widgets::focus_ring(ui.painter(), &pal, rect, 6);
        }
        let open_label = env.tr.t("menu-open-explorer");
        let open_label = if env.demo {
            format!("{open_label}: {}", env.tr.t("demo-unavailable"))
        } else {
            open_label
        };
        if row_button(
            ui,
            env,
            id.with("open"),
            open_rect,
            Icon::Open,
            &open_label,
            !env.demo,
        ) {
            actions.push(ListAction::Reveal(c.path.clone()));
        }
        let copy_label = env.tr.t("menu-copy-path");
        if row_button(
            ui,
            env,
            id.with("copy"),
            copy_rect,
            Icon::Copy,
            &copy_label,
            true,
        ) {
            actions.push(ListAction::Copy(c.path.clone()));
        }
        let mut hover = c.path.display().to_string();
        if !why.is_empty() {
            hover = format!("{hover}\n{why}");
        }
        resp.on_hover_text(hover)
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Action bar
    // -----------------------------------------------------------------------------------------------------------------

    /// Is there an action bar to show: results in sight.
    pub(crate) fn duplicates_has_bar(&self) -> bool {
        !self.dups.is_searching()
            && self.dups.page == Page::Results
            && self
                .dups
                .outcome
                .as_ref()
                .is_some_and(|o| !o.results.sets().is_empty())
    }

    /// The bar at the bottom: what is ticked and the way to the confirmation. The basket is another operation.
    pub(crate) fn duplicates_bar(&mut self, ui: &mut Ui, env: &mut Env) {
        let pal = env.pal;
        let (n, bytes) = self.dups.selection();
        let idle = matches!(self.dups.stage, Stage::Idle) && !self.flow.busy();
        let ctx = ui.ctx().clone();
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            env.icons.show(
                ui,
                Icon::Copy,
                22.0,
                if n > 0 { pal.accent } else { pal.text_muted },
            );
            let text = env.tr.ta(
                "dup-selected",
                args!["n" => n as u64, "count" => env.tr.int(n as u64), "size" => env.tr.size(bytes)],
            );
            let l = ui.label(RichText::new(&text).color(if n > 0 {
                pal.text
            } else {
                pal.text_muted
            }));
            l.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text.clone()));
            if env.dry_run {
                ui.label(
                    RichText::new(env.tr.t("dry-run-banner"))
                        .size(12.0)
                        .color(pal.review),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = env.tr.t("dup-send");
                let r =
                    widgets::button(ui, env, ButtonStyle::Primary, None, &label, n > 0 && idle);
                take_focus_back(&ctx, self.dups.return_focus, Opener::Send, &r);
                if r.clicked() {
                    self.dups
                        .start_approval(&ctx, env.backend, &self.flow.basket, false);
                }
                let label = env.tr.t("dup-clear");
                if widgets::button(ui, env, ButtonStyle::Ghost, None, &label, n > 0 && idle)
                    .clicked()
                {
                    self.dups.clear_selection();
                }
            });
        });
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Windows: left out, confirmation and progress
    // -----------------------------------------------------------------------------------------------------------------

    pub(crate) fn duplicates_modals(&mut self, ctx: &egui::Context, env: &mut Env) {
        if self.dups.left_out_open {
            self.left_out_window(ctx, env);
        }
        let mut accept = false;
        let mut back = false;
        let mut cancel_run = false;
        match &mut self.dups.stage {
            Stage::Approving { cancel, .. } => {
                let mut stop = false;
                approving_ui(ctx, env, &mut stop);
                if stop {
                    cancel.store(true, Ordering::SeqCst);
                }
            }
            Stage::Confirm(c) => confirm_ui(ctx, env, c, &mut accept, &mut back),
            Stage::Running(r) => running_ui(ctx, env, r, &mut cancel_run),
            _ => {}
        }
        if back {
            self.dups.stage = Stage::Idle;
            self.dups.focus_back(Opener::Send);
        }
        if cancel_run && let Stage::Running(r) = &mut self.dups.stage {
            r.progress.cancel();
            r.cancelled = true;
        }
        if accept {
            let vol = self.volume_ctx();
            let used = vol.volume.map(|(t, f)| t.saturating_sub(f));
            self.dups
                .execute(ctx, env.backend, &self.flow.basket, env.dry_run, vol, used);
        }
    }

    /// What the search did not look at, in full.
    fn left_out_window(&mut self, ctx: &egui::Context, env: &mut Env) {
        let pal = env.pal;
        let Some(outcome) = &self.dups.outcome else {
            self.dups.left_out_open = false;
            self.dups.left_out_lines.clear();
            return;
        };
        if self.dups.left_out_lines.is_empty() {
            self.dups.left_out_lines = left_out_details(env, &outcome.left_out, &self.tree);
        }
        let lines = &self.dups.left_out_lines;
        let mut close = false;
        let frame = egui::Frame::new()
            .fill(pal.surface)
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(28, 24));
        let modal = egui::Modal::new(egui::Id::unique("tesela-dup-left-out"))
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(560.0_f32.min(ctx.content_rect().width() - 96.0));
                title(ui, &pal, &env.tr.t("dup-left-title"), 22.0);
                ui.add_space(8.0);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .max_height(ctx.content_rect().height() - 230.0)
                    .show(ui, |ui| {
                        keyboard_scroll(ui);
                        rows_in_sight(ui, lines.len(), LINE_H, |ui, i| match &lines[i] {
                            LeftLine::Heading(text) => heading_line(ui, &pal, text),
                            LeftLine::Path(path) => path_line(ui, &pal, path, ""),
                            LeftLine::Gap => {}
                        });
                    });
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = env.tr.t("dup-close");
                    let r = widgets::button(ui, env, ButtonStyle::Secondary, None, &label, true);
                    close = r.clicked();
                    if ui.memory(|m| m.focused()).is_none() {
                        r.request_focus();
                    }
                });
                hold_vertical_arrows(ui);
            });
        if close || modal.should_close() {
            self.dups.left_out_open = false;
            self.dups.left_out_lines.clear();
            self.dups.focus_back(Opener::LeftOut);
        }
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Summary
    // -----------------------------------------------------------------------------------------------------------------

    /// The summary of a sending, over the whole window.
    pub(crate) fn duplicates_summary(&mut self, ui: &mut Ui, env: &mut Env) {
        let Stage::Summary(report) = &self.dups.stage else {
            return;
        };
        let pal = env.pal;
        let mut back = false;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(pal.bg)
                    .inner_margin(Margin::symmetric(64, 32)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        keyboard_scroll(ui);
                        back = summary_body(ui, env, report);
                    });
                hold_vertical_arrows(ui);
            });
        if back {
            self.dups.close_summary();
            self.dups.focus_back(Opener::Send);
        }
    }
}

/// The single line that says something was left out.
fn left_out_line(env: &Env, l: &LeftOut) -> String {
    let files = l.skipped_total();
    let folders = (l.project_folders.len() + l.rejected_roots.len() + l.partial_roots.len()) as u64
        + l.unlisted_folders;
    let n_files = || {
        env.tr.ta(
            "files-count",
            args!["n" => files, "count" => env.tr.int(files)],
        )
    };
    let n_folders = || {
        env.tr.ta(
            "dup-folders-count",
            args!["n" => folders, "count" => env.tr.int(folders)],
        )
    };
    match (files > 0, folders > 0) {
        (true, true) => env.tr.ta(
            "dup-left-both",
            args!["name" => n_files(), "detail" => n_folders()],
        ),
        (true, false) => env.tr.ta("dup-left-one", args!["name" => n_files()]),
        _ => env.tr.ta("dup-left-one", args!["name" => n_folders()]),
    }
}

fn skip_key(r: SkipReason) -> &'static str {
    match r {
        SkipReason::ChangedSinceScan => "dup-skip-changed-scan",
        SkipReason::ChangedWhileReading => "dup-skip-changed-reading",
        SkipReason::CouldNotOpen => "dup-skip-open",
        SkipReason::CouldNotRead => "dup-skip-read",
        SkipReason::Link => "dup-skip-link",
        SkipReason::System => "dup-skip-system",
        SkipReason::CloudOnly => "dup-skip-cloud",
        SkipReason::NoIdentity => "dup-skip-identity",
    }
}

fn rejection_key(r: RootRejection) -> &'static str {
    match r {
        RootRejection::Denied => "dup-root-denied",
        RootRejection::Link => "dup-root-link",
        RootRejection::Project => "dup-root-project",
        RootRejection::Unreadable => "dup-root-unreadable",
    }
}

/// A line of the detail of what was left out.
#[derive(Clone, Debug)]
pub(crate) enum LeftLine {
    Heading(String),
    Path(String),
    Gap,
}

/// Headings and paths of the detail, cloud-only files first.
fn left_out_details(env: &Env, l: &LeftOut, tree: &tesela_model::Tree) -> Vec<LeftLine> {
    let mut out = Vec::new();
    let mut section = |heading: String, ids: &[NodeId]| {
        out.push(LeftLine::Heading(heading));
        out.extend(ids.iter().map(|&id| LeftLine::Path(tree.path_lossy(id))));
        out.push(LeftLine::Gap);
    };
    let mut reasons = SkipReason::ALL;
    reasons.sort_by_key(|&r| r != SkipReason::CloudOnly);
    for r in reasons {
        let n = l.skipped[r as usize];
        if n > 0 {
            let args = args!["n" => n, "count" => env.tr.int(n)];
            section(env.tr.ta(skip_key(r), args), &[]);
        }
    }
    if !l.project_folders.is_empty() {
        section(env.tr.t("dup-left-projects"), &l.project_folders);
    }
    for &(id, why) in &l.rejected_roots {
        section(env.tr.t(rejection_key(why)), &[id]);
    }
    if !l.partial_roots.is_empty() {
        section(env.tr.t("dup-left-partial"), &l.partial_roots);
    }
    if l.unlisted_folders > 0 {
        let n = l.unlisted_folders;
        let args = args!["n" => n, "count" => env.tr.int(n)];
        section(env.tr.ta("dup-left-unlisted", args), &[]);
    }
    out
}

/// A heading that takes one row of a virtualised list; in full when hovered.
fn heading_line(ui: &mut Ui, pal: &Palette, text: &str) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), LINE_H), Sense::hover());
    widgets::clipped_text(
        ui.painter(),
        pos2(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        text,
        theme::font_semibold(14.0),
        pal.text,
        rect.width(),
    );
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text.to_string()));
    resp.on_hover_text(text);
}

/// One line with a path, elided in the middle, and something on the right.
fn path_line(ui: &mut Ui, pal: &Palette, path: &str, right: &str) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), LINE_H), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let font = FontId::proportional(13.0);
    let right_w = if right.is_empty() {
        0.0
    } else {
        let r = ui.painter().text(
            pos2(rect.right(), rect.center().y),
            Align2::RIGHT_CENTER,
            right,
            font.clone(),
            pal.text,
        );
        r.width() + 12.0
    };
    let shown = elide_middle(ui.painter(), path, &font, rect.width() - right_w);
    ui.painter().text(
        pos2(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        shown,
        font,
        pal.text_muted,
    );
    ui.painter().hline(
        rect.x_range(),
        rect.bottom(),
        Stroke::new(1.0, pal.border.gamma_multiply(0.6)),
    );
    let label = format!("{path} {right}");
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, label.clone()));
    resp.on_hover_text(path);
}

fn section_header(ui: &mut Ui, env: &mut Env, icon: Icon, text: &str, size: &str) {
    let pal = env.pal;
    ui.horizontal(|ui| {
        env.icons.show(ui, icon, 18.0, pal.text);
        ui.label(
            RichText::new(text)
                .font(theme::font_semibold(15.0))
                .color(pal.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(size)
                    .font(theme::font_semibold(15.0))
                    .color(pal.text),
            );
        });
    });
}

fn approving_ui(ctx: &egui::Context, env: &mut Env, cancel: &mut bool) {
    let modal = egui::Modal::new(egui::Id::unique("tesela-dup-approving")).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.horizontal(|ui| {
            widgets::busy(ui, env.animate, 18.0, env.pal.accent);
            ui.label(env.tr.t("approve-title"));
        });
        ui.add_space(8.0);
        let label = env.tr.t("cancel");
        let r = widgets::button(ui, env, ButtonStyle::Secondary, None, &label, true);
        if ui.memory(|m| m.focused()).is_none() {
            r.request_focus();
        }
        if r.clicked() {
            *cancel = true;
        }
    });
    if modal.should_close() {
        *cancel = true;
    }
}

/// Why a copy was not sent, in words.
fn reason_text(env: &Env, r: DupReason) -> String {
    let key = match r {
        DupReason::NoKeptCopy => "dup-why-no-kept",
        DupReason::RepeatedIdentity => "dup-why-repeated",
        DupReason::KeptInBasket => "dup-why-kept-basket",
        DupReason::OtherVolume => "dup-why-volume",
        DupReason::KeptUnavailable => "dup-why-kept-unavailable",
        DupReason::InRecycleBin => "dup-why-in-bin",
        DupReason::Missing => "dup-why-missing",
        DupReason::AccessDenied => "dup-why-denied",
        DupReason::InUse => "dup-why-in-use",
        DupReason::Changed => "dup-why-changed",
        DupReason::DifferentContents => "dup-why-different",
        DupReason::HardLinked => "dup-linked-why",
        DupReason::NamedStream => "dup-why-stream",
        DupReason::StreamsUnknown => "dup-why-streams-unknown",
        DupReason::CloudOnly => "dup-why-cloud",
        DupReason::Directory => "dup-why-directory",
        DupReason::Reparse => "dup-why-link",
        DupReason::NoIdentity => "dup-why-identity",
        DupReason::NotLocal => "dup-why-not-local",
        DupReason::Protected => "dup-why-protected",
        DupReason::DoesNotFit(u) => unfit_reason_key(u),
        DupReason::NoRoom => "dup-why-no-room",
        DupReason::Cancelled => "dup-why-cancelled",
        DupReason::Stopped => "dup-why-stopped",
        DupReason::ShellRefused => "dup-why-refused",
        DupReason::Failed(code) => {
            return env
                .tr
                .ta("dup-why-failed", args!["code" => format!("{code}")]);
        }
    };
    env.tr.t(key)
}

fn confirm_ui(
    ctx: &egui::Context,
    env: &mut Env,
    c: &mut Confirm,
    accept: &mut bool,
    back: &mut bool,
) {
    let pal = env.pal;
    let approval = c.approval.clone();
    let p = approval.preview();
    let dry = env.dry_run;
    let frame = egui::Frame::new()
        .fill(pal.surface)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::ZERO);
    let modal = egui::Modal::new(egui::Id::unique("tesela-dup-confirm"))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(640.0_f32.min(ctx.content_rect().width() - 48.0));
            ui.set_max_height(ctx.content_rect().height() - 80.0);
            egui::ScrollArea::vertical()
                .auto_shrink([false, true])
                .max_height(ctx.content_rect().height() - 190.0)
                .show(ui, |ui| {
                    keyboard_scroll(ui);
                    egui::Frame::new()
                        .inner_margin(Margin::symmetric(28, 24))
                        .show(ui, |ui| confirm_body(ui, env, p, c));
                });
            egui::Frame::new()
                .fill(pal.bg)
                .corner_radius(CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: 12,
                    se: 12,
                })
                .inner_margin(Margin::symmetric(28, 16))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if p.items.len() > LARGEST {
                            let see = env.tr.t(if c.show_all {
                                "confirm-hide-all"
                            } else {
                                "confirm-see-all"
                            });
                            if ui.link(see).clicked() {
                                c.show_all = !c.show_all;
                            }
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let label = env.tr.t(if dry { "dup-go-dry" } else { "dup-go" });
                            let r = widgets::button(
                                ui,
                                env,
                                ButtonStyle::Primary,
                                Some(Icon::ShieldCheckmark),
                                &label,
                                !p.items.is_empty(),
                            );
                            *accept = r.clicked();
                            let label = env.tr.t("cancel");
                            let rc = widgets::button(
                                ui,
                                env,
                                ButtonStyle::Secondary,
                                None,
                                &label,
                                true,
                            );
                            if !c.focused {
                                // Focus starts on "Cancel": pressing Enter alone never sends anything.
                                rc.request_focus();
                                c.focused = true;
                            }
                            if rc.clicked() {
                                *back = true;
                            }
                        });
                    });
                });
            hold_vertical_arrows(ui);
        });
    if modal.should_close() {
        *back = true;
    }
}

fn confirm_body(ui: &mut Ui, env: &mut Env, p: &DupPreview, c: &Confirm) {
    let pal = env.pal;
    let dry = env.dry_run;
    let said = |real: &'static str, simulated: &'static str| if dry { simulated } else { real };
    title(
        ui,
        &pal,
        &env.tr.t(said("dup-confirm-title", "dup-confirm-title-dry")),
        24.0,
    );
    let n = p.items.len() as u64;
    let groups = p.groups as u64;
    muted(
        ui,
        &pal,
        &env.tr.ta(
            "dup-confirm-subtitle",
            args![
                "n" => n,
                "count" => env.tr.int(n),
                "done" => groups,
                "total" => env.tr.int(groups),
                "size" => env.tr.size(c.sums.bytes)
            ],
        ),
    );
    ui.add_space(6.0);
    let kept = env.tr.t(said("dup-confirm-kept", "dup-confirm-kept-dry"));
    ui.add(egui::Label::new(RichText::new(kept).color(pal.text)).wrap());
    if env.dry_run {
        ui.add_space(6.0);
        note_line(ui, &pal, &env.tr.t("confirm-dry-banner"), true);
    }
    if c.reconfirm {
        ui.add_space(6.0);
        note_line(ui, &pal, &env.tr.t("dup-reconfirm"), true);
    }
    ui.add_space(14.0);
    if !p.items.is_empty() {
        section_header(
            ui,
            env,
            Icon::Delete,
            &env.tr
                .t(said("confirm-group-recycle", "dup-confirm-group-dry")),
            &env.tr.size(c.sums.bytes),
        );
        ui.add_space(4.0);
        let order = &c.sums.order;
        let shown = if c.show_all {
            order.len()
        } else {
            order.len().min(LARGEST)
        };
        rows_in_sight(ui, shown, LINE_H, |ui, i| {
            let item = &p.items[order[i]];
            path_line(
                ui,
                &pal,
                &item.path.display().to_string(),
                &env.tr.size(item.bytes),
            );
        });
        if shown < order.len() {
            let more = (order.len() - shown) as u64;
            muted(
                ui,
                &pal,
                &env.tr.ta(
                    "confirm-more",
                    args!["n" => more, "count" => env.tr.int(more)],
                ),
            );
        }
        let cloud = c.sums.cloud;
        if cloud > 0 {
            ui.add_space(6.0);
            note_line(
                ui,
                &pal,
                &env.tr.ta(
                    "dup-confirm-cloud",
                    args!["n" => cloud, "count" => env.tr.int(cloud)],
                ),
                true,
            );
        }
        ui.add_space(16.0);
    }
    if !p.unfit.is_empty() {
        section_header(
            ui,
            env,
            Icon::Warning,
            &env.tr.t("confirm-group-kept"),
            &env.tr.size(c.sums.unfit_bytes),
        );
        ui.add_space(4.0);
        rows_in_sight(ui, p.unfit.len(), LINE_H, |ui, i| {
            let u = &p.unfit[i];
            path_line(
                ui,
                &pal,
                &u.path.display().to_string(),
                &env.tr.t(unfit_reason_key(u.reason)),
            );
        });
        ui.add_space(16.0);
    }
    if !p.rejected.is_empty() {
        let n = p.rejected.len() as u64;
        section_header(
            ui,
            env,
            Icon::Info,
            &env.tr.ta(
                "dup-confirm-rejected",
                args!["n" => n, "count" => env.tr.int(n)],
            ),
            "",
        );
        ui.add_space(4.0);
        rows_in_sight(ui, p.rejected.len(), REJECTED_H, |ui, i| {
            let r = &p.rejected[i];
            let mut why = reason_text(env, r.reason);
            if let Some(k) = r.kept_problem {
                why = format!("{why}: {}", reason_text(env, k));
            }
            path_line(ui, &pal, &r.path.display().to_string(), "");
            let (rect, resp) =
                ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
            widgets::clipped_text(
                ui.painter(),
                pos2(rect.left(), rect.center().y),
                Align2::LEFT_CENTER,
                &why,
                FontId::proportional(12.0),
                pal.text_muted,
                rect.width(),
            );
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, why.clone()));
            resp.on_hover_text(&why);
        });
    }
}

fn running_ui(ctx: &egui::Context, env: &mut Env, r: &mut Running, cancel: &mut bool) {
    let pal = env.pal;
    let frame = egui::Frame::new()
        .fill(pal.surface)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(28, 24));
    egui::Modal::new(egui::Id::unique("tesela-dup-running"))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(520.0_f32.min(ctx.content_rect().width() - 96.0));
            title(
                ui,
                &pal,
                &env.tr.t(if r.dry {
                    "run-title-dry"
                } else {
                    "dup-run-title"
                }),
                22.0,
            );
            ui.add_space(10.0);
            let phase = match r.progress.phase() {
                Phase::Preparing => "run-phase-preparing",
                Phase::Verifying | Phase::Done => "run-phase-verify",
                _ if r.dry => "dup-run-phase-dry",
                _ => "dup-run-phase",
            };
            ui.horizontal(|ui| {
                widgets::busy(ui, env.animate, 18.0, pal.accent);
                ui.label(RichText::new(env.tr.t(phase)).color(pal.text));
            });
            ui.add_space(6.0);
            let to_read = r.progress.bytes_to_hash.load(Ordering::Relaxed);
            let read = r.progress.bytes_hashed.load(Ordering::Relaxed).min(to_read);
            let total = r.progress.items_total.load(Ordering::Relaxed);
            let done = r.progress.items_done.load(Ordering::Relaxed).min(total);
            let frac = if to_read == 0 {
                0.0
            } else {
                (read as f64 / to_read as f64) as f32
            };
            widgets::progress_bar(ui, &pal, frac, pal.accent, 8.0, false, None);
            ui.add_space(4.0);
            muted(
                ui,
                &pal,
                &env.tr.ta(
                    "dup-run-read",
                    args!["done" => env.tr.size(read), "total" => env.tr.size(to_read)],
                ),
            );
            muted(
                ui,
                &pal,
                &env.tr.ta(
                    "dup-run-copies",
                    args!["done" => env.tr.int(done as u64), "total" => env.tr.int(total as u64)],
                ),
            );
            if r.cancelled {
                ui.add_space(6.0);
                note_line(ui, &pal, &env.tr.t("run-cancelling"), true);
            }
            if r.close_blocked {
                ui.add_space(6.0);
                let key = if r.dry {
                    "dup-close-blocked-dry"
                } else {
                    "dup-close-blocked"
                };
                note_line(ui, &pal, &env.tr.t(key), true);
            }
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = env.tr.t("cancel");
                let enabled = !r.cancelled;
                if widgets::button(ui, env, ButtonStyle::Secondary, None, &label, enabled).clicked()
                {
                    *cancel = true;
                }
            });
        });
}

/// The warnings of a sending, in the order the cleaning summary gives them.
pub(crate) fn warning_lines(env: &Env, r: &DupReport) -> Vec<String> {
    let tr = env.tr;
    let n = |k: &str, n: u64| tr.ta(k, args!["n" => n, "count" => tr.int(n)]);
    let mut v = Vec::new();
    if r.cancelled {
        v.push(tr.t(if r.dry_run {
            "dup-sum-cancelled-dry"
        } else if r.recycled > 0 || r.recycled_other > 0 {
            "dup-sum-cancelled"
        } else {
            "dup-sum-cancelled-none"
        }));
    }
    if r.log_failed {
        v.push(tr.t("dup-sum-log-failed"));
    }
    if r.log_truncated {
        v.push(tr.t("dup-sum-log-truncated"));
    }
    if r.deleted_unexpectedly > 0 {
        v.push(n("dup-sum-unexpected", r.deleted_unexpectedly));
    }
    if let Some(code) = r.shell_error {
        v.push(tr.ta(
            "sum-shell-error",
            args!["code" => format!("{:08X}", code as u32)],
        ));
    }
    if r.recycle_stopped {
        let key = match r.stop_reason {
            Some(StopReason::Unverified) => "sum-recycle-stopped-unverified",
            Some(StopReason::Changed) => "sum-recycle-stopped-changed",
            Some(StopReason::ShellDeclined) => "sum-recycle-stopped-declined",
            _ => "sum-recycle-stopped",
        };
        let stopped = r
            .copies
            .iter()
            .filter(|c| c.status == DupStatus::NotSent(DupReason::Stopped))
            .count() as u64;
        v.push(n(key, stopped));
    }
    if r.recycled_other > 0 {
        v.push(n("sum-recycled-other", r.recycled_other));
    }
    if r.unverified > 0 {
        v.push(n("sum-unverified", r.unverified));
    }
    v
}

/// The heading of a summary: it only says that something was sent when something was.
pub(crate) fn summary_head_key(r: &DupReport) -> &'static str {
    match (r.dry_run, r.recycled) {
        (true, 0) => "dup-sum-dry-none",
        (true, _) => "dup-sum-dry",
        (false, 0) if r.deleted_unexpectedly + r.recycled_other + r.unverified > 0 => {
            "dup-sum-unconfirmed"
        }
        (false, 0) => "dup-sum-none",
        (false, _) => "dup-sum-head",
    }
}

/// Copies not sent, counted by reason, in the order the reasons first appear.
pub(crate) fn not_sent_by_reason(r: &DupReport) -> Vec<(DupReason, u64)> {
    let mut out: Vec<(DupReason, u64)> = Vec::new();
    for c in &r.copies {
        if let DupStatus::NotSent(why) = c.status {
            match out.iter_mut().find(|(w, _)| *w == why) {
                Some((_, n)) => *n += 1,
                None => out.push((why, 1)),
            }
        }
    }
    out
}

/// The body of the summary. Returns true when "back" is pressed.
fn summary_body(ui: &mut Ui, env: &mut Env, r: &DupReport) -> bool {
    let pal = env.pal;
    let mut back = false;
    ui.vertical_centered(|ui| {
        ui.add_space(12.0);
        let (rect, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
        let clean = r.recycled > 0 && warning_lines(env, r).is_empty() && r.not_sent == 0;
        let (icon, color) = if clean {
            (Icon::Checkmark, pal.safe)
        } else if r.recycled > 0 {
            (Icon::Info, pal.text_muted)
        } else {
            (Icon::Warning, pal.review)
        };
        ui.painter()
            .circle_filled(rect.center(), 28.0, theme::mix(color, pal.bg, 0.82));
        env.icons.paint(
            ui.painter(),
            Rect::from_center_size(rect.center(), vec2(28.0, 28.0)),
            icon,
            color,
        );
        ui.add_space(6.0);
        let head = env.tr.t(summary_head_key(r));
        ui.label(RichText::new(&head).size(15.0).color(pal.text_muted));
        let big = env.tr.ta(
            "dup-sum-copies",
            args!["n" => r.recycled, "count" => env.tr.int(r.recycled), "size" => env.tr.size(r.recycled_bytes)],
        );
        title(ui, &pal, &big, 32.0);
        if !r.dry_run && r.recycled > 0 {
            ui.add_space(4.0);
            muted(ui, &pal, &env.tr.t("dup-sum-freed"));
        }
        ui.add_space(18.0);
        let width = 640.0_f32.min(ui.available_width());
        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
            let line = |ui: &mut Ui, env: &mut Env, icon: Icon, color: Color32, text: &str| {
                ui.horizontal_top(|ui| {
                    env.icons.show(ui, icon, 16.0, color);
                    ui.add(egui::Label::new(RichText::new(text).color(pal.text)).wrap());
                });
                ui.add_space(4.0);
            };
            for text in warning_lines(env, r) {
                line(ui, env, Icon::Warning, pal.review, &text);
            }
            let kept = not_sent_by_reason(r);
            if !kept.is_empty() {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(env.tr.t("dup-sum-not-sent"))
                        .font(theme::font_semibold(15.0))
                        .color(pal.text),
                );
                ui.add_space(2.0);
                for (why, n) in kept {
                    let text = env.tr.ta(
                        "dup-sum-reason",
                        args!["count" => env.tr.int(n), "detail" => reason_text(env, why)],
                    );
                    line(ui, env, Icon::Info, pal.text_muted, &text);
                }
            }
        });
        ui.add_space(18.0);
        let open = env.tr.t("sum-open-bin");
        let again = env.tr.t("dup-sum-back");
        ui.horizontal(|ui| {
            // The main button is taller: with its height set first, both are centred on one line.
            ui.set_min_height(40.0);
            ui.spacing_mut().item_spacing.x = 10.0;
            let measure = |ui: &Ui, t: &str| {
                ui.painter()
                    .layout_no_wrap(t.to_string(), theme::font_semibold(14.0), Color32::PLACEHOLDER)
                    .size()
                    .x
                    + 24.0
            };
            let total = measure(ui, &open) + measure(ui, &again) + 10.0;
            ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
            if r.recycled > 0 && !r.dry_run {
                let resp = widgets::button(
                    ui,
                    env,
                    ButtonStyle::Secondary,
                    None,
                    &open,
                    !env.demo,
                );
                if env.demo {
                    resp.on_hover_text(env.tr.t("demo-unavailable"));
                } else if resp.clicked() {
                    crate::platform::open_recycle_bin();
                }
            }
            back = widgets::button(ui, env, ButtonStyle::Primary, None, &again, true).clicked();
        });
    });
    back
}
