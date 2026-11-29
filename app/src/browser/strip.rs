//! Panes, as Craft Agents has them: Cmd-T opens a page beside the ones that
//! show, in a row, each page under a header of its own. Only in Hale Deck,
//! the copy of Hale run with HALE_DECK set: elsewhere nothing here changes
//! anything.
//!
//! Pages are Chromium's own views, over gpui and out of its reach: gpui can
//! neither clip one to a scrolling row nor hear the wheel over one. So the
//! row does not scroll. It shows as many whole panes as fit at their least
//! width, the active one always among them, and hides the rest. Going to a
//! pane that does not show moves the row as little as that takes.

use std::{cell::Cell, collections::HashMap, rc::Rc};

use gpui::{
    canvas, div, prelude::*, px, rgba, AnyElement, Bounds, Context, ElementId, Entity, Focusable,
    MouseButton, Pixels, Role, ScrollWheelEvent, SharedString, TouchPhase, Window,
};
use gpui_cef::Webview;

use super::{home_url, BrowserWindow, PAGE_GAP};
use crate::style::{colors, icon};

/// The least a pane is drawn at. Craft Agents has 440, but beside Hale's
/// sidebar and the Claude rail that leaves one pane on a 14-inch screen.
pub(super) const PANE_MIN_WIDTH: f32 = 400.;
/// The header over each page while two or more show.
const HEADER_HEIGHT: f32 = 28.;
/// How far a sideways swipe over the headers goes before it moves a pane.
const SWIPE_STEP: f32 = 60.;

/// Whether this copy of Hale has panes. Hale Deck is run with HALE_DECK=1.
/// Not one of the dev hooks: a signed Deck has to read it too.
pub(super) fn panes_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("HALE_DECK").is_ok_and(|value| !value.is_empty() && value != "0")
    })
}

/// How many whole panes fit in `width`, each at least `PANE_MIN_WIDTH` with
/// the gap between them. Always one, however narrow.
pub(super) fn fitting(width: f32) -> usize {
    (((width + PAGE_GAP) / (PANE_MIN_WIDTH + PAGE_GAP)).floor() as usize).max(1)
}

/// The first of the `fit` panes that show out of `count`, moved from `first`
/// as little as it takes for the pane at `focus` to be among them.
pub(super) fn first_showing(count: usize, fit: usize, first: usize, focus: Option<usize>) -> usize {
    if count <= fit {
        return 0;
    }
    let mut first = first.min(count - fit);
    if let Some(focus) = focus.filter(|focus| *focus < count) {
        if focus < first {
            first = focus;
        } else if focus >= first + fit {
            first = focus + 1 - fit;
        }
    }
    first
}

/// Whether a tab at `at` shows the page a card links to: the same address
/// short of its query and fragment, or a page under it, as a Linear issue
/// moves on to its title's slug. A card for pull/1 is not a tab on pull/12.
pub(super) fn same_page(link: &str, at: &str) -> bool {
    let bare = |url: &str| {
        let url = url.split(['?', '#']).next().unwrap_or_default();
        url.trim_end_matches('/').to_string()
    };
    let (link, at) = (bare(link), bare(at));
    !link.is_empty()
        && (at == link
            || at
                .strip_prefix(&link)
                .is_some_and(|rest| rest.starts_with('/')))
}

/// Which pane is next once the one at `index` has gone, out of the
/// `left` that are left: the one that took its place, or the new last.
pub(super) fn next_after(index: usize, left: usize) -> Option<usize> {
    (left > 0).then(|| index.min(left - 1))
}

/// The panes of each space, and what was last done to show them.
#[derive(Default)]
pub(super) struct Strips {
    /// Each space's panes, left to right, by the space's id. Fewer than two
    /// is no row at all: the one page shows as it always has.
    rows: HashMap<u64, Vec<u64>>,
    /// Where each space's row starts showing.
    first: HashMap<u64, usize>,
    /// How many panes fit, as last drawn.
    fit: usize,
    /// The pages showing beside the active one, as last synced: the ones to
    /// hide once they no longer do.
    shown: Vec<u64>,
    /// Where the row is in the window, as last drawn.
    area: Rc<Cell<Bounds<Pixels>>>,
    /// How far a swipe over the headers has gone, and whether it has moved
    /// a pane yet: one pane a swipe, whatever its length.
    swipe: (f32, bool),
    /// Dev tool: how many panes `dev_strip_step` has opened.
    dev_count: usize,
}

