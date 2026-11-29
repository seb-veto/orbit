//! Rings's right pane: a page of its own beside the tab's, pinned to the
//! window. Claude, ChatGPT or any site opens in it, and the person signs in
//! there as on any site. It outlives every tab and space change: switching
//! tabs or spaces, opening Split View or going into a space with a profile
//! of its own never reloads, hides or moves it.
//!
//! The pane's page is a real [`Tab`] that no space holds. It is built and
//! watched like any tab's page, so popups, file choosers, permission
//! prompts, dialogs, crashes and the context menu reach it by its id, the
//! way they reach a tab. `all_tabs` stays the sidebar's tabs; where a page's
//! event has to find the pane too, it looks through `page_tabs`.
//!
//! Rings never reads, scripts or types into the pane's page. Its open state,
//! width and address are kept in the preferences, one for every window.

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{
    canvas, div, prelude::*, px, rgba, AnyElement, Bounds, Context, CursorStyle, Entity, EntityId,
    FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Role, SharedString,
    Stateful, Task, Window,
};
use gpui_cef::Webview;

use super::{BrowserWindow, EditOutcome, LineEdit, Tab, PAGE_GAP, PAGE_MIN_WIDTH, PAGE_RADIUS};
use crate::{
    actions::TogglePane,
    style::{colors, glass, icon},
};

/// As narrow as the pane goes: the sidebar's own narrowest.
pub(super) const PANE_MIN_WIDTH: f32 = 200.;
/// The strip over the pane's page.
const TOOLBAR_HEIGHT: f32 = 36.;
/// Narrower than this, the address folds into a button and the pill shows
/// its icon alone.
const NARROW: f32 = 300.;
/// The pill's height, and how far it sits in from the page's corner while
/// the pane is closed.
const PILL_HEIGHT: f32 = 28.;
const PILL_INSET: f32 = 8.;
/// How long the pane's page has to stay on an address before it is saved:
/// a sign-in passes through a few on its way.
const SAVE_URL_AFTER: Duration = Duration::from_millis(800);

pub(super) struct Pane {
    /// The page. In no space, with no profile: the main one, always.
    pub(super) tab: Tab,
    pub(super) open: bool,
    /// As the person left it. What is drawn is this clamped to the window.
    pub(super) width: f32,
    /// What is typed in the pane's address field, while it has the keyboard.
    pub(super) address: Option<LineEdit>,
    pub(super) address_focus: FocusHandle,
    /// The gap in hand: the pointer's x plus the width when it was taken,
    /// so the width is this less the pointer's x.
    pub(super) resizing: Option<f32>,
    /// The find bar is the pane's, not the tab's.
    pub(super) finding: bool,
    /// The widest the pane may be, as of the last render.
    room: f32,
    /// What the page was last told about being hidden.
    hidden: bool,
    /// What the extension panel in the rail was last told about being
    /// hidden, and which panel's page that was.
    panel_hidden: Option<(EntityId, bool)>,
    /// The address last saved, and the save waiting for the page to settle
    /// with the address it waits on.
    saved_url: String,
    saving: Option<(String, Task<()>)>,
    /// Where the pill was drawn over the page while the pane is closed, a
    /// frame ago: the page's hole follows it.
    pill: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The shortcut that opens and closes the pane, as the menus write it.
    keys: SharedString,
    /// Whether the pointer is over the pill, which then shows the shortcut.
    /// Kept here, not as a hover style: a style that turns `display` on
    /// under the pointer can flip between gpui's prepaint and paint of one
    /// frame, and painting what was never prepainted panics.
    pill_hovered: bool,
}

/// How wide the pane is drawn: as wanted, but never narrower than its
/// narrowest, and never so wide that the tab's page is narrower than its
/// own. `beside` is what the window gives to the left of the page.
pub(super) fn clamp_pane_width(wanted: f32, window: f32, beside: f32) -> f32 {
    wanted.clamp(PANE_MIN_WIDTH, pane_room(window, beside))
}

/// The widest the pane may be: what is left once the tab's page has its
/// narrowest. Never less than the pane's own narrowest.
fn pane_room(window: f32, beside: f32) -> f32 {
    (window - beside - PAGE_MIN_WIDTH).max(PANE_MIN_WIDTH)
}

