//! Shows the windows of other programs in the interface.
//!
//! They stay windows of their own: this only puts them in front of ours or behind it, and
//! moves them along. As children they would share our input queue and end with us.
//! Everything here but `find` belongs to the main thread, which owns our window.
#![allow(unsafe_code)]

use crate::apps::Area;
use hl_daemon::programs::{self, Found};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::time::{Duration, Instant};
use tauri::WebviewWindow;
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWINDOWATTRIBUTE, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

pub const AVAILABLE: bool = true;
const SUBCLASS: usize = 1;
/// A program that just started may still put its window where it was last time.
const SETTLING: Duration = Duration::from_secs(3);
/// How far a window may be off, in pixels, before it counts as taken away.
const NEAR: i32 = 24;

/// What decides whether a window is the main one of its program.
#[derive(Clone, Copy, Default)]
struct Seen {
    window: isize,
    visible: bool,
    /// It belongs to another window, or is a tool or an overlay.
    minor: bool,
    titled: bool,
    /// Windows hides it, for example because it is on another virtual desktop.
    cloaked: bool,
    /// It stays on top of all others, as small companion windows do.
    topmost: bool,
}

/// The most recent main window, given all of a program from front to back.
fn pick(seen: &[Seen]) -> Option<isize> {
    let main = |seen: &&Seen| seen.visible && !seen.minor && seen.titled && !seen.cloaked;
    let mut windows: Vec<&Seen> = seen.iter().filter(main).collect();
    windows.sort_by_key(|seen| seen.topmost);
    windows.first().map(|seen| seen.window)
}

/// Where a window belongs on the screen, given our client area there.
fn target(area: Option<Area>, client: RECT, shown: bool) -> RECT {
    let Some(area) = area else {
        return client;
    };
    #[allow(clippy::cast_possible_truncation)]
    let pixels = |length: f64| length.round() as i32;
    let left = client.left + pixels(area.x);
    let top = client.top + pixels(area.y);
    let place = RECT {
        left,
        top,
        right: left + pixels(area.width).max(1),
        bottom: top + pixels(area.height).max(1),
    };
    if shown {
        return place;
    }
    // Our window may have shrunk since. One behind it must not stick out.
    let left = place.left.clamp(client.left, client.right);
    let top = place.top.clamp(client.top, client.bottom);
    RECT {
        left,
        top,
        right: place.right.clamp(left, client.right.max(left)),
        bottom: place.bottom.clamp(top, client.bottom.max(top)),
    }
}

/// Adds the invisible borders, given where a window is and what can be seen of it.
fn with_borders(place: RECT, window: RECT, visible: RECT) -> RECT {
    let border = |width: i32| if (0..=64).contains(&width) { width } else { 0 };
    RECT {
        left: place.left - border(visible.left - window.left),
        top: place.top - border(visible.top - window.top),
        right: place.right + border(window.right - visible.right),
        bottom: place.bottom + border(window.bottom - visible.bottom),
    }
}

fn near(a: RECT, b: RECT) -> bool {
    [
        a.left - b.left,
        a.top - b.top,
        a.right - b.right,
        a.bottom - b.bottom,
    ]
    .iter()
    .all(|off| off.abs() <= NEAR)
}

fn overlap(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn rect(window: HWND) -> RECT {
    let mut rect = RECT::default();
    let _ = unsafe { GetWindowRect(window, &raw mut rect) };
    rect
}

/// Our client area on the screen.
fn client(window: HWND) -> RECT {
    let (mut rect, mut origin) = (RECT::default(), POINT::default());
    unsafe {
        let _ = GetClientRect(window, &raw mut rect);
        let _ = ClientToScreen(window, &raw mut origin);
    }
    RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x + rect.right,
        bottom: origin.y + rect.bottom,
    }
}

fn attribute<T: Default>(window: HWND, which: DWMWINDOWATTRIBUTE) -> Option<T> {
    let mut value = T::default();
    let size = u32::try_from(size_of::<T>()).ok()?;
    unsafe { DwmGetWindowAttribute(window, which, (&raw mut value).cast::<c_void>(), size) }
        .ok()?;
    Some(value)
}

fn cloaked(window: HWND) -> bool {
    attribute::<u32>(window, DWMWA_CLOAKED).is_some_and(|why| why != 0)
}

fn style(window: HWND) -> WINDOW_EX_STYLE {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32)
}

fn topmost(window: HWND) -> bool {
    style(window).contains(WS_EX_TOPMOST)
}