impl BrowserWindow {
    /// The current space's panes that are there to show, left to right:
    /// none without the row, or with the active tab not in it.
    pub(super) fn strip(&self) -> Vec<u64> {
        let row = self.stored_strip();
        if row.len() < 2 || !self.active.is_some_and(|active| row.contains(&active)) {
            return Vec::new();
        }
        row
    }

    /// The same, whatever is active.
    fn stored_strip(&self) -> Vec<u64> {
        if !panes_on() {
            return Vec::new();
        }
        let Some(row) = self.strips.rows.get(&self.space().id) else {
            return Vec::new();
        };
        row.iter()
            .copied()
            .filter(|id| self.in_view(*id) && !self.is_pane(*id))
            .collect()
    }

    pub(super) fn strip_active(&self) -> bool {
        !self.strip().is_empty()
    }

    /// The panes on screen, left to right.
    pub(super) fn panes_showing(&self) -> Vec<u64> {
        let row = self.strip();
        if row.is_empty() {
            return row;
        }
        let fit = self.strips.fit.max(1);
        let focus = self
            .active
            .and_then(|active| row.iter().position(|id| *id == active));
        let stored = self.strips.first.get(&self.space().id).copied();
        let first = first_showing(row.len(), fit, stored.unwrap_or(0), focus);
        row[first..(first + fit).min(row.len())].to_vec()
    }

    /// Both of these are panes in the row: going from one to the other
    /// puts neither away.
    pub(super) fn strip_together(&self, from: Option<u64>, to: u64) -> bool {
        let row = self.strip();
        from.is_some_and(|from| row.contains(&from)) && row.contains(&to)
    }

    fn webview_of(&self, id: u64) -> Option<Entity<Webview>> {
        self.all_tabs()
            .find(|tab| tab.id == id)
            .and_then(|tab| tab.webview.clone())
    }

    /// Puts `id` in the row at its end, beside `beside`. A row that has
    /// lost `beside` starts again from it.
    fn add_to_strip(&mut self, beside: u64, id: u64) {
        let key = self.space().id;
        let current = self.stored_strip();
        let mut row = if current.contains(&beside) {
            current
        } else {
            vec![beside]
        };
        row.retain(|tab| *tab != id);
        row.push(id);
        self.strips.rows.insert(key, row);
    }

