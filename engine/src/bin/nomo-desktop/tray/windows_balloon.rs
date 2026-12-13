//! Windows (NOM-398): the first-launch balloon on the tray icon, which Windows 10 and 11 show as a notification
//! by the clock and in the notification centre, and hide by themselves (the shell's own timing; no timer here).
//!
//! The FOURTH audited `unsafe` in the engine (RUST-STYLE section 4; `tests/supply_chain.rs` counts it): one
//! `Shell_NotifyIconW(NIM_MODIFY)` call that only READS a local struct. tray-icon 0.28 makes the icon with this
//! same call and exposes no balloon, and no crate in the tree wraps it. shell32 is already a static import of
//! nomo-desktop.exe (tray-icon's), so no DLL is added (tools/check-windows-imports.sh).

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Shell::{
    NIF_GUID, NIF_INFO, NIIF_INFO, NIIF_NOSOUND, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::core::GUID;

/// Show `title` and `text` as a balloon on the icon `window` and `guid` name (tray-icon's window and our GUID;
/// without a GUID the icon's id is tray-icon's private counter, so a copy outside the install folder shows none).
/// False when the shell refused (an icon it does not have yet: no taskbar at sign-in). True means accepted, not
/// seen: Focus Assist or notifications turned off can still keep it from showing.
///
/// `NIIF_INFO`, not `NIIF_USER`: from Vista on, `NIIF_USER` takes its picture from `hBalloonIcon`, falling back to
/// the call's own `hIcon`, and tray-icon keeps the glyph's `HICON` to itself, so both would be null here.
#[expect(unsafe_code, reason = "the audited call, NOM-398")]
pub fn show(window: HWND, guid: u128, title: &str, text: &str) -> bool {
    let mut data = NOTIFYICONDATAW {
        cbSize: u32::try_from(size_of::<NOTIFYICONDATAW>()).unwrap_or(0),
        hWnd: window,
        uFlags: NIF_INFO | NIF_GUID,
        dwInfoFlags: NIIF_INFO | NIIF_NOSOUND,
        guidItem: GUID::from_u128(guid),
        ..Default::default()
    };
    put_wide(&mut data.szInfoTitle, title);
    put_wide(&mut data.szInfo, text);
    // SAFETY: `data` is a whole `NOTIFYICONDATAW` on our stack (zeroed by windows-sys's `Default`, then plain
    // values), its `cbSize` its own size, every string a NUL-terminated array inside it ([`put_wide`]). The shell
    // only reads it, during the call, and keeps no pointer into it. `NIM_MODIFY` changes nothing but the balloon
    // of the icon `guidItem` names (`NIF_GUID`), which tray-icon made and owns; a GUID the shell does not hold
    // fails the call, touching nothing. `hWnd` is a plain value it stores for the balloon's click messages, which
    // tray-icon's window already receives and ignores.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const data) != 0 }
}

/// `text` as UTF-16 into `out`, cut to fit at a whole character (never half a surrogate pair), always
/// NUL-terminated. Nomo's own strings always fit (`desktop::bubble`'s tests); this only keeps a cut safe.
fn put_wide(out: &mut [u16], text: &str) {
    let room = out.len().saturating_sub(1);
    let mut at = 0;
    for c in text.chars() {
        let mut units = [0; 2];
        let units = c.encode_utf16(&mut units);
        let end = at + units.len();
        match out.get_mut(at..end) {
            Some(slots) if end <= room => slots.copy_from_slice(units),
            _ => break,
        }
        at = end;
    }
    if let Some(nul) = out.get_mut(at) {
        *nul = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nomo::desktop::bubble::{WINDOWS_TEXT_UNITS, WINDOWS_TITLE_UNITS};

    #[test]
    fn strings_are_cut_to_fit_and_terminated() {
        let mut out = [7u16; 4];
        put_wide(&mut out, "ab");
        assert_eq!(out, [97, 98, 0, 7]);
        put_wide(&mut out, "abcdef");
        assert_eq!(out, [97, 98, 99, 0]);
        // "a" + U+1F600 (a surrogate pair) + "b": the pair would end past the room, so it goes whole.
        let mut out = [7u16; 3];
        put_wide(&mut out, "a\u{1F600}b");
        assert_eq!(out, [97, 0, 7]);
        let mut out = [7u16; 4];
        put_wide(&mut out, "a\u{1F600}b");
        assert_eq!(out, [97, 0xD83D, 0xDE00, 0]);
    }

    /// The sizes `desktop::bubble` checks its strings against are the struct's own.
    #[test]
    fn the_balloon_buffers_are_the_sizes_the_text_is_checked_against() {
        let data = NOTIFYICONDATAW::default();
        assert_eq!(data.szInfoTitle.len(), WINDOWS_TITLE_UNITS);
        assert_eq!(data.szInfo.len(), WINDOWS_TEXT_UNITS);
    }
}