fn visible(window: HWND) -> bool {
    unsafe { IsWindowVisible(window) }.as_bool()
}

fn minimized(window: HWND) -> bool {
    unsafe { IsIconic(window) }.as_bool()
}

fn maximized(window: HWND) -> bool {
    unsafe { IsZoomed(window) }.as_bool()
}

fn above(window: HWND) -> Option<HWND> {
    unsafe { GetWindow(window, GW_HWNDPREV) }.ok()
}

/// Waiting for a program that hangs would make this one hang.
fn answers(window: HWND) -> bool {
    unsafe { IsWindow(Some(window)).as_bool() && !IsHungAppWindow(window).as_bool() }
}

fn owner(window: HWND) -> HWND {
    unsafe { GetAncestor(window, GA_ROOTOWNER) }
}

fn in_front() -> HWND {
    unsafe { GetForegroundWindow() }
}

/// Puts a window right behind another one, at a place, or both. Never activates it.
fn put(window: HWND, after: Option<HWND>, place: Option<RECT>) -> windows::core::Result<()> {
    let mut flags = SWP_NOACTIVATE;
    if after.is_none() {
        flags |= SWP_NOZORDER;
    }
    if place.is_none() {
        flags |= SWP_NOMOVE | SWP_NOSIZE;
    }
    let to = place.unwrap_or_default();
    let (width, height) = (to.right - to.left, to.bottom - to.top);
    unsafe { SetWindowPos(window, after, to.left, to.top, width, height, flags) }
}

fn placement(window: HWND) -> WINDOWPLACEMENT {
    let mut placement = WINDOWPLACEMENT {
        length: u32::try_from(size_of::<WINDOWPLACEMENT>()).unwrap_or_default(),
        ..WINDOWPLACEMENT::default()
    };
    let _ = unsafe { GetWindowPlacement(window, &raw mut placement) };
    placement
}

#[allow(clippy::cast_sign_loss)]
fn place_as(window: HWND, mut placement: WINDOWPLACEMENT, how: SHOW_WINDOW_CMD) {
    placement.showCmd = how.0 as u32;
    let _ = unsafe { SetWindowPlacement(window, &raw const placement) };
}

/// The main window of a program that is open.
pub fn find(program: &Found) -> Option<isize> {
    unsafe extern "system" fn next(window: HWND, all: LPARAM) -> BOOL {
        // SAFETY: the vector below outlives the call that this is for.
        unsafe { &mut *(all.0 as *mut Vec<HWND>) }.push(window);
        true.into()
    }
    let mut all: Vec<HWND> = Vec::new();
    let _ = unsafe { EnumWindows(Some(next), LPARAM(&raw mut all as isize)) };
    let mut ours: HashMap<u32, bool> = HashMap::from([(std::process::id(), false)]);
    let mut seen = Vec::new();
    for window in all.into_iter().filter(|window| visible(*window)) {
        let mut process = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&raw mut process)) };
        let owned = *ours.entry(process).or_insert_with(|| {
            programs::executable(process).is_some_and(|file| program.owns(&file))
        });
        if owned {
            seen.push(look(window));
        }
    }
    pick(&seen)
}

fn look(window: HWND) -> Seen {
    Seen {
        window: window.0 as isize,
        visible: visible(window),
        minor: unsafe { GetWindow(window, GW_OWNER) }.is_ok_and(|owner| !owner.is_invalid())
            || style(window).0 & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0 != 0,
        titled: unsafe { GetWindowTextLengthW(window) } > 0,
        cloaked: cloaked(window),
        topmost: topmost(window),
    }
}

struct Hook(HWINEVENTHOOK);

impl Hook {
    /// Reports events of one thread, through our message loop.
    fn new(from: u32, to: u32, (process, thread): (u32, u32)) -> Self {
        Self(unsafe {
            SetWinEventHook(
                from,
                to,
                None,
                Some(heard),
                process,
                thread,
                WINEVENT_OUTOFCONTEXT,
            )
        })
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWinEvent(self.0) };
    }
}

struct Docked {
    id: String,
    window: HWND,
    /// Where it belongs in our window. Without one, it has not been shown yet.
    area: Option<Area>,
    before: WINDOWPLACEMENT,
    /// Where it really was. A window at the side of a screen has another normal position.
    was: RECT,
    was_topmost: bool,
    /// Where it ended up. Programs have a smallest size.
    settled: RECT,
    since: Instant,
    /// Minimized together with our window.
    down: bool,
    /// The user holds it.
    held: bool,
    _hooks: [Hook; 2],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// Back to where it was, behind our window.
    Behind,
    /// Back to where it was, for the user to go on with.
    Front,
    /// The user has put it somewhere.
    AsItIs,
}

