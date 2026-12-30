//! Let Windows detect a stationary pointer. Only create the popup after the hover delay.
use super::*;
use std::cell::Cell;
use unicode_segmentation::UnicodeSegmentation;
use windows_sys::Win32::UI::Controls::{
    HOVER_DEFAULT, ICC_BAR_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, TOOLTIPS_CLASSW,
    TTF_TRACK, TTF_TRANSPARENT, TTM_ADDTOOLW, TTM_SETMAXTIPWIDTH, TTM_TRACKACTIVATE,
    TTM_TRACKPOSITION, TTS_NOPREFIX, TTTOOLINFOW,
};

thread_local! {
    static TAB: Cell<Option<usize>> = const { Cell::new(None) };
    static POPUP: RefCell<Option<(HWND, Vec<u16>)>> = const { RefCell::new(None) };
}

pub(super) fn track(hwnd: HWND, tab: Option<usize>) {
    if TAB.get() == tab {
        return;
    }
    TAB.set(tab);
    // SAFETY: the popup and the mouse tracking request belong to this window thread.
    unsafe {
        if let Some((popup, _text)) = POPUP.with_borrow_mut(Option::take) {
            DestroyWindow(popup);
        }
        TrackMouseEvent(&mut TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: if tab.is_some() {
                TME_HOVER | TME_LEAVE
            } else {
                TME_CANCEL | TME_HOVER
            },
            hwndTrack: hwnd,
            dwHoverTime: HOVER_DEFAULT,
        });
    }
}

// Windows wraps at spaces. Also break long uninterrupted names without splitting emoji.
fn text(title: &str) -> Vec<u16> {
    let mut result = Vec::with_capacity(title.len() + 1);
    let mut run = 0;
    for cluster in title.graphemes(true) {
        if cluster == " " {
            run = 0;
        } else {
            if run == 48 {
                result.extend([13, 10]);
                run = 0;
            }
            run += 1;
        }
        result.extend(cluster.encode_utf16());
    }
    result.push(0);
    result
}

pub(super) fn show(hwnd: HWND, pointer: Pointer) {
    let Some(tab) = TAB.get() else { return };
    // A second notification can already be queued when the pointer crosses a tab boundary.
    if POPUP.with_borrow(Option::is_some) {
        return;
    }
    let (x, y) = pointer.logical;
    let Some(mut title) = with_app(|a| {
        if a.hover.tab_index() != Some(tab) || a.hit(x, y).tab_index() != Some(tab) {
            return None;
        }
        a.tab_tooltip_at(x, y).map(|s| text(&s))
    })
    .flatten() else {
        return;
    };
    // SAFETY: no App borrow spans a window message. The tool's text stays alive until
    // the popup is destroyed. The control positions the tip within the monitor.
    unsafe {
        if InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES,
        }) == 0
        {
            return;
        }
        let popup = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            null(),
            WS_POPUP | TTS_NOPREFIX,
            0,
            0,
            0,
            0,
            hwnd,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if popup.is_null() {
            return;
        }
        let tool = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_TRACK | TTF_TRANSPARENT,
            hwnd,
            uId: 1,
            lpszText: title.as_mut_ptr(),
            ..Default::default()
        };
        let info = std::ptr::from_ref(&tool) as LPARAM;
        let dpi = scale(hwnd);
        let mut point = POINT {
            x: pointer.device.0,
            y: ((BAR + 46) as f32 * dpi) as i32,
        };
        if ClientToScreen(hwnd, &mut point) == 0 || SendMessageW(popup, TTM_ADDTOOLW, 0, info) == 0
        {
            DestroyWindow(popup);
            return;
        }
        let position = (point.x as u16 as u32 | (point.y as u32) << 16) as LPARAM;
        SendMessageW(popup, TTM_SETMAXTIPWIDTH, 0, (540. * dpi) as LPARAM);
        SendMessageW(popup, TTM_TRACKPOSITION, 0, position);
        POPUP.with_borrow_mut(|slot| *slot = Some((popup, title)));
        SendMessageW(popup, TTM_TRACKACTIVATE, 1, info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_tooltip_wraps_long_runs_without_splitting_graphemes() {
        let line = "日".repeat(47) + "👩‍💻";
        let name = format!("A & B {line}終");
        assert_eq!(text(&name), wide(&format!("A & B {line}\r\n終")));
    }

    #[test]
    fn tab_tooltip_releases_the_popup_when_the_pointer_leaves() {
        super::super::tests::Pump::run(|p| {
            let (x, y) = with_app(|a| {
                let (x, y) = (a.header_x(0) + 45, BAR + 20);
                a.update_hover(a.hit(x, y), x, y);
                (x, y)
            })
            .unwrap();
            track(p.hwnd, Some(0));
            assert!(POPUP.with_borrow(Option::is_none));
            let name = "全文を確認 & ".repeat(12);
            with_app(|a| a.spaces[0].tabs[0].custom_name = Some(name.clone()));
            show(
                p.hwnd,
                Pointer {
                    logical: (x, y),
                    device: (x, y),
                },
            );
            let handle = POPUP.with_borrow(|popup| {
                let (hwnd, title) = popup.as_ref().unwrap();
                assert_eq!(title, &wide(&name));
                *hwnd
            });
            // SAFETY: both window handles belong to the current test thread.
            unsafe {
                assert_ne!(IsWindow(handle), 0);
                procedure(p.hwnd, WM_MOUSELEAVE, 0, 0);
                assert_eq!(IsWindow(handle), 0);
            }
            assert!(POPUP.with_borrow(Option::is_none));
        });
    }
}