    /// Cmd-T in Hale Deck: a new pane at the end of the row, on the start
    /// page, with the keyboard in it and the bar out to say where it goes.
    /// Escape leaves the pane on the start page, so Cmd-T over and over
    /// opens pane after pane, as in Craft Agents.
    pub(super) fn open_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open_in_pane(home_url(), window, cx) {
            self.open_command_bar(true, window, cx);
            return;
        }
        self.open_command_bar(false, window, cx);
    }

    /// Opens `url` in a new pane at the end of the row, and goes to it.
    /// False, and nothing done, with no page showing to go beside: then a
    /// new tab is all there is to open.
    pub(super) fn open_in_pane(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let beside = self
            .active
            .filter(|id| panes_on() && self.in_view(*id) && !self.is_pane(*id));
        let Some(beside) = beside else {
            return false;
        };
        let id = self.add_tab(url, String::new(), "world", false);
        self.add_to_strip(beside, id);
        self.activate(id, window, cx);
        true
    }

    /// The Board command. In Hale Deck the board opens in a pane of its own
    /// beside the page, or is gone to where it is already open; elsewhere
    /// it opens as Orbit's other pages do.
    pub(super) fn open_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = crate::extensions::page_url("board")
            .filter(|_| panes_on() && !self.is_private() && !self.is_agent());
        let Some(url) = url else {
            self.open_own_page("board", window, cx);
            return;
        };
        if !self.go_to_or_open_in_pane(url, false, window, cx) {
            self.open_own_page("board", window, cx);
        }
    }

    /// Goes to the tab already showing `url` in this space, or opens it in a
    /// new pane: a card clicked twice on the board has one pane, not two.
    /// False, and nothing done, where there are no panes. `exact` for a
    /// card's page, found by [`same_page`]; the board itself is found by
    /// the start of its address.
    pub(super) fn go_to_or_open_in_pane(
        &mut self,
        url: String,
        exact: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !panes_on() {
            return false;
        }
        let open = self
            .tabs_in_view()
            .find(|tab| {
                let at = tab.url(cx);
                !self.is_pane(tab.id)
                    && if exact {
                        same_page(&url, &at)
                    } else {
                        at.starts_with(&url)
                    }
            })
            .map(|tab| tab.id);
        let Some(id) = open else {
            return self.open_in_pane(url, window, cx);
        };
        // Open, but out of the row (its pane was closed with its X): back
        // beside the page it was opened from, rather than in that page's
        // place.
        let beside = self
            .active
            .filter(|active| *active != id && self.in_view(*active) && !self.is_pane(*active));
        if let Some(beside) = beside.filter(|_| !self.stored_strip().contains(&id)) {
            self.add_to_strip(beside, id);
        }
        self.activate(id, window, cx);
        true
    }

    /// A tab picked from the sidebar or the bar while the row shows takes
    /// the place of the active pane, as a session picked in Craft Agents
    /// takes the focused panel's. Called before the tab is made active.
    /// The tab whose place it took, if it took one.
    pub(super) fn take_pane_place(&mut self, id: u64) -> Option<u64> {
        let row = self.strip();
        let active = self.active?;
        if row.is_empty() || row.contains(&id) || self.is_pane(id) || !self.in_view(id) {
            return None;
        }
        let row = self.strips.rows.get_mut(&self.spaces[self.current].id)?;
        for slot in row.iter_mut().filter(|slot| **slot == active) {
            *slot = id;
        }
        Some(active)
    }

    /// A pane whose place another tab took goes on in the sidebar, unless it
    /// never left the start page: Cmd-T and then a tab picked in the bar
    /// leaves nothing behind.
    pub(super) fn drop_if_untouched(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let untouched = self
            .all_tabs()
            .find(|tab| tab.id == id)
            .is_some_and(|tab| !tab.pinned && tab.url(cx) == home_url());
        if untouched && self.active != Some(id) {
            self.close_tab(id, window, cx);
        }
    }

    /// A page opened from a pane, by a link, goes in the row right after
    /// the pane it came from, as a page beside it.
    pub(super) fn put_beside_pane(&mut self, opener: u64, id: u64) {
        if !self.strip().contains(&opener) {
            return;
        }
        let key = self.space().id;
        if let Some(row) = self.strips.rows.get_mut(&key) {
            if let Some(at) = row.iter().position(|tab| *tab == opener) {
                row.retain(|tab| *tab != id);
                row.insert(at + 1, id);
            }
        }
    }

    /// A tab is going away for good, or unloading: it leaves the row, and
    /// if it was the active pane, the pane that takes its place is the one
    /// to go to next.
    pub(super) fn leave_strip(&mut self, id: u64) -> Option<u64> {
        let key = self.space().id;
        let row = self.strips.rows.get(&key)?.clone();
        let index = row.iter().position(|tab| *tab == id)?;
        let left: Vec<u64> = row
            .iter()
            .copied()
            .filter(|tab| *tab != id && self.in_view(*tab))
            .collect();
        self.strips.rows.insert(key, left.clone());
        // Only a pane that was showing hands over to another.
        if row.len() < 2 {
            return None;
        }
        next_after(index, left.len()).map(|next| left[next])
    }

    /// The X on a pane's header: the pane leaves the row and its tab stays
    /// in the sidebar, as a panel closed in Craft Agents leaves its session
    /// be. A pane still on the start page had nothing in it to keep, and
    /// its tab goes too.
    pub(super) fn close_pane(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.strip();
        let Some(index) = row.iter().position(|tab| *tab == id) else {
            return;
        };
        let untouched = self
            .all_tabs()
            .find(|tab| tab.id == id)
            .is_some_and(|tab| !tab.pinned && tab.url(cx) == home_url());
        let key = self.space().id;
        let left: Vec<u64> = row.iter().copied().filter(|tab| *tab != id).collect();
        self.strips.rows.insert(key, left.clone());
        if self.active == Some(id) {
            if let Some(next) = next_after(index, left.len()) {
                self.activate(left[next], window, cx);
            }
        }
        if untouched {
            self.close_tab(id, window, cx);
        } else if let Some(page) = self.webview_of(id) {
            if self.active != Some(id) {
                page.read(cx).set_hidden(true);
            }
        }
        // The X was clicked, so the keyboard is with no page: back to the
        // active one.
        if self.command_bar.is_none() {
            if let Some(page) = self.active_webview() {
                window.focus(&page.focus_handle(cx), cx);
            }
        }
        cx.notify();
    }

    /// Cmd-} and Cmd-{ while the row shows: the next pane or the one before,
    /// round from the end to the start.
    pub(super) fn step_pane(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.strip();
        let Some(index) = self
            .active
            .and_then(|active| row.iter().position(|id| *id == active))
        else {
            return;
        };
        let next = (index as isize + step).rem_euclid(row.len() as isize) as usize;
        self.activate(row[next], window, cx);
    }

    /// A sideways swipe over the headers goes one pane that way.
    fn swipe_panes(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta = event.delta.pixel_delta(px(16.));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if dx.abs() <= dy.abs() {
            return;
        }
        match event.touch_phase {
            TouchPhase::Started => self.strips.swipe = (dx, false),
            TouchPhase::Moved => self.strips.swipe.0 += dx,
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.strips.swipe = (0., false);
                return;
            }
        }
        let (gone, moved) = self.strips.swipe;
        if moved || gone.abs() < SWIPE_STEP {
            return;
        }
        self.strips.swipe.1 = true;
        // Fingers going left bring in what is to the right.
        let step = if gone < 0. { 1 } else { -1 };
        let row = self.strip();
        let index = self
            .active
            .and_then(|active| row.iter().position(|id| *id == active));
        if let Some(index) = index {
            let next = index as isize + step;
            if next >= 0 && (next as usize) < row.len() {
                self.activate(row[next as usize], window, cx);
            }
        }
    }

    /// Shows the panes beside the active one and hides the ones that no
    /// longer show, loading any not opened yet. Runs on every render, as
    /// `sync_split` does, so that whatever changes the tabs needs to know
    /// nothing about panes.
    pub(super) fn sync_strip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !panes_on() {
            return;
        }
        // Tabs that are gone leave the rows they were in.
        let exists: Vec<u64> = self.all_tabs().map(|tab| tab.id).collect();
        for row in self.strips.rows.values_mut() {
            row.retain(|id| exists.contains(id));
        }
        let drawn = f32::from(self.strips.area.get().size.width);
        // Before the first draw: the window, less the sidebar.
        let width = if drawn > 1. {
            drawn
        } else {
            f32::from(window.viewport_size().width) - self.visible_sidebar_width
        };
        self.strips.fit = fitting(width);
        let row = self.strip();
        if !row.is_empty() {
            let key = self.space().id;
            let focus = self
                .active
                .and_then(|active| row.iter().position(|id| *id == active));
            let stored = self.strips.first.get(&key).copied().unwrap_or(0);
            let first = first_showing(row.len(), self.strips.fit, stored, focus);
            self.strips.first.insert(key, first);
        }
        // Every pane on screen, the active one too: a pane that was active
        // and has gone off screen has to be hidden like any other. A page
        // in fullscreen has the window to itself.
        let wanted: Vec<u64> = match self.is_page_fullscreen() {
            true => Vec::new(),
            false => self.panes_showing(),
        };
        // A pane that went to sleep off screen has no page to show: it is
        // opened again as soon as it is back on screen.
        let unopened = wanted
            .iter()
            .any(|id| Some(*id) != self.active && self.webview_of(*id).is_none());
        if wanted == self.strips.shown && !unopened {
            return;
        }
        let leaving: Vec<u64> = self
            .strips
            .shown
            .iter()
            .copied()
            .filter(|id| !wanted.contains(id))
            .collect();
        self.strips.shown = wanted.clone();
        // The active page is shown, or kept hidden while it has crashed, by
        // `activate`.
        let active = self.active;
        let wanted: Vec<u64> = wanted
            .into_iter()
            .filter(|id| Some(*id) != active)
            .collect();
        // Not from inside rendering: CEF may run the message loop.
        cx.defer_in(window, move |this, window, cx| {
            for id in leaving {
                let split_half = this.links.splits.half_showing() == Some(id);
                let still =
                    this.active == Some(id) || this.strips.shown.contains(&id) || split_half;
                if let Some(page) = this.webview_of(id).filter(|_| !still) {
                    page.read(cx).set_hidden(true);
                }
            }
            for id in wanted {
                match this.webview_of(id) {
                    Some(page) => page.read(cx).set_hidden(false),
                    // Never opened: the next render shows it.
                    None => {
                        if this.profile_ready_for(id, window, cx) {
                            this.load_tab(id, false, window, cx);
                            cx.notify();
                        }
                    }
                }
            }
        });
    }

    /// The page area while the row shows: each pane showing, its header
    /// over its page, side by side with the gap between. `page` is the
    /// active tab's, drawn as ever; the others are drawn here.
    pub(super) fn render_strip(
        &mut self,
        page: AnyElement,
        radius: f32,
        overlay: Option<(Bounds<Pixels>, Pixels, f32)>,
        spots: Vec<(Bounds<Pixels>, Pixels)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = self.strip();
        let showing = self.panes_showing();
        let first = showing
            .first()
            .and_then(|id| row.iter().position(|tab| tab == id))
            .unwrap_or(0);
        let before = first;
        let after = row.len().saturating_sub(first + showing.len());
        let area = self.strips.area.clone();
        // Where the row is, for how many fit: known once laid out, and a
        // change is drawn again at once.
        let locate = canvas(
            move |bounds, window, _| {
                if area.get() != bounds {
                    area.set(bounds);
                    window.refresh();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let last = showing.len().saturating_sub(1);
        let mut page = Some(page);
        let mut panes: Vec<AnyElement> = Vec::new();
        for (index, id) in showing.iter().copied().enumerate() {
            let body = if Some(id) == self.active {
                page.take()
            } else {
                None
            };
            let body = match (body, self.webview_of(id)) {
                (Some(page), _) => page,
                (None, Some(webview)) => {
                    webview.read(cx).set_overlay(overlay);
                    // What reaches over the pages reaches over this one too.
                    webview.read(cx).set_overlay_spots(spots.clone());
                    if webview.read(cx).corner_radius() != px(radius) {
                        webview.update(cx, |webview, cx| {
                            webview.set_corner_radius(px(radius));
                            cx.notify();
                        });
                    }
                    self.render_page(webview, radius, cx).into_any_element()
                }
                // Not loaded yet: the ground it will show on.
                (None, None) => div()
                    .size_full()
                    .rounded(px(radius))
                    .bg(rgba(colors().glass))
                    .into_any_element(),
            };
            let more_left = (index == 0).then_some(before).filter(|more| *more > 0);
            let more_right = (index == last).then_some(after).filter(|more| *more > 0);
            let header = self.render_pane_header(id, more_left, more_right, cx);
            panes.push(
                div()
                    .flex_1()
                    .flex_basis(px(0.))
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(div().flex_1().min_h_0().child(body))
                    .into_any_element(),
            );
        }
        div()
            .relative()
            .size_full()
            .child(div().flex().size_full().gap(px(PAGE_GAP)).children(panes))
            .child(locate)
            .into_any_element()
    }

    /// A pane's header: its icon and title, lit while it is the active one,
    /// and its X. The ones at the ends say how many more panes there are
    /// that way, and go one pane that way when clicked.
    fn render_pane_header(
        &self,
        id: u64,
        more_left: Option<usize>,
        more_right: Option<usize>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tab = self.all_tabs().find(|tab| tab.id == id);
        let focused = self.active == Some(id);
        let label = SharedString::from(tab.map(|tab| tab.label(cx)).unwrap_or_default());
        let color = if focused {
            rgba(colors().text)
        } else {
            rgba(colors().text_dim)
        };
        let tab_icon = tab.map(|tab| match tab.webview.as_ref() {
            Some(page) if page.read(cx).is_loading() => Self::render_loading_mark(id, color.into()),
            _ => Self::render_tab_icon(tab, color.into()),
        });
        let more = |name: &'static str, count: usize, step: isize, label: String| {
            div()
                .id(ElementId::NamedInteger(name.into(), id))
                .role(Role::Button)
                .aria_label(SharedString::from(label))
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(2.))
                .px(px(6.))
                .h(px(22.))
                .rounded(px(6.))
                .text_xs()
                .text_color(rgba(colors().text_dim))
                .bg(rgba(colors().glass))
                .cursor_pointer()
                .hover(|style| style.bg(rgba(colors().glass_hover)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.step_pane(step, window, cx);
                }))
                .child(if step < 0 {
                    format!("‹ {count}")
                } else {
                    format!("{count} ›")
                })
        };
        let left = more_left.map(|count| {
            more(
                "pane-more-left",
                count,
                -1,
                format!("{count} more panes to the left"),
            )
        });
        let right = more_right.map(|count| {
            more(
                "pane-more-right",
                count,
                1,
                format!("{count} more panes to the right"),
            )
        });
        let close = div()
            .id(ElementId::NamedInteger("pane-close".into(), id))
            .role(Role::Button)
            .aria_label("Close Pane")
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(22.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(colors().glass_hover)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.close_pane(id, window, cx);
            }))
            .child(icon("x", rgba(colors().text_dim)));
        div()
            .id(ElementId::NamedInteger("pane-header".into(), id))
            .role(Role::Tab)
            .aria_label(label.clone())
            .aria_selected(focused)
            .h(px(HEADER_HEIGHT))
            .mb(px(4.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(6.))
            .pl(px(8.))
            .pr(px(3.))
            .rounded(px(8.))
            .text_sm()
            .text_color(color)
            .when(focused, |header| header.bg(rgba(colors().glass_hover)))
            .hover(|style| style.bg(rgba(colors().glass_active)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.activate(id, window, cx)))
            .on_scroll_wheel(cx.listener(Self::swipe_panes))
            .children(left)
            .children(tab_icon)
            .child(div().flex_1().min_w_0().truncate().child(label))
            .children(right)
            .child(close)
    }
}