#[derive(Default)]
struct Dock {
    ours: HWND,
    shown: Option<String>,
    all: Vec<Docked>,
    /// Our client area when the windows were last moved along.
    client: RECT,
}

enum Event {
    /// Our window has moved or changed.
    Ours,
    Theirs(HWND, u32),
}

thread_local! {
    static DOCK: RefCell<Dock> = RefCell::default();
    /// The window in front of ours.
    static FRONT: Cell<HWND> = Cell::default();
    static EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
}

fn with<T>(act: impl FnOnce(&mut Dock) -> T) -> T {
    let result = DOCK.with_borrow_mut(act);
    work();
    result
}

/// Handles events, unless one of our own calls caused this one. That call goes on to do so.
fn work() {
    DOCK.with(|dock| {
        while let Ok(mut dock) = dock.try_borrow_mut() {
            let Some(event) = EVENTS.with_borrow_mut(VecDeque::pop_front) else {
                return;
            };
            match event {
                Event::Ours => dock.follow(),
                Event::Theirs(window, event) => dock.react(window, event),
            }
        }
    });
}

unsafe extern "system" fn heard(
    _: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if object == OBJID_WINDOW.0 && child == 0 {
        EVENTS.with_borrow_mut(|events| events.push_back(Event::Theirs(window, event)));
        work();
    }
}

/// Whether a window is right in front of ours, but for hidden windows and our own popups.
fn faces(front: HWND, ours: HWND) -> bool {
    let mut next = above(ours);
    while let Some(window) = next.filter(|window| !visible(*window) || owner(*window) == ours) {
        next = above(window);
    }
    next == Some(front)
}

/// Whether another program's window covers the shown one, so that both of ours must come up.
fn covered(front: HWND, ours: HWND) -> bool {
    let area = rect(ours);
    let mut next = above(front);
    while let Some(window) = next {
        if visible(window)
            && !topmost(window)
            && !minimized(window)
            && owner(window) != owner(front)
            && !cloaked(window)
            && overlap(rect(window), area)
        {
            return true;
        }
        next = above(window);
    }
    false
}

/// Sees what happens to our window.
unsafe extern "system" fn watch(
    window: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    let result = unsafe { DefSubclassProc(window, message, w, l) };
    match message {
        WM_WINDOWPOSCHANGING => {
            // SAFETY: Windows passes this structure with the message.
            let change = unsafe { &mut *(l.0 as *mut WINDOWPOS) };
            let front = FRONT.get();
            // A click on the interface would cover the shown window until `follow` is done.
            // Where ours was to go can't be told: Windows may name a popup of ours here.
            if !change.flags.contains(SWP_NOZORDER)
                && !front.is_invalid()
                && faces(front, window)
                && !covered(front, window)
            {
                change.hwndInsertAfter = front;
            }
        }
        // Our own calls take care of what they change.
        WM_WINDOWPOSCHANGED if DOCK.with(|dock| dock.try_borrow_mut().is_ok()) => {
            EVENTS.with_borrow_mut(|events| events.push_back(Event::Ours));
            work();
        }
        _ => {}
    }
    result
}

impl Dock {
    fn index(&self, id: &str) -> Option<usize> {
        self.all.iter().position(|docked| docked.id == id)
    }

    fn show(&mut self, id: Option<String>) {
        self.shown = id;
        let front = self.shown.as_deref().and_then(|id| self.index(id));
        FRONT.set(front.map_or_else(HWND::default, |index| self.all[index].window));
    }

    fn shows(&self, index: usize) -> bool {
        self.shown.as_deref() == Some(self.all[index].id.as_str())
    }

    fn add(&mut self, id: &str, window: HWND, area: Option<Area>) -> windows::core::Result<()> {
        // Also finds out whether it may be moved at all.
        put(window, Some(self.ours), None)?;
        let mut process = 0;
        let thread = unsafe { GetWindowThreadProcessId(window, Some(&raw mut process)) };
        let source = (process, thread);
        let docked = Docked {
            id: id.to_owned(),
            window,
            area,
            before: placement(window),
            was: rect(window),
            was_topmost: topmost(window),
            settled: rect(window),
            since: Instant::now(),
            down: false,
            held: false,
            _hooks: [
                Hook::new(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, source),
                Hook::new(EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, source),
            ],
        };
        self.all.push(docked);
        let index = self.all.len() - 1;
        self.place(index, area)
            .inspect_err(|_| self.release(index, Release::Behind))
    }

