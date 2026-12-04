//! Jump to the Windows Terminal tab (and pane) that hosts a given console process.
//!
//! Windows Terminal has no "focus the tab running PID x" command, but its tabs and panes
//! are exposed through UI Automation. Two ways to find the right one:
//!
//! 1. Title marker (fast): attach to the target's console, set a unique title, and select
//!    the tab showing it. Fails for renamed tabs (their title is locked) and for split
//!    panes that aren't the tab's active pane (the tab shows the active pane's title).
//! 2. Screen text: read the target console's visible lines and compare them with the
//!    text of each pane, switching through the tabs (only the selected tab's panes are
//!    in the UI Automation tree). Then select that tab and focus that pane.
//!
//! This must run in a process without its own console (`AttachConsole` fails
//! otherwise), so the daemon runs it as a detached helper: `microrzr claude-jump <pid>`.

use std::collections::HashSet;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HWND, LPARAM};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Console::{
    AttachConsole, CONSOLE_SCREEN_BUFFER_INFO, COORD, FreeConsole, GetConsoleScreenBufferInfo, GetConsoleTitleW,
    ReadConsoleOutputCharacterW, SetConsoleCtrlHandler, SetConsoleTitleW,
};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BSTR, VT_I4};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationSelectionItemPattern, IUIAutomationTextPattern,
    TreeScope_Descendants, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId, UIA_SelectionItemPatternId,
    UIA_TabItemControlTypeId, UIA_TextPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW};
use windows::core::{BOOL, BSTR, HSTRING, w};

const WT_CLASS: &str = "CASCADIA_HOSTING_WINDOW_CLASS";
const PANE_CLASS: &str = "TermControl";

/// Windows Terminal top-level windows.
fn terminal_windows() -> Vec<HWND> {
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
        if String::from_utf16_lossy(&buf[..n]) == WT_CLASS {
            out.push(hwnd);
        }
        true.into()
    }
    let mut out = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut out as *mut Vec<HWND> as isize));
    }
    out
}

fn int_variant(v: i32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                Anonymous: VARIANT_0_0_0 { lVal: v },
                ..Default::default()
            }),
        },
    }
}

fn str_variant(s: &str) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_BSTR,
                Anonymous: VARIANT_0_0_0 { bstrVal: std::mem::ManuallyDrop::new(BSTR::from(s)) },
                ..Default::default()
            }),
        },
    }
}

