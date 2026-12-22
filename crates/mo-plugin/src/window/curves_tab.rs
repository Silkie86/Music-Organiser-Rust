//! The panel's Curves tab: the curves the app's Presets › Curves keeps (`crate::curves`), searched and filtered as the
//! app's list is, and a curve dragged out as a Bitwig curve file. The curves are read the first time the tab is shown
//! (and again each time it's shown after that, so a curve the app found since is there), on a background thread.

use super::curve_bench::Bench;
use super::{Carried, Choices, Slots};
use crate::curves::{self, Curves, Read};
use crate::threads::{background, lock};
use crate::{CurveLine, Panel};
use mo_app::presets::{self as page, CurveFilters};
use slint::{ComponentHandle, Model, ModelNotify, ModelRc, ModelTracker, SharedString};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// The panel's view number for the Curves tab (shown beside Presets).
const VIEW: i32 = 5;

/// The list's lines, made only for the rows shown.
#[derive(Default)]
struct CurveLines {
    curves: RefCell<Option<Arc<Curves>>>,
    shown: RefCell<Vec<usize>>,
    notify: ModelNotify,
}

impl CurveLines {
    /// The row showing the curve at place `at`, or -1.
    fn row_of(&self, at: usize) -> i32 {
        let row = self.shown.borrow().iter().position(|&a| a == at);
        row.and_then(|r| i32::try_from(r).ok()).unwrap_or(-1)
    }

    fn at(&self, row: usize) -> Option<usize> {
        self.shown.borrow().get(row).copied()
    }
}

impl Model for CurveLines {
    type Data = CurveLine;