    fn place(&mut self, index: usize, area: Option<Area>) -> windows::core::Result<()> {
        if area.is_some() {
            self.all[index].area = area;
            let before = self.shown.as_deref().and_then(|id| self.index(id));
            self.show(Some(self.all[index].id.clone()));
            let result = self.settle(index);
            if let Some(before) = before.filter(|before| *before != index) {
                self.settle(before)?;
            }
            return result;
        }
        if self.shows(index) {
            self.show(None);
        }
        self.settle(index)
    }

    /// Puts a window where it belongs: right in front of ours, or right behind it.
    fn settle(&mut self, index: usize) -> windows::core::Result<()> {
        let (ours, shown) = (self.ours, self.shows(index));
        let docked = &mut self.all[index];
        let window = docked.window;
        if minimized(ours) || !answers(window) {
            return Ok(());
        }
        if minimized(window) || maximized(window) {
            place_as(window, docked.before, SW_SHOWNOACTIVATE);
        }
        let place = target(docked.area, client(ours), shown);
        // Going behind ours first, it can change its size there unseen.
        let ready = shown && faces(window, ours);
        let after = (!ready).then_some(ours);
        // On a screen with another scale, a window changes its size once more by itself.
        for _ in 0..2 {
            let now = rect(window);
            let visible = attribute(window, DWMWA_EXTENDED_FRAME_BOUNDS).unwrap_or(now);
            let wanted = with_borders(place, now, visible);
            put(window, after, Some(wanted))?;
            docked.settled = rect(window);
            if docked.settled == wanted {
                break;
            }
        }
        if shown && !ready {
            put(ours, Some(window), None)?;
        }
        Ok(())
    }

    /// Our window has changed: takes the others along.
    fn follow(&mut self) {
        if minimized(self.ours) {
            for docked in &mut self.all {
                if !docked.down && !minimized(docked.window) && answers(docked.window) {
                    docked.down = true;
                    // The active one would stay active, and get what the user types.
                    let how = if owner(in_front()) == docked.window {
                        SW_MINIMIZE
                    } else {
                        SW_SHOWMINNOACTIVE
                    };
                    let _ = unsafe { ShowWindow(docked.window, how) };
                }
            }
            // Whatever its size is afterwards, they must come back.
            self.client = RECT::default();
            return;
        }
        let client = client(self.ours);
        let moved = std::mem::replace(&mut self.client, client) != client;
        for index in 0..self.all.len() {
            self.all[index].down = false;
            let behind = self.shows(index) && !faces(self.all[index].window, self.ours);
            if (moved || behind) && !self.all[index].held {
                let _ = self.settle(index);
            }
        }
    }

    fn react(&mut self, source: HWND, event: u32) {
        let window = if event == EVENT_SYSTEM_FOREGROUND {
            owner(source)
        } else {
            source
        };
        let Some(index) = self.all.iter().position(|docked| docked.window == window) else {
            return;
        };
        let shown = self.shows(index);
        let down = minimized(self.ours);
        let docked = &mut self.all[index];
        let new = docked.since.elapsed() < SETTLING;
        match event {
            EVENT_OBJECT_DESTROY => drop(self.forget(index)),
            EVENT_OBJECT_HIDE if !visible(window) => self.release(index, Release::AsItIs),
            EVENT_SYSTEM_FOREGROUND => {
                let front = in_front();
                if down || !(front.is_invalid() || owner(front) == window) {
                    // Minimizing ours activates it for a moment.
                } else if shown {
                    let _ = put(self.ours, Some(window), None);
                } else if new {
                    let _ = self.settle(index);
                } else {
                    self.release(index, Release::Front);
                }
            }
            EVENT_SYSTEM_MINIMIZESTART if !down && !docked.down && minimized(window) => {
                self.release(index, Release::AsItIs);
            }
            EVENT_SYSTEM_MINIMIZEEND if down && !minimized(window) => {
                docked.down = false;
                if shown {
                    self.restore_ours(window);
                } else {
                    self.release(index, Release::Front);
                }
            }
            EVENT_SYSTEM_MOVESIZESTART => docked.held = true,
            EVENT_SYSTEM_MOVESIZEEND => {
                docked.held = false;
                self.check(index, true);
            }
            EVENT_OBJECT_LOCATIONCHANGE if !docked.held => self.check(index, false),
            _ => {}
        }
    }

