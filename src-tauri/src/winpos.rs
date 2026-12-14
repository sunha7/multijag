// Best-effort placement of freshly started client windows (Windows only).
//
// After a client starts we watch for visible top-level windows that belong to its process tree
// (RuneLite's launcher exe starts a separate Java process, so the tree matters) and move them
// to the configured spot. Everything that decides *which* window is pure and unit-tested; the
// raw Win32 calls live in `sys`, with do-nothing stand-ins on other platforms.
use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::group::WindowPos;

/// Windows smaller than this are splash screens / tool windows, not the game window.
const MIN_W: i32 = 300;
const MIN_H: i32 = 200;
/// Give up if the client never shows a window.
const GIVE_UP: Duration = Duration::from_secs(120);
/// Stop watching this long after the last window we moved.
const SETTLE: Duration = Duration::from_secs(8);
/// RuneLite re-applies its own saved bounds shortly after opening, so push ours again.
const REAPPLY_AFTER: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(5)];

#[derive(Clone, Debug, PartialEq)]
pub struct WinInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub visible: bool,
    pub owned: bool,
    pub w: i32,
    pub h: i32,
}

/// `(pid, parent pid)` rows -> `root` plus everything started (directly or not) by it.
pub fn descendants(table: &[(u32, u32)], root: u32) -> HashSet<u32> {
    let mut set = HashSet::from([root]);
    loop {
        let before = set.len();
        for (pid, ppid) in table {
            if set.contains(ppid) {
                set.insert(*pid);
            }
        }
        if set.len() == before {
            return set;
        }
    }
}

fn candidate(w: &WinInfo, pids: &HashSet<u32>) -> bool {
    w.visible && !w.owned && pids.contains(&w.pid) && w.w >= MIN_W && w.h >= MIN_H
}

/// Game windows we haven't dealt with yet.
pub fn new_windows(all: &[WinInfo], pids: &HashSet<u32>, done: &HashSet<isize>) -> Vec<isize> {
    all.iter().filter(|w| candidate(w, pids) && !done.contains(&w.hwnd)).map(|w| w.hwnd).collect()
}

/// The biggest game window of the process tree.
pub fn main_window(all: &[WinInfo], pids: &HashSet<u32>) -> Option<isize> {
    all.iter().filter(|w| candidate(w, pids)).max_by_key(|w| w.w as i64 * w.h as i64).map(|w| w.hwnd)
}

/// Size to apply: both given, or fill the missing one from the current size; None = keep size.
pub fn target_size(pos: &WindowPos, current: (i32, i32)) -> Option<(i32, i32)> {
    match (pos.w, pos.h) {
        (None, None) => None,
        (w, h) => Some((w.map(|v| v as i32).unwrap_or(current.0), h.map(|v| v as i32).unwrap_or(current.1))),
    }
}

pub const SUPPORTED: bool = cfg!(windows);

fn apply(hwnd: isize, pos: &WindowPos) {
    let cur = sys::rect(hwnd).map(|(l, t, r, b)| (r - l, b - t)).unwrap_or((0, 0));
    sys::move_window(hwnd, pos.x, pos.y, target_size(pos, cur));
}

/// Watches the client started as `pid` and puts its window at `pos`. Returns immediately.
pub fn place_when_ready(pid: u32, pos: WindowPos) {
    if !SUPPORTED {
        return;
    }
    std::thread::spawn(move || {
        let start = Instant::now();
        let mut done: HashSet<isize> = HashSet::new();
        // window -> (time first moved, re-applications done)
        let mut moved: Vec<(isize, Instant, usize)> = Vec::new();
        let mut last_move: Option<Instant> = None;
        loop {
            let pids = descendants(&sys::process_table(), pid);
            let all = sys::windows();
            for h in new_windows(&all, &pids, &done) {
                apply(h, &pos);
                done.insert(h);
                moved.push((h, Instant::now(), 0));
                last_move = Some(Instant::now());
            }
            for (h, at, n) in &mut moved {
                if *n < REAPPLY_AFTER.len() && at.elapsed() >= REAPPLY_AFTER[*n] {
                    apply(*h, &pos);
                    *n += 1;
                }
            }
            let settled = last_move.is_some_and(|t| t.elapsed() > SETTLE) && moved.iter().all(|m| m.2 >= REAPPLY_AFTER.len());
            if settled || start.elapsed() > GIVE_UP {
                return;
            }
            std::thread::sleep(Duration::from_millis(400));
        }
    });
}

/// Current position/size of the main window of the client started as `pid`.
pub fn capture(pid: u32) -> Result<WindowPos, String> {
    if !SUPPORTED {
        return Err("Capturing window positions is only supported on Windows.".into());
    }
    let pids = descendants(&sys::process_table(), pid);
    let h = main_window(&sys::windows(), &pids).ok_or("Couldn't find that client's window (is it still starting?).")?;
    let (l, t, r, b) = sys::rect(h).ok_or("Couldn't read the window position.")?;
    Ok(WindowPos { x: l, y: t, w: Some((r - l).max(1) as u32), h: Some((b - t).max(1) as u32) })
}

#[cfg(windows)]
mod sys {
    use super::WinInfo;