/// Which page a switch to `next` puts away: the page showing, unless it is
/// the page being shown, the other half of its split, or the pane. The pane
/// is never the page showing, and is never put away by a switch.
pub(super) fn page_put_away(
    showing: Option<u64>,
    next: u64,
    together: bool,
    pane: Option<u64>,
) -> Option<u64> {
    showing.filter(|showing| *showing != next && !together && Some(*showing) != pane)
}

/// Whether the pane's page is hidden: closed, behind a page that has the
/// whole window, dead and covered by its card, or covered by an extension's
/// panel, which the rail shows in its place.
pub(super) fn pane_hidden(open: bool, page_fullscreen: bool, crashed: bool, covered: bool) -> bool {
    !open || page_fullscreen || crashed || covered
}

impl BrowserWindow {
    pub(super) fn is_pane(&self, id: u64) -> bool {
        self.pane.as_ref().is_some_and(|pane| pane.tab.id == id)
    }

    fn pane_id(&self) -> Option<u64> {
        self.pane.as_ref().map(|pane| pane.tab.id)
    }

    pub(super) fn pane_page(&self) -> Option<Entity<Webview>> {
        self.pane.as_ref()?.tab.webview.clone()
    }

    /// Every tab whose page can speak to the window: the sidebar's, and the
    /// pane's.
    pub(super) fn page_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.all_tabs()
            .chain(self.pane.as_ref().map(|pane| &pane.tab))
    }

    /// Gives a normal window its pane, once: not a private window, an
    /// agent's, or a first run until its welcome is done.
    pub(super) fn ensure_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane.is_some() || self.is_private() || self.is_agent() || self.onboarding {
            return;
        }
        let url = crate::prefs::pane_url();
        let open = crate::prefs::pane_open();
        let id = self.next_tab_id();
        let address_focus = cx.focus_handle();
        self.pane = Some(Pane {
            tab: Tab::unloaded(id, url.clone(), String::new(), false),
            open,
            width: crate::prefs::pane_width(),
            address: None,
            address_focus: address_focus.clone(),
            resizing: None,
            finding: false,
            room: PANE_MIN_WIDTH,
            hidden: !open,
            panel_hidden: None,
            saved_url: url.clone(),
            saving: None,
            pill: Rc::default(),
            keys: SharedString::default(),
            pill_hovered: false,
        });
        let webview = self.build_webview(id, &url, None, !open, window, cx);
        // Its address is kept as it goes, for the next launch.
        cx.observe(&webview, |this, webview, cx| {
            let url = webview.read(cx).url();
            this.note_pane_url(url, cx);
        })
        .detach();
        // Leaving the address field puts back the page's address.
        cx.on_focus_out(&address_focus, window, |this, _, _, cx| {
            if let Some(pane) = this.pane.as_mut() {
                if pane.address.take().is_some() {
                    cx.notify();
                }
            }
        })
        .detach();
        if let Some(pane) = self.pane.as_mut() {
            pane.tab.webview = Some(webview);
        }
        cx.notify();
    }

    /// Saves where the pane's page is, once it has stayed there a moment.
    fn note_pane_url(&mut self, url: String, cx: &mut Context<Self>) {
        let Some(pane) = self.pane.as_mut() else {
            return;
        };
        if url == pane.saved_url || !crate::prefs::is_web_address(&url) {
            return;
        }
        // A new address puts off the save that was waiting; the same address
        // again leaves it be, or a busy page would never be saved.
        if pane
            .saving
            .as_ref()
            .is_some_and(|(waiting, _)| *waiting == url)
        {
            return;
        }
        let waiting = url.clone();
        let save = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_URL_AFTER).await;
            this.update(cx, |this, cx| {
                let Some(pane) = this.pane.as_mut() else {
                    return;
                };
                let url = pane
                    .tab
                    .webview
                    .as_ref()
                    .map(|page| page.read(cx).url())
                    .unwrap_or(url);
                if crate::prefs::is_web_address(&url) && url != pane.saved_url {
                    crate::prefs::set_pane_url(&url);
                    pane.saved_url = url;
                }
                pane.saving = None;
            })
            .ok();
        });
        pane.saving = Some((waiting, save));
    }

    /// The pill, the menu item, the command and the shortcut: the pane
    /// comes out or goes away. Away, its page is hidden, not closed, so
    /// whatever was half typed in it is still there.
    pub(super) fn toggle_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An extension's panel in the rail goes and comes with it.
        let panel = self.rail_panel(window, cx).map(|(_, page)| page);
        let had_focus = self.pane_has_focus(window, cx)
            || panel
                .as_ref()
                .is_some_and(|page| page.focus_handle(cx).contains_focused(window, cx));
        let Some(pane) = self.pane.as_mut() else {
            return;
        };
        pane.open = !pane.open;
        let open = pane.open;
        pane.address = None;
        if !open && pane.finding {
            self.close_find(window, cx);
        }
        crate::prefs::set_pane_open(open);
        // Shown or hidden now, so that the keyboard can go to it.
        let page_fullscreen = self.is_page_fullscreen();
        if let Some(pane) = self.pane.as_mut() {
            let crashed = pane.tab.crashed.is_some();
            let hidden = pane_hidden(open, page_fullscreen, crashed, panel.is_some());
            if hidden != pane.hidden {
                pane.hidden = hidden;
                if let Some(page) = &pane.tab.webview {
                    page.read(cx).set_hidden(hidden);
                }
            }
            if let Some(page) = &panel {
                let hidden = pane_hidden(open, page_fullscreen, false, false);
                pane.panel_hidden = Some((page.entity_id(), hidden));
                page.read(cx).set_hidden(hidden);
            }
        }
        // Not while a page has the whole window: the rail stays hidden then.
        let shown = match &panel {
            Some(_) => open && !page_fullscreen,
            None => self.pane.as_ref().is_some_and(|pane| !pane.hidden),
        };
        match (open, panel.or_else(|| self.pane_page())) {
            (true, Some(page)) if shown => window.focus(&page.focus_handle(cx), cx),
            // The keyboard does not stay with a page that is hidden.
            (false, _) if had_focus => self.focus_page(window, cx),
            _ => {}
        }
        cx.notify();
    }

    /// Whether the right rail is out: the pane's column, or the extension
    /// panel's own column in a window with no pane, which is always out.
    pub(in crate::browser) fn rail_shows(&self) -> bool {
        self.pane.is_none() || self.pane_shows()
    }

    /// Brings the right rail out if it is put away: an extension asked for
    /// its panel, which lives there.
    pub(in crate::browser) fn show_rail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane.as_ref().is_some_and(|pane| !pane.open) {
            self.toggle_pane(window, cx);
        }
    }

    /// Whether the pane's page or its address field has the keyboard.
    pub(super) fn pane_has_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        let Some(pane) = self.pane.as_ref().filter(|pane| pane.open) else {
            return false;
        };
        pane.address_focus.is_focused(window)
            || pane
                .tab
                .webview
                .as_ref()
                .is_some_and(|page| page.focus_handle(cx).contains_focused(window, cx))
    }

    /// The page the page commands act on: the pane's while it has the
    /// keyboard, and the tab's otherwise.
    pub(super) fn focused_page(&self, window: &Window, cx: &gpui::App) -> Option<Entity<Webview>> {
        if self.pane_has_focus(window, cx) {
            return self.pane_page();
        }
        self.active_webview()
    }

    /// Back, Forward and Reload: to whichever page has the keyboard. A
    /// crashed page comes back to life doing that.
    pub(super) fn navigate_focused(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&Webview),
    ) {
        if self.pane_has_focus(window, cx) {
            if let Some(id) = self.pane_id() {
                self.clear_crash(id, cx);
            }
            if let Some(page) = self.pane_page() {
                f(page.read(cx));
            }
            return;
        }
        self.navigate_page(cx, f);
    }

    /// Zoom and Stop: to whichever page has the keyboard.
    pub(super) fn with_focused_page(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&Webview),
    ) {
        if let Some(page) = self.focused_page(window, cx) {
            f(page.read(cx));
        }
    }

    /// The page the find bar searches.
    pub(super) fn find_page(&self) -> Option<Entity<Webview>> {
        match self.pane.as_ref() {
            Some(pane) if pane.finding && pane.open => pane.tab.webview.clone(),
            _ => self.active_webview(),
        }
    }

    /// Keeps the pane's page hidden while it should not show, and shown
    /// while it should. Tabs and spaces never touch it; this is the one
    /// place that does. Runs on every render.
    pub(super) fn sync_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page_fullscreen = self.is_page_fullscreen();
        let panel = self.rail_panel(window, cx).map(|(_, page)| page);
        let Some(pane) = self.pane.as_mut() else {
            return;
        };
        if pane.keys.is_empty() {
            pane.keys = window.keystroke_text_for(&TogglePane).into();
        }
        // An extension's panel in the rail shows while the rail does.
        match &panel {
            Some(page) => {
                let hidden = pane_hidden(pane.open, page_fullscreen, false, false);
                let told = (page.entity_id(), hidden);
                if pane.panel_hidden != Some(told) {
                    pane.panel_hidden = Some(told);
                    let page = page.clone();
                    cx.defer_in(window, move |_, _, cx| page.read(cx).set_hidden(hidden));
                }
            }
            None => pane.panel_hidden = None,
        }
        let crashed = pane.tab.crashed.is_some();
        let hidden = pane_hidden(pane.open, page_fullscreen, crashed, panel.is_some());
        if hidden == pane.hidden {
            return;
        }
        pane.hidden = hidden;
        let Some(page) = pane.tab.webview.clone() else {
            return;
        };
        // Not from inside rendering: CEF may run the message loop.
        cx.defer_in(window, move |_, _, cx| page.read(cx).set_hidden(hidden));
    }

    /// Whether the pane is laid out beside the tab's page this frame.
    pub(super) fn pane_shows(&self) -> bool {
        self.pane.as_ref().is_some_and(|pane| pane.open)
            && !self.is_page_fullscreen()
            && !self.onboarding
    }

    // Dragging the gap

    fn start_pane_resize(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(pane) = self.pane.as_mut() else {
            return;
        };
        let width = pane.width.clamp(PANE_MIN_WIDTH, pane.room);
        pane.resizing = Some(f32::from(event.position.x) + width);
        cx.notify();
    }

    /// The pointer moved, perhaps with the gap in hand.
    pub(super) fn resize_pane_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(pane) = self.pane.as_mut() else {
            return;
        };
        let Some(grab) = pane.resizing else {
            return;
        };
        pane.width = (grab - f32::from(x)).clamp(PANE_MIN_WIDTH, pane.room);
        cx.notify();
    }

    pub(super) fn finish_pane_resize(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = self.pane.as_mut() else {
            return;
        };
        if pane.resizing.take().is_some() {
            crate::prefs::set_pane_width(pane.width);
            cx.notify();
        }
    }

    // The address field

    /// Cmd-L in the pane, a click on its address, or its folded address's
    /// button: the field takes the keyboard with the address selected.
    pub(super) fn edit_pane_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self
            .pane_page()
            .map(|page| page.read(cx).url())
            .unwrap_or_default();
        let Some(pane) = self.pane.as_mut().filter(|pane| pane.open) else {
            return;
        };
        pane.address = Some(LineEdit::new(url, true));
        window.focus(&pane.address_focus.clone(), cx);
        cx.notify();
    }

    fn on_pane_address_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = self.pane.as_mut().and_then(|pane| pane.address.as_mut()) else {
            return;
        };
        match edit.handle_key(&event.keystroke) {
            EditOutcome::Submit { .. } => {
                let text = edit.text.clone();
                self.go_in_pane(&text, window, cx);
            }
            EditOutcome::Cancel => {
                if let Some(pane) = self.pane.as_mut() {
                    pane.address = None;
                }
                if let Some(page) = self.pane_page() {
                    window.focus(&page.focus_handle(cx), cx);
                }
            }
            EditOutcome::Edited => {}
            EditOutcome::Ignored => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Takes the pane's page to what was typed: an address if it is one,
    /// and a search otherwise. The browser's own pages open on the left.
    fn go_in_pane(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let engine = crate::settings::current().engine();
        let Some(mut url) = crate::url::normalize_url(text, &engine) else {
            return;
        };
        // A javascript: address would run in whatever site the pane shows.
        if crate::url::is_script_url(&url) {
            url = engine.url(text.trim());
        }
        if let Some(pane) = self.pane.as_mut() {
            pane.address = None;
        }
        if let Some(name) = crate::url::own_page(&url) {
            self.open_own_page(name, window, cx);
            return;
        }
        if let Some(id) = self.pane_id() {
            self.clear_crash(id, cx);
        }
        if let Some(page) = self.pane_page() {
            page.read(cx).load_url(&url);
            window.focus(&page.focus_handle(cx), cx);
        }
    }

    // Drawing

    /// The pane as it shows beside the tab's page: the gap to drag, and the
    /// column of toolbar and page. `beside` is what the window gives to the
    /// left of the tab's page. `strips` go between the toolbar and the page:
    /// what the pane's page is waiting on, and its find bar.
    pub(super) fn render_pane(
        &mut self,
        beside: f32,
        strips: Vec<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(Stateful<gpui::Div>, gpui::Div)> {
        if !self.pane_shows() {
            return None;
        }
        let window_width = f32::from(window.viewport_size().width);
        let pane = self.pane.as_mut()?;
        pane.room = pane_room(window_width, beside);
        let width = clamp_pane_width(pane.width, window_width, beside);
        let resizing = pane.resizing.is_some();
        let crashed = pane.tab.crashed;
        let page = pane.tab.webview.clone();
        let id = pane.tab.id;
        let gap = div()
            .id("pane-gap")
            .role(Role::Splitter)
            .aria_label("Resize Right Pane")
            .group("pane-gap")
            .flex_shrink_0()
            .w(px(PAGE_GAP))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor(CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.start_pane_resize(event, cx);
                }),
            )
            // A grip, lit while the pointer or the hand is on the gap.
            .child(
                div()
                    .w(px(2.))
                    .h(px(36.))
                    .rounded_full()
                    .bg(rgba(colors().text_faint))
                    .when(!resizing, |grip| {
                        grip.opacity(0.)
                            .group_hover("pane-gap", |grip| grip.opacity(1.))
                    }),
            );
        // An extension's side panel, such as Claude in Chrome's, takes the
        // rail in place of the pane's page while it is open, as Chrome's
        // side panel does. Closing it brings the pane's page back.
        if let Some((name, panel)) = self.rail_panel(window, cx) {
            let column = div()
                .flex_shrink_0()
                .w(px(width))
                .h_full()
                .flex()
                .flex_col()
                .child(self.render_panel_toolbar(name, width, cx))
                .child(div().relative().flex_1().min_h_0().child(panel));
            return Some((gap, column));
        }
        let body = match (crashed, page) {
            (Some(kind), _) => self.crash_card(id, kind, cx),
            (None, Some(page)) => {
                if page.read(cx).corner_radius() != px(PAGE_RADIUS) {
                    page.update(cx, |page, cx| {
                        page.set_corner_radius(px(PAGE_RADIUS));
                        cx.notify();
                    });
                }
                self.render_page(page, PAGE_RADIUS, cx).into_any_element()
            }
            (None, None) => div().size_full().into_any_element(),
        };
        let column = div()
            .flex_shrink_0()
            .w(px(width))
            .h_full()
            .flex()
            .flex_col()
            .child(self.render_pane_toolbar(width, cx))
            .children(strips)
            .child(div().relative().flex_1().min_h_0().child(body));
        Some((gap, column))
    }

    /// Over an extension's panel in the rail: its name, the button that
    /// closes it, and the pill.
    fn render_panel_toolbar(
        &self,
        name: SharedString,
        width: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let label = SharedString::from(format!("Close {name}"));
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .h(px(TOOLBAR_HEIGHT))
            .pb(px(4.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(8.))
                    .text_size(px(13.))
                    .text_color(rgba(colors().text_dim))
                    .truncate()
                    .child(name),
            )
            .child(
                self.icon_button("rail-panel-close", "x", true, cx, |this, window, cx| {
                    this.close_rail_panel(window, cx)
                })
                .aria_label(label),
            )
            .child(self.render_pill(true, width < NARROW, cx))
    }

    /// Back, forward, reload, the address, and the pill at the far end,
    /// which is the window's top right.
    fn render_pane_toolbar(&self, width: f32, cx: &mut Context<Self>) -> gpui::Div {
        let Some(pane) = self.pane.as_ref() else {
            return div();
        };
        let narrow = width < NARROW;
        let editing = pane.address.is_some();
        let (can_go_back, can_go_forward, loading, url) = match pane.tab.webview.as_ref() {
            Some(page) => {
                let page = page.read(cx);
                (
                    page.can_go_back(),
                    page.can_go_forward(),
                    page.is_loading(),
                    page.url(),
                )
            }
            None => (false, false, false, String::new()),
        };
        // Typing in a narrow pane, the field takes the room of the buttons.
        let buttons = (!(narrow && editing)).then(|| {
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(2.))
                .child(
                    self.icon_button(
                        "pane-back",
                        "arrow-left",
                        can_go_back,
                        cx,
                        |this, window, cx| this.pane_go(window, cx, |page| page.go_back()),
                    )
                    .aria_label("Back"),
                )
                .child(
                    self.icon_button(
                        "pane-forward",
                        "arrow-right",
                        can_go_forward,
                        cx,
                        |this, window, cx| this.pane_go(window, cx, |page| page.go_forward()),
                    )
                    .aria_label("Forward"),
                )
                .child(
                    self.icon_button(
                        "pane-reload",
                        if loading { "x" } else { "arrow-clockwise" },
                        pane.tab.webview.is_some(),
                        cx,
                        |this, window, cx| {
                            this.pane_go(window, cx, |page| {
                                if page.is_loading() {
                                    page.stop();
                                } else {
                                    page.reload();
                                }
                            })
                        },
                    )
                    .aria_label(if loading { "Stop" } else { "Reload" }),
                )
        });
        let address = match (&pane.address, narrow) {
            (Some(edit), _) => Some(
                glass(div())
                    .id("pane-address")
                    .track_focus(&pane.address_focus)
                    .key_context("PaneAddress")
                    .on_key_down(cx.listener(Self::on_pane_address_key))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .h(px(28.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .text_size(px(13.))
                    .child(Self::render_field_text(edit, "Search or enter address"))
                    .into_any_element(),
            ),
            (None, false) => {
                let shown = crate::extensions::display_url(&url);
                Some(
                    glass(div())
                        .id("pane-address")
                        .role(Role::Button)
                        .aria_label(SharedString::from(format!("Right pane address: {shown}")))
                        .track_focus(&pane.address_focus)
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .h(px(28.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .text_size(px(13.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(colors().glass_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.edit_pane_address(window, cx)),
                        )
                        .child(div().flex_1().min_w_0().child(Self::render_url(&shown)))
                        .into_any_element(),
                )
            }
            // Narrow, the address folds into a button that opens it.
            (None, true) => Some(
                self.icon_button(
                    "pane-address-button",
                    "search",
                    true,
                    cx,
                    |this, window, cx| this.edit_pane_address(window, cx),
                )
                .track_focus(&pane.address_focus)
                .aria_label("Right Pane Address")
                .into_any_element(),
            ),
        };
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .h(px(TOOLBAR_HEIGHT))
            .pb(px(4.))
            .children(buttons)
            .when(narrow && !editing, |bar| bar.child(div().flex_1()))
            .children(address)
            .child(self.render_pill(true, narrow, cx))
    }

    /// The pane toolbar's own buttons act on the pane's page, whatever has
    /// the keyboard.
    fn pane_go(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&Webview)) {
        if let Some(id) = self.pane_id() {
            self.clear_crash(id, cx);
        }
        if let Some(page) = self.pane_page() {
            f(page.read(cx));
            window.focus(&page.focus_handle(cx), cx);
        }
    }

    /// The Rings pill: a ringed planet and the name, filled while the pane
    /// is open and drawn in outline while it is closed; the icon alone when
    /// there is little room. Under the pointer it shows its shortcut, in
    /// the pill itself, since nothing gpui draws can show over a page.
    fn render_pill(&self, open: bool, narrow: bool, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let palette = colors();
        let ink = if open {
            palette.on_accent
        } else {
            palette.text
        };
        let keys = self
            .pane
            .as_ref()
            .map(|pane| pane.keys.clone())
            .unwrap_or_default();
        let hovered = self.pane.as_ref().is_some_and(|pane| pane.pill_hovered);
        let label = SharedString::from(format!("Toggle Right Pane ({keys})"));
        let pill = div()
            .id(if open {
                "pane-pill"
            } else {
                "pane-pill-closed"
            })
            .role(Role::Button)
            .aria_label(label)
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.))
            .h(px(PILL_HEIGHT))
            .px(px(if narrow { 6. } else { 10. }))
            .rounded_full()
            .text_size(px(13.))
            .text_color(rgba(ink))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.toggle_pane(window, cx);
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if let Some(pane) = this.pane.as_mut() {
                    if pane.pill_hovered != *hovered {
                        pane.pill_hovered = *hovered;
                        cx.notify();
                    }
                }
            }))
            .child(icon("planet", rgba(ink)))
            .when(!narrow, |pill| pill.child("Rings"))
            .when(hovered, |pill| {
                pill.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgba(if open {
                            palette.on_accent
                        } else {
                            palette.text_dim
                        }))
                        .child(keys),
                )
            });
        if open {
            pill.bg(rgba(palette.accent))
                .hover(|style| style.opacity(0.9))
        } else {
            pill.border_1()
                .border_color(rgba(palette.text_faint))
                .bg(rgba(palette.glass_over_page))
                .hover(|style| style.bg(rgba(palette.glass_hover)))
        }
    }

    /// While the pane is closed: the pill at the tab page's top right,
    /// inset, over a hole of its own in the page. Drawn inside the page's
    /// box, which places it.
    pub(super) fn render_closed_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pane = self.pane.as_ref()?;
        if pane.open || self.is_page_fullscreen() || self.onboarding {
            return None;
        }
        let cell = pane.pill.clone();
        let locate = canvas(
            move |bounds: Bounds<Pixels>, window, _| {
                if cell.get() != Some(bounds) {
                    cell.set(Some(bounds));
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        Some(
            div()
                .absolute()
                .top(px(PILL_INSET))
                .right(px(PILL_INSET))
                .child(self.render_pill(false, false, cx).relative().child(locate))
                .into_any_element(),
        )
    }

    /// The hole the closed pill needs in the page, where it was a frame ago.
    pub(super) fn pill_spot(&self) -> Option<(Bounds<Pixels>, Pixels)> {
        let pane = self.pane.as_ref()?;
        if pane.open || self.is_page_fullscreen() || self.onboarding {
            pane.pill.set(None);
            return None;
        }
        pane.pill.get().map(|place| (place, px(PILL_HEIGHT / 2.)))
    }

    /// What the pane's page asks for leave to use, such as the microphone.
    pub(super) fn render_pane_permission_prompt(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pane = self.pane.as_ref()?;
        let tab = pane.tab.id;
        let request = pane
            .tab
            .webview
            .as_ref()?
            .read(cx)
            .permission_requests()
            .into_iter()
            .next()?;
        self.calls.saw_prompt(tab, request.id);
        let browser = cx.entity().downgrade();
        let answer = move |request, allow, cx: &mut gpui::App| {
            browser
                .update(cx, |this, cx| this.answer_request(tab, request, allow, cx))
                .ok();
        };
        Some(Self::render_request(&request, false, answer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pane_keeps_to_its_narrowest_and_leaves_the_page_its_own() {
        // Room to spare: as wanted.
        assert_eq!(clamp_pane_width(420., 1400., 250.), 420.);
        // Never under 200.
        assert_eq!(clamp_pane_width(120., 1400., 250.), PANE_MIN_WIDTH);
        // Never so wide the page goes under its narrowest.
        assert_eq!(
            clamp_pane_width(900., 1200., 250.),
            1200. - 250. - PAGE_MIN_WIDTH
        );
        // A window too small for both: the pane keeps its narrowest.
        assert_eq!(clamp_pane_width(420., 500., 250.), PANE_MIN_WIDTH);
        // With the sidebar away the page has more to give.
        assert_eq!(clamp_pane_width(900., 1200., 0.), 800.);
    }

    #[test]
    fn a_switch_never_puts_the_pane_away() {
        let pane = Some(99);
        // Another tab: the one showing goes.
        assert_eq!(page_put_away(Some(1), 2, false, pane), Some(1));
        // The same tab, or its other half: nothing goes.
        assert_eq!(page_put_away(Some(1), 1, false, pane), None);
        assert_eq!(page_put_away(Some(1), 2, true, pane), None);
        // Nothing showing: nothing goes.
        assert_eq!(page_put_away(None, 2, false, pane), None);
        // The pane is never what goes, whatever is asked for.
        assert_eq!(page_put_away(pane, 2, false, pane), None);
        // No pane: as before.
        assert_eq!(page_put_away(Some(1), 2, false, None), Some(1));
    }

    #[test]
    fn the_pane_hides_only_for_its_own_reasons() {
        assert!(!pane_hidden(true, false, false, false));
        assert!(pane_hidden(false, false, false, false));
        assert!(pane_hidden(true, true, false, false));
        assert!(pane_hidden(true, false, true, false));
        // An extension's panel in the rail covers the pane's page.
        assert!(pane_hidden(true, false, false, true));
    }
}