    /// Lets a window go that the user has put elsewhere.
    fn check(&mut self, index: usize, dragged: bool) {
        let docked = &mut self.all[index];
        let (window, new) = (docked.window, docked.since.elapsed() < SETTLING);
        if docked.down || minimized(window) || !visible(window) {
            return;
        }
        let now = rect(window);
        if now == docked.settled && !maximized(window) {
            return;
        }
        let stays = !maximized(window) && near(now, docked.settled);
        if stays && !dragged {
            // The program insists on this. Moving it back could go on forever.
            docked.settled = now;
        } else if stays || new {
            let _ = self.settle(index);
        } else {
            self.release(index, Release::AsItIs);
        }
    }

    /// The user brought up the shown window, which was minimized with ours.
    fn restore_ours(&mut self, front: HWND) {
        if placement(self.ours).flags.contains(WPF_RESTORETOMAXIMIZED) {
            let _ = unsafe { ShowWindow(self.ours, SW_SHOWMAXIMIZED) };
            let _ = unsafe { SetForegroundWindow(front) };
        } else {
            let _ = unsafe { ShowWindow(self.ours, SW_SHOWNOACTIVATE) };
        }
        self.follow();
    }

    fn forget(&mut self, index: usize) -> Docked {
        let docked = self.all.remove(index);
        if self.shown.as_ref() == Some(&docked.id) {
            self.show(None);
        }
        docked
    }

    fn release(&mut self, index: usize, how: Release) {
        let docked = self.forget(index);
        let window = docked.window;
        if !answers(window) {
            return;
        }
        let before = SHOW_WINDOW_CMD(i32::try_from(docked.before.showCmd).unwrap_or_default());
        if how == Release::AsItIs {
            // Its next normal position must not be the one in our window.
            let mut placement = docked.before;
            if !visible(window) {
                place_as(window, placement, SW_HIDE);
            } else if minimized(window) {
                if before == SW_SHOWMAXIMIZED {
                    placement.flags |= WPF_RESTORETOMAXIMIZED;
                }
                place_as(window, placement, SW_SHOWMINNOACTIVE);
            } else if maximized(window) {
                place_as(window, placement, SW_SHOWMAXIMIZED);
            }
            return;
        }
        let normal = before != SW_SHOWMAXIMIZED && before != SW_SHOWMINIMIZED;
        let place = match before {
            SW_SHOWMINIMIZED if how == Release::Behind => SW_SHOWMINNOACTIVE,
            SW_SHOWMINIMIZED if docked.before.flags.contains(WPF_RESTORETOMAXIMIZED) => {
                SW_SHOWMAXIMIZED
            }
            SW_SHOWMAXIMIZED => SW_SHOWMAXIMIZED,
            _ => SW_SHOWNOACTIVATE,
        };
        place_as(window, docked.before, place);
        let after = if docked.was_topmost {
            HWND_TOPMOST
        } else if how == Release::Behind && unsafe { IsWindow(Some(self.ours)) }.as_bool() {
            self.ours
        } else {
            HWND_TOP
        };
        let _ = put(window, Some(after), normal.then_some(docked.was));
        if how == Release::Front {
            let _ = unsafe { SetForegroundWindow(window) };
        }
    }
}

fn attach_to(window: HWND) -> bool {
    with(|dock| dock.ours = window);
    unsafe { SetWindowSubclass(window, Some(watch), SUBCLASS, 0) }.as_bool()
}

/// Names our window, before any other call here.
pub fn attach(window: &WebviewWindow) -> tauri::Result<()> {
    if !attach_to(window.hwnd()?) {
        eprintln!("cannot watch the window");
    }
    Ok(())
}

/// Takes a window in, at a place in ours or behind it.
pub fn dock(found: &Found, window: isize, area: Option<Area>) -> Result<(), String> {
    if place(found.id, area)? {
        return Ok(());
    }
    with(|dock| dock.add(found.id, HWND(window as *mut c_void), area)).map_err(|error| {
        if error.code() == E_ACCESSDENIED {
            format!(
                "{} runs as administrator, so it can't be shown here. Start it without that.",
                found.name
            )
        } else {
            format!(
                "{}'s window can't be shown here. {}",
                found.name,
                error.message()
            )
        }
    })
}

