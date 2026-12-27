//! The duplicates screen over the demo: setup, search, ticking, keyboard, accessibility, confirmation, summary, the
//! basket and both languages. The search and the sending are the SIMULATED ones: nothing is read from the disk.

use super::*;
use crate::app::DupStart;
use crate::dups::flow::{Page, Stage};
use crate::dups::select::Set;
use egui::accesskit::Toggled;

fn dup_opts(start: DupStart) -> Options {
    opts(StartScreen::Duplicates(start))
}

/// Steps until `done`, for what a thread has to finish.
fn wait(h: &mut Harness<'static, App>, done: impl Fn(&crate::explore::Explore) -> bool) {
    for _ in 0..300 {
        h.run_steps(2);
        if done(explore(h)) {
            h.run_steps(6);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("timed out");
}

fn results<'a>(h: &'a Harness<'static, App>) -> &'a [Set] {
    explore(h)
        .dups
        .outcome
        .as_ref()
        .expect("results")
        .results
        .sets()
}

fn name_of(path: &std::path::Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// The start of the accessible name of copy `i` of group `s`: its name and folder.
fn row_label(h: &Harness<'static, App>, s: usize, i: usize) -> String {
    let p = &results(h)[s].copies[i].path;
    format!("{}, {},", name_of(p), p.parent().unwrap().display())
}

fn click(h: &mut Harness<'static, App>, label: &str) {
    h.get_by_label(label).click();
    h.run_steps(4);
}

/// From the setup, searches and waits for the results.
fn searched(o: Options) -> Harness<'static, App> {
    let mut h = harness(o);
    click(&mut h, "Buscar duplicados");
    wait(&mut h, |e| !e.dups.is_searching());
    assert_eq!(explore(&h).dups.page, Page::Results);
    h
}

#[test]
fn the_sidebar_opens_a_setup_with_the_users_folders_ticked() {
    let mut h = harness(opts(user_folder()));
    click(&mut h, "Duplicados");
    assert_eq!(explore(&h).view, View::Duplicates);
    h.get_by_label("Buscar archivos repetidos");
    for folder in ["Descargas", "Documentos", "Imágenes", "Vídeos", "Música"] {
        let label = format!("{folder}, ");
        let row = h.get_by_label_contains(&label);
        assert_eq!(
            row.accesskit_node().toggled(),
            Some(Toggled::True),
            "{folder}"
        );
    }
    // The folder open in the map, unticked.
    let extra_label = format!("{}, C:\\", crate::demo::USER);
    let extra = h.get_by_label_contains(&extra_label);
    assert_eq!(extra.accesskit_node().toggled(), Some(Toggled::False));
    // No details panel, no selection bar and no basket bar.
    assert!(h.query_by_label("Limpiar 0 B").is_none());
    assert!(h.query_by_label("Seleccionar").is_none());
    assert!(!explore(&h).duplicates_has_bar());

    // Without a folder there is nothing to search.
    for folder in ["Descargas", "Documentos", "Imágenes", "Vídeos", "Música"] {
        h.get_by_label_contains(&format!("{folder}, ")).click();
        h.run_steps(2);
    }
    let search = h.get_by_label("Buscar duplicados");
    assert!(search.accesskit_node().is_disabled());
}

#[test]
fn nothing_starts_ticked_and_the_last_copy_cannot_be_ticked() {
    let mut h = searched(dup_opts(DupStart::Setup));
    assert_eq!(explore(&h).dups.selection(), (0, 0));
    h.get_by_label_contains("Hasta ");
    let send = h.get_by_label("Enviar a la Papelera…");
    assert!(send.accesskit_node().is_disabled());
    let (first, second) = (row_label(&h, 0, 0), row_label(&h, 0, 1));
    assert_eq!(results(&h)[0].copies.len(), 2);
    let row = h.get_by_label_contains(&first);
    assert_eq!(row.accesskit_node().toggled(), Some(Toggled::False));
    row.click();
    h.run_steps(4);
    assert_eq!(explore(&h).dups.selection().0, 1);
    let row = h.get_by_label_contains(&first);
    assert_eq!(row.accesskit_node().toggled(), Some(Toggled::True));
    // The other one stays, says so, and cannot be ticked.
    let last = h.get_by_label_contains(&second);
    assert!(last.accesskit_node().is_disabled());
    assert!(
        last.accesskit_node()
            .label()
            .is_some_and(|l| l.contains("Se conserva"))
    );
    last.click();
    h.run_steps(4);
    assert_eq!(explore(&h).dups.selection().0, 1);
    click(&mut h, "Quitar selección");
    assert_eq!(explore(&h).dups.selection(), (0, 0));
    // The helpers leave one copy of every group.
    click(&mut h, "Conservar la más antigua");
    assert!(explore(&h).dups.selection().0 >= results(&h).len());
    assert!(
        results(&h)
            .iter()
            .all(|s| s.copies.iter().any(|c| !c.ticked))
    );
}

#[test]
fn the_rows_work_with_the_keyboard() {
    let mut h = harness(dup_opts(DupStart::Results));
    // Nothing ticked, so that either copy can be.
    click(&mut h, "Quitar selección");
    let (first, second) = (row_label(&h, 0, 0), row_label(&h, 0, 1));
    h.get_by_label_contains(&first).focus();
    h.run_steps(3);
    let row = h.get_by_label_contains(&first);
    assert!(row.is_focused());
    assert!(focus_ring_around(&h, row.rect()), "a 2 px ring on the row");
    h.key_press(Key::ArrowDown);
    h.run_steps(4);
    assert!(h.get_by_label_contains(&second).is_focused());
    // Space ticks and unticks.
    let ticked = results(&h)[0].copies[1].ticked;
    h.key_press(Key::Space);
    h.run_steps(4);
    assert_eq!(results(&h)[0].copies[1].ticked, !ticked);
    // Left goes to the group, Left again collapses it and Right opens it.
    h.key_press(Key::ArrowLeft);
    h.run_steps(4);
    assert!(results(&h)[0].open);
    h.key_press(Key::ArrowLeft);
    h.run_steps(4);
    assert!(!results(&h)[0].open);
    assert!(h.query_by_label_contains(&first).is_none());
    h.key_press(Key::ArrowRight);
    h.run_steps(4);
    assert!(results(&h)[0].open);
    // To the end of the list, which is far below: the row is drawn and focused.
    h.key_press(Key::End);
    h.run_steps(8);
    let last = results(&h).len() - 1;
    let label = row_label(&h, last, results(&h)[last].copies.len() - 1);
    assert!(h.get_by_label_contains(&label).is_focused());
    h.key_press(Key::Home);
    h.run_steps(8);
    h.key_press(Key::Enter);
    h.run_steps(4);
    assert!(!results(&h)[0].open, "Enter on a group collapses it");
}

#[test]
fn confirm_cancel_send_and_back_to_the_results() {
    let mut h = harness(dup_opts(DupStart::Results));
    let copies =
        |h: &Harness<'static, App>| results(h).iter().map(|s| s.copies.len()).sum::<usize>();
    let before = copies(&h);
    click(&mut h, "Conservar la de ruta más corta");
    let (n, _) = explore(&h).dups.selection();
    click(&mut h, "Enviar a la Papelera…");
    wait(&mut h, |e| matches!(e.dups.stage, Stage::Confirm(_)));
    h.get_by_label("Revisar antes de enviar");
    h.get_by_label_contains("al menos una copia");
    assert!(
        h.get_by_label("Cancelar").is_focused(),
        "never send on Enter"
    );
    // Keys do not reach the screen behind.
    h.key_press(Key::F5);
    h.run_steps(3);
    assert!(matches!(explore(&h).dups.stage, Stage::Confirm(_)));
    h.key_press(Key::Escape);
    h.run_steps(4);
    assert!(matches!(explore(&h).dups.stage, Stage::Idle));
    assert_eq!(explore(&h).dups.selection().0, n);

    click(&mut h, "Enviar a la Papelera…");
    wait(&mut h, |e| matches!(e.dups.stage, Stage::Confirm(_)));
    let used = explore(&h).view().alloc(0);
    click(&mut h, "Enviar a la Papelera");
    wait(&mut h, |e| e.dups.in_summary());
    h.get_by_label_contains("copias · ");
    let bin = h.get_by_label("Abrir la Papelera");
    assert!(bin.accesskit_node().is_disabled(), "not in the demo");
    // The tree no longer counts them.
    assert!(explore(&h).view().alloc(0) < used);
    click(&mut h, "Volver a los duplicados");
    assert_eq!(explore(&h).view, View::Duplicates);
    assert!(results(&h).iter().all(|s| s.copies.len() > 1));
    assert!(copies(&h) < before);
    assert_eq!(explore(&h).dups.selection(), (0, 0));
    // The send button could not take the focus back (nothing ticked): it does not steal it later.
    let left = results(&h);
    let (s, i) = (0..left.len())
        .flat_map(|s| (0..left[s].copies.len()).map(move |i| (s, i)))
        .find(|&(s, i)| left[s].blocked(i).is_none())
        .expect("a copy that can still be ticked");
    let row = row_label(&h, s, i);
    h.get_by_label_contains(&row).focus();
    h.run_steps(3);
    h.key_press(Key::Space);
    h.run_steps(8);
    assert_eq!(explore(&h).dups.selection().0, 1);
    assert!(h.get_by_label_contains(&row).is_focused());
}

#[test]
fn closing_and_going_home_wait_for_a_sending_to_end() {
    let mut o = dup_opts(DupStart::Confirm);
    o.backend = Some(crate::app::BackendRef(std::sync::Arc::new(
        crate::demo_backend::DemoBackend::new(std::time::Duration::from_millis(600)),
    )));
    let mut h = harness(o);
    assert!(!h.state_mut().ui_mut().guard_close(true));
    click(&mut h, "Enviar a la Papelera");
    assert!(explore(&h).dups.is_running());
    assert!(!explore(&h).can_go_home());
    assert!(h.state_mut().ui_mut().guard_close(true));
    h.run_steps(3);
    h.get_by_label("Enviando a la Papelera…");
    h.get_by_label_contains("Espera a que termine");
    wait(&mut h, |e| e.dups.in_summary());
    assert!(explore(&h).can_go_home());
}

#[test]
fn a_copy_in_the_basket_says_so_and_cleaning_it_removes_it_from_the_results() {
    let mut h = harness(dup_opts(DupStart::Results));
    // Two groups only: covering a copy moves its group down, and it has to stay in sight.
    let two: Vec<std::path::PathBuf> = results(&h)[..2]
        .iter()
        .flat_map(|s| s.copies.iter().map(|c| c.path.clone()))
        .collect();
    let ex = h.state_mut().ui_mut().explore_mut().unwrap();
    let outcome = ex.dups.outcome.as_mut().unwrap();
    outcome.results.remove(|c| !two.contains(&c.path));
    h.run_steps(4);
    let groups = results(&h).len();
    let path = results(&h)[0].copies[0].path.clone();
    assert_eq!(results(&h)[0].copies.len(), 2);
    let label = row_label(&h, 0, 0);
    let backend = test_backend();
    {
        let ex = h.state_mut().ui_mut().explore_mut().unwrap();
        let prot = ex.protection.clone();
        ex.flow.basket.add_path(path.clone(), &prot);
    }
    h.run_steps(4);
    let row = h.get_by_label_contains(&label);
    assert!(row.accesskit_node().is_disabled());
    assert!(
        row.accesskit_node()
            .label()
            .is_some_and(|l| l.contains("En la cesta"))
    );
    assert_eq!(explore(&h).dups.selection().0, 0, "its tick is gone too");
    {
        let ex = h.state_mut().ui_mut().explore_mut().unwrap();
        let vol = ex.volume_ctx();
        ex.flow.run_now(&backend, vol, false);
    }
    h.run_steps(4);
    assert!(
        results(&h)
            .iter()
            .flat_map(|s| &s.copies)
            .all(|c| c.path != path)
    );
    // Its group had two copies: it is gone.
    assert_eq!(results(&h).len(), groups - 1);
}

#[test]
fn find_duplicates_here_from_the_context_menu() {
    let mut h = harness(opts(list_start()));
    let row = h.get_by_label_contains("Documentos, ");
    row.click_secondary();
    h.run_steps(4);
    click(&mut h, "Buscar duplicados aquí");
    assert_eq!(explore(&h).view, View::Duplicates);
    for (folder, on) in [("Documentos", Toggled::True), ("Música", Toggled::False)] {
        let label = format!("{folder}, ");
        let row = h.get_by_label_contains(&label);
        assert_eq!(row.accesskit_node().toggled(), Some(on), "{folder}");
    }
}

#[test]
fn a_search_shows_in_the_sidebar_and_can_be_cancelled() {
    let mut h = harness(dup_opts(DupStart::Setup));
    h.state_mut().ui_mut().explore_mut().unwrap().dups.source =
        std::sync::Arc::new(crate::dups::source::DemoSource {
            delay: std::time::Duration::from_secs(3),
            own: None,
        });
    click(&mut h, "Buscar duplicados");
    h.get_by_label("Buscando duplicados…");
    // Another view meanwhile: the search goes on.
    click(&mut h, "Mapa");
    assert!(explore(&h).dups.is_searching());
    click(&mut h, "Duplicados");
    click(&mut h, "Cancelar");
    assert!(!explore(&h).dups.is_searching());
    h.get_by_label("Buscar archivos repetidos");
}

#[test]
fn english_and_the_smallest_window() {
    for (lang, texts) in [
        (
            LangPref::Es,
            [
                "Hasta ",
                "Nueva búsqueda",
                "Conservar la más antigua",
                "Enviar a la Papelera…",
                "Quitar selección",
            ],
        ),
        (
            LangPref::En,
            [
                "Up to ",
                "New search",
                "Keep the oldest",
                "Send to the Recycle Bin…",
                "Clear selection",
            ],
        ),
    ] {
        let mut o = dup_opts(DupStart::Results);
        o.settings.language = lang;
        let mut h = harness_sized(o, vec2(960.0, 600.0));
        h.run_steps(4);
        let rects: Vec<egui::Rect> = texts
            .iter()
            .map(|t| h.get_by_label_contains(t).rect())
            .collect();
        for (i, a) in rects.iter().enumerate() {
            assert!(
                a.left() >= 0.0 && a.right() <= 960.5 && a.bottom() <= 600.0,
                "{lang:?}: {} out of the window: {a:?}",
                texts[i]
            );
            for (j, b) in rects.iter().enumerate().skip(i + 1) {
                assert!(
                    !a.intersects(*b),
                    "{lang:?}: {} on top of {}",
                    texts[i],
                    texts[j]
                );
            }
        }
    }
}

#[test]
fn the_demo_searches_the_synthetic_tree_only() {
    let h = harness(dup_opts(DupStart::Results));
    let ex = explore(&h);
    // Every file found is a node of the tree in memory, under the demo user's folder.
    let me = format!("{}Users\\{}", crate::demo::root_name(), crate::demo::USER);
    for c in results(&h).iter().flat_map(|s| &s.copies) {
        assert_eq!(ex.tree.path(c.node), c.path);
        assert!(c.path.starts_with(&me));
    }
    for (_, p) in ex.dups.source.user_folders() {
        assert!(p.starts_with(&me));
    }
}

#[test]
fn the_summary_screen_of_the_demo_starts_up() {
    let h = harness(dup_opts(DupStart::Summary));
    assert!(explore(&h).dups.in_summary());
    h.get_by_label("Volver a los duplicados");
}

#[test]
fn the_confirmation_starts_on_cancel_in_the_smallest_window() {
    for (lang, cancel) in [(LangPref::Es, "Cancelar"), (LangPref::En, "Cancel")] {
        let mut o = dup_opts(DupStart::Confirm);
        o.settings.language = lang;
        let mut h = harness_sized(o, vec2(960.0, 600.0));
        h.run_steps(8);
        let b = h.get_by_label(cancel);
        assert!(b.is_focused(), "{lang:?}");
        let r = b.rect();
        assert!(r.bottom() <= 600.0 && r.right() <= 960.0, "{r:?}");
    }
}

#[test]
fn the_focus_goes_back_to_the_button_that_opened_a_window() {
    let mut h = harness(dup_opts(DupStart::Results));
    click(&mut h, "Conservar la de ruta más corta");
    // The confirmation, closed with Esc and with its button.
    for by_key in [true, false] {
        click(&mut h, "Enviar a la Papelera…");
        wait(&mut h, |e| matches!(e.dups.stage, Stage::Confirm(_)));
        if by_key {
            h.key_press(Key::Escape);
        } else {
            h.get_by_label("Cancelar").click();
        }
        h.run_steps(8);
        assert!(
            h.get_by_label("Enviar a la Papelera…").is_focused(),
            "by key: {by_key}"
        );
    }
    // Esc cancels the check before the confirmation too.
    let (tx, rx) = crossbeam_channel::bounded(1);
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    h.state_mut().ui_mut().explore_mut().unwrap().dups.stage = Stage::Approving {
        rx,
        cancel: cancel.clone(),
        reconfirm: false,
    };
    h.run_steps(4);
    h.key_press(Key::Escape);
    h.run_steps(4);
    assert!(cancel.load(std::sync::atomic::Ordering::SeqCst));
    drop(tx);
    h.run_steps(8);
    assert!(h.get_by_label("Enviar a la Papelera…").is_focused());
    // The detail of what was left out.
    h.get_by_label_contains("Fuera de la búsqueda").click();
    h.run_steps(4);
    h.get_by_label("Lo que se dejó fuera");
    h.key_press(Key::Escape);
    h.run_steps(8);
    assert!(!explore(&h).dups.left_out_open);
    assert!(h.get_by_label_contains("Fuera de la búsqueda").is_focused());
}

#[test]
fn the_confirmation_scrolls_with_the_keyboard_and_draws_only_what_shows() {
    let mut o = dup_opts(DupStart::Confirm);
    o.settings.language = LangPref::Es;
    let mut h = harness_sized(o, vec2(960.0, 600.0));
    h.run_steps(8);
    let Stage::Confirm(c) = &explore(&h).dups.stage else {
        panic!("no confirmation");
    };
    let items = &c.approval.preview().items;
    assert!(items.len() > 20, "a long list: {}", items.len());
    let last = items[*c.sums.order.last().unwrap()]
        .path
        .display()
        .to_string();
    click(&mut h, "Ver la lista completa");
    assert!(h.query_by_label_contains(&last).is_none(), "not drawn");
    h.get_by_label("Cancelar").focus();
    h.run_steps(3);
    h.key_press(Key::End);
    h.run_steps(8);
    let row = h.get_by_label_contains(&last).rect();
    assert!(row.bottom() <= 600.0, "{row:?}");
    h.key_press(Key::Home);
    h.run_steps(8);
    assert!(h.query_by_label_contains(&last).is_none());
    h.key_press(Key::PageDown);
    h.run_steps(4);
    h.key_press(Key::ArrowDown);
    h.run_steps(4);
    assert!(
        h.get_by_label("Cancelar").is_focused(),
        "the arrows scroll, they do not move the focus"
    );
}

#[test]
fn thousands_of_groups_are_not_worked_out_again_on_every_frame() {
    use crate::dups::select::{Results, tests::group};
    let mut h = harness(dup_opts(DupStart::Results));
    let groups: Vec<_> = (0..3000)
        .map(|_| group(&[("p", 1, 1, 1), ("q", 1, 1, 1)]))
        .collect();
    let ex = h.state_mut().ui_mut().explore_mut().unwrap();
    ex.dups.outcome.as_mut().unwrap().results = Results::new(&groups);
    let computed = |h: &Harness<'static, App>| {
        let o = explore(h).dups.outcome.as_ref().unwrap();
        o.results.computed.get()
    };
    h.run_steps(30);
    // Once when the groups were ordered into this list, and never again while nothing changes.
    assert_eq!(computed(&h), 1);
    click(&mut h, "Conservar la de ruta más corta");
    h.run_steps(30);
    assert_eq!(computed(&h), 2);
    assert_eq!(explore(&h).dups.selection().0, 3000);
}