pub fn console_title() -> String {
    let mut buf = vec![0u16; 2048];
    let n = unsafe { GetConsoleTitleW(&mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

/// The visible lines of the attached console.
fn screen_lines() -> Result<Vec<String>> {
    unsafe {
        let h = CreateFileW(
            w!("CONOUT$"),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .context("opening the console's screen buffer")?;
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        let result = GetConsoleScreenBufferInfo(h, &mut info).map(|()| {
            let win = info.srWindow;
            let width = (win.Right - win.Left + 1).max(1) as usize;
            let mut buf = vec![0u16; width];
            let mut lines = Vec::new();
            for y in win.Top..=win.Bottom {
                let mut n = 0u32;
                if ReadConsoleOutputCharacterW(h, &mut buf, COORD { X: win.Left, Y: y }, &mut n).is_ok() {
                    lines.push(String::from_utf16_lossy(&buf[..n as usize]));
                }
            }
            lines
        });
        let _ = CloseHandle(h);
        Ok(result?)
    }
}

/// Lines reduced to letters, digits and ASCII punctuation (box drawing, spinners and
/// wide-character quirks differ between the console buffer and the terminal's text).
/// Only lines with enough content to tell sessions apart are kept.
fn distinctive(lines: impl IntoIterator<Item = impl AsRef<str>>) -> HashSet<String> {
    lines
        .into_iter()
        .filter_map(|l| {
            let kept: String = l.as_ref().chars().filter(|c| c.is_alphanumeric() || c.is_ascii_punctuation() || *c == ' ').collect();
            let norm = kept.split_whitespace().collect::<Vec<_>>().join(" ");
            (norm.chars().filter(|c| c.is_alphanumeric()).count() >= 8).then_some(norm)
        })
        .collect()
}

fn bstr(b: &BSTR) -> String {
    String::from_utf16_lossy(b)
}

/// Find the tab titled `title` in any Windows Terminal window and select it.
fn select_tab(uia: &IUIAutomation, title: &str) -> Result<Option<HWND>> {
    unsafe {
        let cond = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &int_variant(UIA_TabItemControlTypeId.0))?;
        for hwnd in terminal_windows() {
            let Ok(root) = uia.ElementFromHandle(hwnd) else { continue };
            let Ok(tabs) = root.FindAll(TreeScope_Descendants, &cond) else { continue };
            for i in 0..tabs.Length()? {
                let tab = tabs.GetElement(i)?;
                if tab.CurrentName()? == *title {
                    let sel: IUIAutomationSelectionItemPattern = tab.GetCurrentPatternAs(UIA_SelectionItemPatternId)?;
                    sel.Select()?;
                    return Ok(Some(hwnd));
                }
            }
        }
    }
    Ok(None)
}

/// The text a pane shows (its visible part).
fn pane_text(pane: &IUIAutomationElement) -> Result<String> {
    unsafe {
        let text: IUIAutomationTextPattern = pane.GetCurrentPatternAs(UIA_TextPatternId)?;
        let ranges = text.GetVisibleRanges()?;
        let mut out = String::new();
        for i in 0..ranges.Length()? {
            out.push_str(&bstr(&ranges.GetElement(i)?.GetText(-1)?));
            out.push('\n');
        }
        Ok(out)
    }
}

/// The pane of the selected tab in `root` whose text best matches `target`, if it matches well enough.
fn matching_pane(uia: &IUIAutomation, root: &IUIAutomationElement, target: &HashSet<String>) -> Result<Option<IUIAutomationElement>> {
    let needed = (target.len() / 2).max(2);
    let cond = unsafe { uia.CreatePropertyCondition(UIA_ClassNamePropertyId, &str_variant(PANE_CLASS))? };
    let panes = unsafe { root.FindAll(TreeScope_Descendants, &cond)? };
    let mut best = (0, None);
    for i in 0..unsafe { panes.Length()? } {
        let pane = unsafe { panes.GetElement(i)? };
        let Ok(text) = pane_text(&pane) else { continue };
        let score = distinctive(text.lines()).intersection(target).count();
        if score > best.0 {
            best = (score, Some(pane));
        }
    }
    Ok(if best.0 >= needed { best.1 } else { None })
}

/// Switch through the tabs of every terminal window looking for the pane showing `target`.
/// Leaves a window's original tab selected if the pane isn't there.
fn find_by_text(uia: &IUIAutomation, target: &HashSet<String>) -> Result<Option<(HWND, IUIAutomationElement)>> {
    let tab_cond = unsafe { uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &int_variant(UIA_TabItemControlTypeId.0))? };
    for hwnd in terminal_windows() {
        let Ok(root) = (unsafe { uia.ElementFromHandle(hwnd) }) else { continue };
        // The selected tab first: no switching needed.
        if let Some(pane) = matching_pane(uia, &root, target)? {
            return Ok(Some((hwnd, pane)));
        }
        let Ok(tabs) = (unsafe { root.FindAll(TreeScope_Descendants, &tab_cond) }) else { continue };
        let mut original = None;
        let mut others = Vec::new();
        for i in 0..unsafe { tabs.Length()? } {
            let tab = unsafe { tabs.GetElement(i)? };
            let sel: IUIAutomationSelectionItemPattern = unsafe { tab.GetCurrentPatternAs(UIA_SelectionItemPatternId)? };
            if unsafe { sel.CurrentIsSelected()? }.as_bool() {
                original = Some(sel);
            } else {
                others.push(sel);
            }
        }
        for sel in others {
            unsafe { sel.Select()? };
            // The tab's panes enter the tree (and render) shortly after it's selected.
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(300) {
                thread::sleep(Duration::from_millis(30));
                if let Some(pane) = matching_pane(uia, &root, target)? {
                    return Ok(Some((hwnd, pane)));
                }
            }
        }
        if let Some(sel) = original {
            unsafe {
                let _ = sel.Select();
            }
        }
    }
    Ok(None)
}

/// The console titles of these processes (each attached to in turn).
/// Stdout must not be a console (it's a pipe when the daemon asks).
pub fn titles(pids: &[u32]) -> Vec<(u32, String)> {
    ignore_ctrl_c();
    let mut out = Vec::new();
    for &pid in pids {
        unsafe {
            let _ = FreeConsole();
            if AttachConsole(pid).is_ok() {
                out.push((pid, console_title()));
            }
            let _ = FreeConsole();
        }
    }
    out
}

/// Which of these processes the foreground terminal window's selected tab shows, judged
/// by screen text (for renamed tabs, whose title says nothing about the session). The
/// focused pane wins over the tab's other panes. Only reads: switches no tabs.
pub fn shown(pids: &[u32]) -> Option<u32> {
    ignore_ctrl_c();
    let screens: Vec<(u32, HashSet<String>)> = pids
        .iter()
        .filter_map(|&pid| unsafe {
            let _ = FreeConsole();
            let lines = AttachConsole(pid).ok().and_then(|()| screen_lines().ok());
            let _ = FreeConsole();
            Some((pid, distinctive(lines?)))
        })
        .filter(|(_, d)| d.len() >= 2)
        .collect();
    if screens.is_empty() {
        return None;
    }
    let result = (|| -> Result<Option<u32>> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        let uia: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
        let root = unsafe { uia.ElementFromHandle(crate::win::foreground())? };
        let cond = unsafe { uia.CreatePropertyCondition(UIA_ClassNamePropertyId, &str_variant(PANE_CLASS))? };
        let panes = unsafe { root.FindAll(TreeScope_Descendants, &cond)? };
        // Best match: (focused pane, score, pid).
        let mut best: Option<(bool, usize, u32)> = None;
        for i in 0..unsafe { panes.Length()? } {
            let pane = unsafe { panes.GetElement(i)? };
            let Ok(text) = pane_text(&pane) else { continue };
            let text = distinctive(text.lines());
            let focused = unsafe { pane.CurrentHasKeyboardFocus() }.is_ok_and(|b| b.as_bool());
            for (pid, target) in &screens {
                let score = text.intersection(target).count();
                if score >= (target.len() / 2).max(2) && best.is_none_or(|b| (focused, score) > (b.0, b.1)) {
                    best = Some((focused, score, *pid));
                }
            }
        }
        Ok(best.map(|b| b.2))
    })();
    result.ok().flatten()
}

/// Bring the terminal tab (and pane) hosting `pid` to the front.
pub fn jump(pid: u32) -> Result<()> {
    ignore_ctrl_c();
    unsafe {
        let _ = FreeConsole();
        AttachConsole(pid).with_context(|| format!("attaching to the console of process {pid}"))?;
    }
    let result = (|| -> Result<(HWND, Option<IUIAutomationElement>)> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        let uia: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };

        // 1. Title marker.
        let original = console_title();
        let marker = format!("microrzr-jump-{pid}-{}", std::process::id());
        unsafe { SetConsoleTitleW(&HSTRING::from(&marker))? };
        let found = (|| {
            // The new title reaches the tab asynchronously.
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(400) {
                if let Some(hwnd) = select_tab(&uia, &marker)? {
                    return Ok(Some(hwnd));
                }
                thread::sleep(Duration::from_millis(30));
            }
            Ok::<_, anyhow::Error>(None)
        })();
        unsafe {
            let _ = SetConsoleTitleW(&HSTRING::from(&original));
        }
        if let Some(hwnd) = found? {
            return Ok((hwnd, None));
        }

        // 2. Screen text.
        let target = distinctive(screen_lines()?);
        if target.len() < 2 {
            bail!("the session's screen has too little text to recognize it");
        }
        match find_by_text(&uia, &target)? {
            Some((hwnd, pane)) => Ok((hwnd, Some(pane))),
            None => bail!("no Windows Terminal tab or pane showed this session (neither its title nor its text)"),
        }
    })();
    unsafe {
        let _ = FreeConsole();
    }
    match result {
        Ok((hwnd, pane)) => {
            crate::win::focus(hwnd);
            if let Some(pane) = pane {
                unsafe {
                    let _ = pane.SetFocus();
                }
            }
            Ok(())
        }
        Err(e) => {
            // Second best: bring a terminal window to the front.
            if let Some(&hwnd) = terminal_windows().first() {
                crate::win::focus(hwnd);
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::distinctive;

    #[test]
    fn distinctive_lines() {
        let d = distinctive(["╭──────╮", "│ > fix the jump    │", "  ✻ Working… (3s)", "short", "cwd: C:\\Users\\me\\proj"]);
        assert!(d.contains("> fix the jump"));
        assert!(d.contains("cwd: C:\\Users\\me\\proj"));
        assert!(!d.iter().any(|l| l.contains("short")));
        assert_eq!(d.len(), 3, "{d:?}");
    }
}

/// Once attached to a console, Ctrl+C pressed there goes to us as well and
/// would kill us mid-jump, leaving our marker as the tab's title.
fn ignore_ctrl_c() {
    unsafe {
        let _ = SetConsoleCtrlHandler(None, true);
    }
}