/// Moves a window, or hides it behind ours. Replies with whether it is here.
pub fn place(id: &str, area: Option<Area>) -> Result<bool, String> {
    with(|dock| {
        dock.index(id)
            .map(|index| dock.place(index, area))
            .transpose()
    })
    .map(|done| done.is_some())
    .map_err(|error| error.message())
}

/// The IDs of those that are here.
pub fn docked() -> Vec<String> {
    with(|dock| dock.all.iter().map(|docked| docked.id.clone()).collect())
}

/// Gives a window back to the desktop.
pub fn release(id: &str, how: Release) -> bool {
    with(|dock| {
        let index = dock.index(id);
        if let Some(index) = index {
            dock.release(index, how);
        }
        index.is_some()
    })
}

pub fn hide_all() {
    with(|dock| {
        if let Some(index) = dock.shown.as_deref().and_then(|id| dock.index(id)) {
            let _ = dock.place(index, None);
        }
    });
}

pub fn release_all() {
    with(|dock| {
        while !dock.all.is_empty() {
            dock.release(dock.all.len() - 1, Release::Behind);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader};
    use std::process::{Child, Command, Stdio};
    use windows::Win32::System::StationsAndDesktops::*;
    use windows::Win32::UI::Accessibility::NotifyWinEvent;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
    };
    use windows::core::{HSTRING, w};

    const ROLE: &str = "HYPERLATTICE_TEST_WINDOW";

    fn area(x: f64, y: f64, width: f64, height: f64) -> Area {
        Area {
            x,
            y,
            width,
            height,
        }
    }

    fn edges(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn picks_the_frontmost_main_window() {
        let main = Seen {
            visible: true,
            titled: true,
            ..Seen::default()
        };
        let seen = [
            Seen {
                window: 1,
                visible: false,
                ..main
            },
            Seen {
                window: 2,
                minor: true,
                ..main
            },
            Seen {
                window: 3,
                titled: false,
                ..main
            },
            Seen {
                window: 4,
                cloaked: true,
                ..main
            },
            Seen {
                window: 5,
                topmost: true,
                ..main
            },
            Seen { window: 6, ..main },
            Seen { window: 7, ..main },
        ];
        assert_eq!(pick(&seen), Some(6));
        assert_eq!(pick(&seen[..5]), Some(5));
        assert_eq!(pick(&seen[..4]), None);
    }

    #[test]
    fn finds_the_place_on_the_screen() {
        let client = edges(-1000, 100, 0, 700);
        let slot = Some(area(200.4, 50.5, 700.0, 500.0));
        assert_eq!(target(None, client, true), client);
        assert_eq!(target(slot, client, true), edges(-800, 151, -100, 651));
        let smaller = edges(-1000, 100, -600, 300);
        assert_eq!(target(slot, smaller, true), edges(-800, 151, -100, 651));
        assert_eq!(target(slot, smaller, false), edges(-800, 151, -600, 300));
        let tiny = edges(0, 0, 10, 10);
        assert_eq!(target(slot, tiny, false), edges(10, 10, 10, 10));
    }

    #[test]
    fn leaves_room_for_borders_that_cannot_be_seen() {
        let (place, window) = (edges(100, 100, 500, 400), edges(0, 0, 200, 200));
        assert_eq!(
            with_borders(place, window, edges(7, 0, 193, 193)),
            edges(93, 100, 507, 407)
        );
        assert_eq!(with_borders(place, window, window), place);
        // What a minimized window says about itself makes no sense.
        assert_eq!(
            with_borders(place, window, edges(-32000, -32000, 0, 0)),
            place
        );
    }

    #[test]
    fn tells_a_nudge_from_a_move() {
        let place = edges(0, 0, 500, 500);
        assert!(near(place, edges(3, -3, 503, 497)));
        assert!(!near(place, edges(100, 0, 600, 500)));
        assert!(!near(place, edges(0, 0, 500, 900)));
        assert!(overlap(place, edges(499, 499, 900, 900)));
        assert!(!overlap(place, edges(500, 0, 900, 500)));
    }

    /// Makes this thread's windows on a desktop that nobody sees, so that a test disturbs no one.
    fn use_desktop(name: &str) {
        const ALL: u32 = 0x1000_0000;
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let flags = DESKTOP_CONTROL_FLAGS(0);
            let desktop =
                CreateDesktopW(&HSTRING::from(name), None, None, flags, ALL, None).unwrap();
            SetThreadDesktop(desktop).unwrap();
        }
    }

    fn window(name: &str, place: RECT) -> HWND {
        let (width, height) = (place.right - place.left, place.bottom - place.top);
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                &HSTRING::from(name),
                WS_OVERLAPPEDWINDOW,
                place.left,
                place.top,
                width,
                height,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            window
        }
    }

    fn pump() {
        let mut message = MSG::default();
        unsafe {
            while PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&raw const message);
            }
        }
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            pump();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Handles what is still on its way.
    fn rest() {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(200) {
            pump();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The other program: this test's own, started again. Does nothing in a normal run.
    #[test]
    fn stands_in_for_another_program() {
        let Ok(desktop) = std::env::var(ROLE) else {
            return;
        };
        use_desktop(&desktop);
        let window = window("Stand-in", edges(120, 90, 620, 490));
        println!("\nwindow {}", window.0 as isize);
        let mut message = MSG::default();
        unsafe {
            while IsWindow(Some(window)).as_bool()
                && GetMessageW(&raw mut message, None, 0, 0).as_bool()
            {
                if message.message == WM_APP {
                    NotifyWinEvent(message.wParam.0 as u32, window, OBJID_WINDOW.0, 0);
                } else {
                    DispatchMessageW(&raw const message);
                }
            }
        }
    }

    struct Other {
        process: Child,
        window: HWND,
    }

    impl Drop for Other {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    impl Other {
        fn start(desktop: &str) -> Self {
            let mut process = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("windows::tests::stands_in_for_another_program")
                .env(ROLE, desktop)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let window = BufReader::new(process.stdout.take().unwrap())
                .lines()
                .map_while(Result::ok)
                .find_map(|line| line.strip_prefix("window ")?.parse::<isize>().ok())
                .unwrap();
            Self {
                process,
                window: HWND(window as *mut c_void),
            }
        }

        fn say(&self, event: u32) {
            unsafe {
                PostMessageW(Some(self.window), WM_APP, WPARAM(event as usize), LPARAM(0)).unwrap();
            }
        }
    }

    /// What can be seen of a window.
    fn seen(window: HWND) -> RECT {
        attribute(window, DWMWA_EXTENDED_FRAME_BOUNDS).unwrap_or_else(|| rect(window))
    }

    #[test]
    fn shows_the_window_of_another_program() {
        let desktop = format!("hyperlattice-test-{}", std::process::id());
        use_desktop(&desktop);
        let ours = window("Ours", edges(200, 150, 1000, 750));
        assert!(attach_to(ours));
        let (one, two) = (Other::start(&desktop), Other::start(&desktop));
        let (start, first, second) = (rect(one.window), one.window, two.window);
        println!("before {start:?}");
        let slot = Some(area(200.0, 50.0, 500.0, 400.0));
        let add = |id: &str, window, area| with(|dock| dock.add(id, window, area)).unwrap();
        // As if they had been here for a while.
        let age = || {
            with(|dock| {
                for docked in &mut dock.all {
                    docked.since -= SETTLING;
                }
            });
        };
        let is_behind = |window| {
            let mut next = above(window);
            while let Some(window) = next.filter(|window| *window != ours) {
                next = above(window);
            }
            next == Some(ours)
        };

        add("one", first, slot);
        println!("docked {:?}, seen {:?}", rect(first), seen(first));
        assert_eq!(seen(first), target(slot, client(ours), true));
        assert!(faces(first, ours));

        // A second one takes the place of the first, which waits behind our window.
        add("two", second, slot);
        assert!(faces(second, ours) && is_behind(first));
        assert!(
            visible(first),
            "a crash must not leave a window that can't be seen"
        );
        assert!(place("one", slot).unwrap());
        assert!(faces(first, ours) && is_behind(second));
        rest();
        assert_eq!(docked(), ["one", "two"]);

        // Our window comes up, as after a click: at once behind the shown one.
        // While the dock is busy, `follow` can't be what does it.
        with(|_| put(ours, Some(HWND_TOP), None)).unwrap();
        assert!(faces(first, ours));

        // Another window covered both, and ours comes up.
        let cover = window("Cover", edges(100, 100, 1100, 800));
        put(cover, Some(HWND_TOP), None).unwrap();
        put(ours, Some(HWND_TOP), None).unwrap();
        rest();
        assert!(faces(first, ours) && !is_behind(ours));
        assert!(!covered(first, ours));

        // The shown one comes up by itself.
        put(cover, Some(HWND_TOP), None).unwrap();
        put(first, Some(HWND_TOP), None).unwrap();
        assert!(!faces(first, ours));
        one.say(EVENT_SYSTEM_FOREGROUND);
        until("ours comes behind it", || faces(first, ours));

        // They move along and change size with the interface's room for them.
        put(ours, None, Some(edges(300, 200, 1050, 780))).unwrap();
        assert_eq!(seen(first), target(slot, client(ours), true));
        assert_eq!(seen(second), target(slot, client(ours), false));
        let wider = Some(area(150.0, 40.0, 550.0, 450.0));
        assert!(place("one", wider).unwrap());
        assert_eq!(seen(first), target(wider, client(ours), true));
        println!("moved along {:?}", rect(first));

        // They go down and come back with our window.
        age();
        unsafe {
            let _ = ShowWindow(ours, SW_SHOWMINNOACTIVE);
        }
        assert!(minimized(first) && minimized(second));
        rest();
        assert_eq!(docked(), ["one", "two"]);
        unsafe {
            let _ = ShowWindow(ours, SW_SHOWNOACTIVATE);
        }
        assert!(!minimized(first) && !minimized(second));
        assert_eq!(seen(first), target(wider, client(ours), true));
        assert!(faces(first, ours) && is_behind(second));
        rest();
        assert_eq!(docked(), ["one", "two"]);

        // The user brings up the shown one while ours is down.
        unsafe {
            let _ = ShowWindow(ours, SW_SHOWMINNOACTIVE);
            rest();
            let _ = ShowWindow(first, SW_SHOWNOACTIVATE);
        }
        until("ours comes back", || !minimized(ours) && faces(first, ours));
        rest();

        // A nudge is undone.
        with(|dock| dock.all[0].held = true);
        let at = rect(first);
        put(
            first,
            None,
            Some(edges(at.left + 9, at.top + 9, at.right + 9, at.bottom + 9)),
        )
        .unwrap();
        rest();
        one.say(EVENT_SYSTEM_MOVESIZEEND);
        until("it goes back", || rect(first) == at);

        // Given back, it is where it was.
        assert!(release("one", Release::Behind));
        println!("released {:?}", rect(first));
        assert_eq!(rect(first), start);
        assert!(is_behind(first));
        assert_eq!(docked(), ["two"]);

        // The user drags one away: it stays there.
        assert!(place("two", slot).unwrap());
        rest();
        age();
        let away = edges(20, 30, 420, 330);
        put(second, None, Some(away)).unwrap();
        until("it is let go", || docked().is_empty());
        assert_eq!(rect(second), away);

        // One that was maximized is so again, also after the user minimized it here.
        unsafe {
            let _ = ShowWindow(first, SW_SHOWMAXIMIZED);
        }
        add("one", first, slot);
        assert!(!maximized(first));
        assert_eq!(seen(first), target(slot, client(ours), true));
        release_all();
        assert!(maximized(first) && is_behind(first));
        add("one", first, slot);
        rest();
        age();
        unsafe {
            let _ = ShowWindow(first, SW_SHOWMINNOACTIVE);
        }
        until("it is let go", || docked().is_empty());
        assert!(minimized(first));
        unsafe {
            let _ = ShowWindow(first, SW_RESTORE);
        }
        assert!(maximized(first));

        // Maximized here, it is let go and stays so.
        unsafe {
            let _ = ShowWindow(first, SW_SHOWNOACTIVATE);
        }
        assert_eq!(rect(first), start);
        add("one", first, slot);
        rest();
        age();
        unsafe {
            let _ = ShowWindow(first, SW_SHOWMAXIMIZED);
        }
        until("it is let go", || docked().is_empty());
        assert!(maximized(first));
        assert_eq!(placement(first).rcNormalPosition, start);

        // The user brings up one that waits behind ours: it is let go too.
        let at = rect(second);
        add("two", second, None);
        assert!(is_behind(second));
        rest();
        age();
        two.say(EVENT_SYSTEM_FOREGROUND);
        until("it is let go", || docked().is_empty());
        assert!(rect(second) == at && !is_behind(second));

        // Its program ends.
        add("two", second, None);
        assert!(is_behind(second));
        drop(two);
        until("it is dropped", || docked().is_empty());
        assert!(FRONT.get().is_invalid());
    }
}