    type Hwnd = isize;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct ProcessEntry32W {
        size: u32,
        usage: u32,
        pid: u32,
        heap_id: usize,
        module_id: u32,
        threads: u32,
        parent_pid: u32,
        pri_class_base: i32,
        flags: u32,
        exe_file: [u16; 260],
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(cb: unsafe extern "system" fn(Hwnd, isize) -> i32, lparam: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: Hwnd, pid: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: Hwnd) -> i32;
        fn GetWindow(hwnd: Hwnd, cmd: u32) -> Hwnd;
        fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
        fn SetWindowPos(hwnd: Hwnd, after: Hwnd, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        fn Process32FirstW(snap: isize, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snap: isize, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(h: isize) -> i32;
    }

    const GW_OWNER: u32 = 4;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const TH32CS_SNAPPROCESS: u32 = 0x2;
    const INVALID_HANDLE: isize = -1;

    unsafe extern "system" fn collect(hwnd: Hwnd, lparam: isize) -> i32 {
        let list = &mut *(lparam as *mut Vec<Hwnd>);
        list.push(hwnd);
        1
    }

    pub fn rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        let mut r = Rect::default();
        // SAFETY: `r` is a valid out-pointer for the duration of the call.
        let ok = unsafe { GetWindowRect(hwnd, &mut r) };
        (ok != 0).then_some((r.left, r.top, r.right, r.bottom))
    }

    pub fn windows() -> Vec<WinInfo> {
        let mut handles: Vec<Hwnd> = Vec::new();
        // SAFETY: the callback only pushes into the Vec we pass, which outlives the call.
        unsafe { EnumWindows(collect, &mut handles as *mut Vec<Hwnd> as isize) };
        handles
            .into_iter()
            .map(|hwnd| {
                let mut pid = 0u32;
                // SAFETY: plain queries on a window handle with valid out-pointers.
                let (visible, owned) = unsafe {
                    GetWindowThreadProcessId(hwnd, &mut pid);
                    (IsWindowVisible(hwnd) != 0, GetWindow(hwnd, GW_OWNER) != 0)
                };
                let (w, h) = rect(hwnd).map(|(l, t, r, b)| (r - l, b - t)).unwrap_or((0, 0));
                WinInfo { hwnd, pid, visible, owned, w, h }
            })
            .collect()
    }

    pub fn process_table() -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        // SAFETY: standard Toolhelp snapshot loop; the entry's size field is set before use and
        // the snapshot handle is closed afterwards.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE || snap == 0 {
                return out;
            }
            let mut e: ProcessEntry32W = std::mem::zeroed();
            e.size = std::mem::size_of::<ProcessEntry32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e);
            while ok != 0 {
                out.push((e.pid, e.parent_pid));
                ok = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
        }
        out
    }

    pub fn move_window(hwnd: isize, x: i32, y: i32, size: Option<(i32, i32)>) {
        let (cx, cy, flags) = match size {
            Some((w, h)) => (w, h, SWP_NOZORDER | SWP_NOACTIVATE),
            None => (0, 0, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE),
        };
        // SAFETY: plain call with value arguments; a stale handle just makes it fail.
        unsafe { SetWindowPos(hwnd, 0, x, y, cx, cy, flags) };
    }
}

#[cfg(not(windows))]
mod sys {
    use super::WinInfo;

    pub fn rect(_hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        None
    }
    pub fn windows() -> Vec<WinInfo> {
        Vec::new()
    }
    pub fn process_table() -> Vec<(u32, u32)> {
        Vec::new()
    }
    pub fn move_window(_hwnd: isize, _x: i32, _y: i32, _size: Option<(i32, i32)>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(hwnd: isize, pid: u32, w: i32, h: i32) -> WinInfo {
        WinInfo { hwnd, pid, visible: true, owned: false, w, h }
    }

    #[test]
    fn finds_child_and_grandchild_processes() {
        let table = [(1, 0), (10, 1), (11, 10), (20, 2), (12, 10)];
        let set = descendants(&table, 10);
        assert_eq!(set, HashSet::from([10, 11, 12]));
        assert_eq!(descendants(&table, 99), HashSet::from([99]));
    }

    #[test]
    fn picks_only_real_game_windows_not_yet_handled() {
        let pids = HashSet::from([10, 11]);
        let mut hidden = win(5, 10, 800, 600);
        hidden.visible = false;
        let mut owned = win(6, 10, 800, 600);
        owned.owned = true;
        let all = [win(1, 10, 400, 300), win(2, 11, 765, 503), win(3, 11, 100, 50), win(4, 99, 800, 600), hidden, owned];
        assert_eq!(new_windows(&all, &pids, &HashSet::new()), vec![1, 2]);
        assert_eq!(new_windows(&all, &pids, &HashSet::from([1])), vec![2]);
        assert_eq!(main_window(&all, &pids), Some(2));
        assert_eq!(main_window(&all, &HashSet::from([77])), None);
    }

    #[test]
    fn size_fills_missing_dimension() {
        let p = |w, h| WindowPos { x: 0, y: 0, w, h };
        assert_eq!(target_size(&p(None, None), (800, 600)), None);
        assert_eq!(target_size(&p(Some(500), None), (800, 600)), Some((500, 600)));
        assert_eq!(target_size(&p(None, Some(400)), (800, 600)), Some((800, 400)));
        assert_eq!(target_size(&p(Some(500), Some(400)), (1, 1)), Some((500, 400)));
    }
}