impl BrowserWindow {
    /// Dev tool: ORBIT_DEV_DECK=pane,pane,next,close,... runs one step every
    /// few seconds after the window is up, with no keyboard or pointer, and
    /// logs the row after each. `pane` opens example.com in a new pane (not
    /// the bar: its window would come out over whatever is in front),
    /// `next` and `prev` step, `close` is the active pane's X, `cmdw` closes
    /// its tab, `pick:N` picks the Nth tab in the sidebar.
    pub(super) fn dev_strip_step(
        &mut self,
        step: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match step {
            "pane" => {
                self.strips.dev_count += 1;
                let url = format!("https://example.com/?pane={}", self.strips.dev_count);
                if !self.open_in_pane(url.clone(), window, cx) {
                    self.open_tab(url, window, cx);
                }
            }
            "board" => self.open_board(window, cx),
            "next" => self.step_pane(1, window, cx),
            "prev" => self.step_pane(-1, window, cx),
            "close" => {
                if let Some(id) = self.active {
                    self.close_pane(id, window, cx);
                }
            }
            "cmdw" => {
                if let Some(id) = self.active {
                    self.close_tab(id, window, cx);
                }
            }
            pick if pick.starts_with("pick:") => {
                let index = pick[5..].parse::<usize>().unwrap_or(0);
                if let Some(id) = self.sidebar_order().get(index).copied() {
                    self.activate(id, window, cx);
                }
            }
            _ => {}
        }
        cx.notify();
        log::info!(
            target: "strip",
            "after {step}: row {:?} showing {:?} active {:?} fit {} width {:.0}",
            self.strip(),
            self.panes_showing(),
            self.active,
            self.strips.fit,
            f32::from(self.strips.area.get().size.width),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_finds_its_page_short_of_query_and_under_it() {
        let issue = "https://linear.app/team/issue/WKS-1";
        assert!(same_page(issue, issue));
        assert!(same_page(
            issue,
            "https://linear.app/team/issue/WKS-1?noRedirect=1"
        ));
        assert!(same_page(
            issue,
            "https://linear.app/team/issue/WKS-1/a-title#top"
        ));
        assert!(!same_page(issue, "https://linear.app/team/issue/WKS-12"));
        assert!(!same_page(
            "https://github.com/o/r/pull/1",
            "https://github.com/o/r/pull/12"
        ));
        assert!(!same_page("", "https://example.com"));
    }

    #[test]
    fn as_many_panes_fit_as_their_least_width_allows() {
        assert_eq!(fitting(0.), 1);
        assert_eq!(fitting(399.), 1);
        assert_eq!(fitting(400.), 1);
        assert_eq!(fitting(805.), 1);
        assert_eq!(fitting(806.), 2);
        assert_eq!(fitting(1400.), 3);
    }

    #[test]
    fn the_row_moves_only_as_far_as_the_focus_needs() {
        // All of them fit: from the start.
        assert_eq!(first_showing(3, 3, 2, Some(2)), 0);
        // The focus already shows: nothing moves.
        assert_eq!(first_showing(8, 3, 2, Some(3)), 2);
        // The focus is past the right end: the row moves just enough.
        assert_eq!(first_showing(8, 3, 0, Some(7)), 5);
        // And past the left end.
        assert_eq!(first_showing(8, 3, 5, Some(1)), 1);
        // A start past the end comes back so the last ones fill the row.
        assert_eq!(first_showing(4, 3, 9, None), 1);
    }

    #[test]
    fn the_pane_that_takes_a_gone_ones_place_is_next() {
        assert_eq!(next_after(1, 3), Some(1));
        assert_eq!(next_after(3, 3), Some(2));
        assert_eq!(next_after(0, 0), None);
    }
}