    fn row_count(&self) -> usize {
        self.shown.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<CurveLine> {
        let curves = self.curves.borrow();
        let line = page::curve_line(curves.as_ref()?.curves.get(self.at(row)?)?);
        Some(CurveLine {
            name: line.name.into(),
            under: line.under.into(),
            found: line.found.into(),
            length: line.length.into(),
            shape: line.shape.into(),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

/// What the tab shows, kept from one change to the next.
#[derive(Default)]
struct Shown {
    lines: Rc<CurveLines>,
    filters: RefCell<CurveFilters>,
    from: Choices,
    /// Shuffled, in the order this number decides, instead of newest found first.
    shuffle: Cell<Option<u64>>,
}

impl Shown {
    /// Works the list out again for the filters (quick: each curve's words were worked out once, as the app's list
    /// does it with each key typed), and shows it.
    fn show(&self, panel: &Panel) {
        let curves = self.lines.curves.borrow().clone();
        let filters = self.filters.borrow();
        let (mut shown, from) = match &curves {
            Some(c) => c.view(&filters),
            None => (Vec::new(), mo_app::filters::Filter::default()),
        };
        if let Some(seed) = self.shuffle.get() {
            super::shuffle(&mut shown, seed);
        }
        panel.set_curve_shuffled(self.shuffle.get().is_some());
        panel.set_curve_from_filter(self.from.view(&from));
        panel.set_curve_hidden(filters.hidden);
        if let Some(c) = &curves {
            let narrowed = filters.any() || !filters.search.trim().is_empty() || filters.hidden;
            panel.set_curve_status(curves::count_line(c.curves.len(), narrowed.then_some(shown.len())).into());
            let empty = if shown.is_empty() { "No curves match: take a filter or a word away" } else { "" };
            panel.set_curve_empty(empty.into());
        }
        panel.set_curve_picked(-1);
        panel.set_curve_said(SharedString::new());
        *self.lines.shown.borrow_mut() = shown;
        self.lines.notify.reset();
    }
}

pub(super) struct CurvesTab {
    shown: Rc<Shown>,
    /// The editor a clicked curve opens in.
    bench: Rc<Bench>,
    read: Arc<Mutex<Option<Read>>>,
    /// Asked for and not yet answered: not asked again meanwhile.
    reading: Cell<bool>,
    /// A curve was saved as new while a read was on its way: that read's list is without it.
    stale: Cell<bool>,
    was_shown: Cell<bool>,
}

impl CurvesTab {
    pub(super) fn new(player: Arc<crate::audition::Player>) -> CurvesTab {
        CurvesTab {
            shown: Rc::default(),
            bench: Bench::new(player),
            read: Arc::default(),
            reading: Cell::new(false),
            stale: Cell::new(false),
            was_shown: Cell::new(false),
        }
    }

    /// The tab's list and what its search, filter and lines do. A dragged curve's file is written on a background
    /// thread and handed to the window's drag (`slots.drag`).
    pub(super) fn fill_in(&self, panel: &Panel, window_slots: &Arc<Slots>) {
        panel.set_curves(ModelRc::from(Rc::clone(&self.shown.lines) as Rc<dyn Model<Data = CurveLine>>));
        panel.set_curve_status("Looking for your curves".into());
        let change = |f: fn(&mut CurveFilters, &str)| {
            let shown = Rc::clone(&self.shown);
            let weak = panel.as_weak();
            move |text: SharedString| {
                f(&mut shown.filters.borrow_mut(), &text);
                if let Some(panel) = weak.upgrade() {
                    shown.show(&panel);
                }
            }
        };
        panel.on_curve_search(change(|f, t| f.search = t.trim().to_owned()));
        panel.on_curve_pick(change(|f, t| f.toggle_kind(t)));
        let clear = change(|f, _| f.kinds.clear());
        panel.on_curve_clear(move || clear(SharedString::new()));
        let hidden = change(|f, t| f.hidden = t == "on");
        panel.on_curve_hidden_toggled(move |on| hidden(if on { "on" } else { "" }.into()));
        // Shuffled: a new order each time it's picked; or back to newest first.
        let (shown, weak) = (Rc::clone(&self.shown), panel.as_weak());
        panel.on_curve_shuffle(move |on| {
            shown.shuffle.set(on.then(super::seed));
            if let Some(panel) = weak.upgrade() {
                shown.show(&panel);
            }
        });
        self.bench.fill_in(panel, window_slots);
        let (shown, bench, weak) = (Rc::clone(&self.shown), Rc::clone(&self.bench), panel.as_weak());
        panel.on_curve_open(move |row| {
            let Some(row) = usize::try_from(row).ok() else { return };
            let (Some(curves), Some(at)) = (shown.lines.curves.borrow().clone(), shown.lines.at(row)) else { return };
            if let (Some(curve), Some(panel)) = (curves.curves.get(at), weak.upgrade()) {
                bench.open(&panel, at, curve);
            }
        });
        let shown = Rc::clone(&self.shown);
        let slots = Arc::clone(window_slots);
        let weak = panel.as_weak();
        panel.on_curve_drag_out(move |row| {
            let Some(row) = usize::try_from(row).ok() else { return };
            let (Some(curves), Some(at)) = (shown.lines.curves.borrow().clone(), shown.lines.at(row)) else { return };
            if let Some(panel) = weak.upgrade() {
                panel.set_curve_said(SharedString::new());
            }
            let slots = Arc::clone(&slots);
            let asked = slots.ask_drag();
            background("mo-plugin-drag", move || {
                let file = curves.to_drag(at, &std::env::temp_dir());
                slots.drag_ready(asked, Carried::Curve(at), file);
            });
        });
    }

    /// The window closes: the tone Hear plays ends with the editor.
    pub(super) fn stop_hearing(&self, panel: &Panel) {
        self.bench.stop(panel);
    }

    /// The row showing the curve at place `at` (-1 for none): the one being carried.
    pub(super) fn row_of(&self, at: usize) -> i32 {
        self.shown.lines.row_of(at)
    }

    /// A curve kept by Save as new curve: put in the list and opened in the editor, as the app picks it.
    fn take_in(&self, panel: &Panel, saved: curves::Saved) {
        // A read of the list begun before the save doesn't have the curve: read once more when it lands, not taken in.
        self.stale.set(self.reading.get());
        // The list is taken out, so it's added to in place (no copy of every curve, unless a drag holds it just now).
        let Some(mut list) = self.shown.lines.curves.borrow_mut().take() else { return };
        // Only while the editor still shows the curve the edits were made on: gone back to the list or on to another
        // curve meanwhile, the list just has it.
        let still_there = panel.get_curve_editing() && self.bench.is_open_on(&saved.from);
        let (at, new) = Arc::make_mut(&mut list).add(saved);
        let name = list.curves.get(at).map(|c| c.name.clone()).unwrap_or_default();
        let text = if new {
            format!("Saved as a new curve, \"{name}\". It's in the app's Curves list too.")
        } else {
            format!("That shape was saved before: it's \"{name}\" in the list.")
        };
        *self.shown.lines.curves.borrow_mut() = Some(Arc::clone(&list));
        self.shown.show(panel);
        if let (true, Some(curve)) = (still_there, list.curves.get(at)) {
            self.bench.open(panel, at, curve);
        }
        panel.set_curve_said(text.into());
    }

    /// Reads the curves each time the tab is shown, and takes in what was read.
    pub(super) fn tick(&self, panel: &Panel) {
        let shown = panel.get_view() == VIEW;
        if !self.was_shown.replace(shown) && shown && !self.reading.replace(true) {
            let read = Arc::clone(&self.read);
            background("mo-plugin-curves", move || *lock(&read) = Some(curves::read()));
        }
        self.bench.tick(panel, shown);
        self.take_read(panel);
        // After the read, so what the save says stays said.
        if let Some(saved) = self.bench.take_saved(panel) {
            self.take_in(panel, saved);
        }
    }

    /// Takes in the curves a read found, when one has landed.
    fn take_read(&self, panel: &Panel) {
        let Some(read) = lock(&self.read).take() else { return };
        if self.stale.take() {
            // Begun before a curve was saved as new, so without it: read again (`reading` stays set meanwhile).
            let read = Arc::clone(&self.read);
            if !background("mo-plugin-curves", move || *lock(&read) = Some(curves::read())) {
                self.reading.set(false);
            }
            return;
        }
        self.reading.set(false);
        // What the editor last said (a save that failed) stays said: showing the list afresh clears the line.
        let said = panel.get_curve_editing().then(|| panel.get_curve_said());
        self.take_list(panel, read);
        if let (Some(said), true) = (said, panel.get_curve_editing()) {
            panel.set_curve_said(said);
        }
    }

    fn take_list(&self, panel: &Panel, read: Read) {
        match read {
            Read::Ready(curves) => {
                self.bench.set_keys(curves.editor_keys);
                self.bench.read_again(panel, &curves.curves);
                *self.shown.lines.curves.borrow_mut() = Some(Arc::new(curves));
                self.shown.show(panel);
            }
            Read::Not(why) => {
                self.bench.read_again(panel, &[]);
                *self.shown.lines.curves.borrow_mut() = None;
                self.shown.show(panel);
                panel.set_curve_status(why.into());
                panel.set_curve_empty(SharedString::new());
            }
        }
    }
}
