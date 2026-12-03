// Everything（voidtools）搜索窗口：识别、取选中项、在结果列表里上下移动。
// 主窗口类名 1.4/1.5 都是 EVERYTHING（1.5 早期 alpha 带实例名后缀，如 EVERYTHING_(1.5a)），结果列表是标准 SysListView32。
// 取选中项照 QL-Win：1.5 有隐藏子窗口 EVERYTHING_RESULT_LIST_FOCUS，标题就是选中项完整路径；
// 1.4 没有，只能发“复制完整路径”命令（41007）再读剪贴板，读完把剪贴板原样放回去。
// Everything 以管理员身份运行时，系统（UIPI）不让普通进程的钩子和消息碰它，不支持。
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CMD_COPY_FULL_PATH: usize = 41007;
const LVM_GETITEMCOUNT: u32 = 0x1004;
const LVM_GETNEXTITEM: u32 = 0x100C;
const LVNI_FOCUSED: isize = 1;

/// 前台窗口是 Everything 的搜索窗口（托盘那个隐藏的 EVERYTHING_TASKBAR_NOTIFICATION 不算）
pub fn is_window(cls: &str) -> bool {
    cls.starts_with("EVERYTHING") && cls != "EVERYTHING_TASKBAR_NOTIFICATION"
}

fn send(h: HWND, msg: u32, wp: usize, lp: isize) -> Option<isize> {
    let mut r = 0usize;
    // Everything 卡住时不要把工作线程一起拖住
    let ok = unsafe { SendMessageTimeoutW(h, msg, WPARAM(wp), LPARAM(lp), SMTO_ABORTIFHUNG, 1000, Some(&mut r)) };
    (ok.0 != 0).then_some(r as isize)
}

fn list(top: HWND) -> Option<HWND> {
    unsafe { FindWindowExW(Some(top), None, w!("SysListView32"), None).ok() }
}

/// 当前选中项的完整路径
pub fn selected(top: HWND) -> Option<String> {
    let force_clip = std::env::var("QUICKVIEW_EVERYTHING").as_deref() == Ok("clip");
    if !force_clip {
        if let Ok(h) = unsafe { FindWindowExW(Some(top), None, w!("EVERYTHING_RESULT_LIST_FOCUS"), None) } {
            let mut buf = vec![0u16; 32768];
            let n = unsafe { GetWindowTextW(h, &mut buf) };
            if n > 0 {
                return Some(String::from_utf16_lossy(&buf[..n as usize]));
            }
        }
    }
    via_clipboard(top)
}

/// (焦点项序号, 结果总数)
pub fn position(top: HWND) -> Option<(usize, usize)> {
    let lv = list(top)?;
    let n = send(lv, LVM_GETITEMCOUNT, 0, 0)?;
    let i = send(lv, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED)?;
    (n > 0 && i >= 0).then_some((i as usize, n as usize))
}

/// 在结果列表里按一下 ↑/↓（Everything 自己的选中项跟着走），返回新的 (路径, 序号, 总数)
pub fn step(top: HWND, d: i64) -> Option<(String, usize, usize)> {
    let lv = list(top)?;
    let vk = if d < 0 { 0x26 } else { 0x28 }; // VK_UP / VK_DOWN
    send(lv, WM_KEYDOWN, vk, 0)?;
    send(lv, WM_KEYUP, vk, 0)?;
    let (i, n) = position(top)?;
    Some((selected(top)?, i, n))
}

fn open_clipboard() -> bool {
    for _ in 0..10 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

/// 剪贴板里能按内存块复制的格式；位图、图元文件这类 GDI 句柄跳过（CF_BITMAP 会由 CF_DIB 自动合成）
fn save_clipboard() -> Vec<(u32, Vec<u8>)> {
    const SKIP: [u32; 8] = [2, 3, 9, 14, 0x80, 0x82, 0x83, 0x8E];
    let mut out = vec![];
    unsafe {
        let mut f = 0u32;
        loop {
            f = EnumClipboardFormats(f);
            if f == 0 {
                break;
            }
            if SKIP.contains(&f) {
                continue;
            }
            let Ok(h) = GetClipboardData(f) else { continue };
            let g = HGLOBAL(h.0);
            let len = GlobalSize(g);
            let p = GlobalLock(g) as *const u8;
            if p.is_null() {
                continue;
            }
            out.push((f, std::slice::from_raw_parts(p, len).to_vec()));
            let _ = GlobalUnlock(g);
        }
    }
    out
}

fn restore_clipboard(saved: Vec<(u32, Vec<u8>)>) {
    unsafe {
        let _ = EmptyClipboard();
        for (f, data) in saved {
            let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)) else { continue };
            let p = GlobalLock(g) as *mut u8;
            if p.is_null() {
                let _ = GlobalFree(Some(g));
                continue;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = GlobalUnlock(g);
            if SetClipboardData(f, Some(HANDLE(g.0))).is_err() {
                let _ = GlobalFree(Some(g));
            }
        }
    }
}

fn read_text() -> Option<String> {
    unsafe {
        let h = GetClipboardData(13).ok()?; // CF_UNICODETEXT
        let g = HGLOBAL(h.0);
        let p = GlobalLock(g) as *const u16;
        if p.is_null() {
            return None;
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        let _ = GlobalUnlock(g);
        Some(s)
    }
}

/// Everything 1.4：让它把选中项完整路径复制到剪贴板，读出来后恢复原剪贴板内容
fn via_clipboard(top: HWND) -> Option<String> {
    if !open_clipboard() {
        return None;
    }
    let saved = save_clipboard();
    unsafe {
        let _ = CloseClipboard();
    }
    let seq = unsafe { GetClipboardSequenceNumber() };
    send(top, WM_COMMAND, CMD_COPY_FULL_PATH, 0);
    for _ in 0..20 {
        if unsafe { GetClipboardSequenceNumber() } != seq {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if !open_clipboard() {
        return None;
    }
    let mut text = None;
    if unsafe { GetClipboardSequenceNumber() } != seq {
        text = read_text();
        restore_clipboard(saved);
    }
    unsafe {
        let _ = CloseClipboard();
    }
    // 多选时一行一个，取第一行
    let first = text?.lines().next()?.trim().to_string();
    (!first.is_empty()).then_some(first)
}
