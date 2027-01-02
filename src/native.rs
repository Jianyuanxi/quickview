// 键盘钩子、前台切换、开机自启、系统缩略图、OCR
use std::sync::mpsc::Sender;
use std::sync::OnceLock;
use windows::core::HSTRING;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static HOOK_TX: OnceLock<Sender<isize>> = OnceLock::new();
/// 预览窗口句柄：它在前台时空格交给网页处理
pub static OWN_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 }
}

/// 网页里输入框（查找框）有焦点时为 true，这时预览窗口里的按键不拦截
pub static TYPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 钩子发往主线程的预览窗口按键命令（负数，和资源管理器窗口句柄区分开）
pub const KEY_CLOSE: isize = -1;
pub const KEY_PREV: isize = -2;
pub const KEY_NEXT: isize = -3;

fn no_modifiers() -> bool {
    !down(VK_CONTROL) && !down(VK_MENU) && !down(VK_SHIFT) && !down(VK_LWIN) && !down(VK_RWIN)
}

/// 预览窗口里的空格/Esc/↑/↓ 对应的命令，其他键或查找框有焦点时返回 0。
/// 钩子和 WebView2 的 AcceleratorKeyPressed 共用：QuickView 自己在前台时 Windows 常常不调用本进程的低级钩子（实测），
/// 焦点落在视频控件、PDF 查看器上时网页也收不到按键，所以要靠 AcceleratorKeyPressed 兜住。
pub fn preview_key(vk: u32) -> isize {
    if TYPING.load(std::sync::atomic::Ordering::Relaxed) || !no_modifiers() {
        return 0;
    }
    if vk == VK_SPACE.0 as u32 || vk == VK_ESCAPE.0 as u32 {
        KEY_CLOSE
    } else if vk == VK_UP.0 as u32 {
        KEY_PREV
    } else if vk == VK_DOWN.0 as u32 {
        KEY_NEXT
    } else {
        0
    }
}

unsafe extern "system" fn kb_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && (wp.0 as u32 == WM_KEYDOWN) {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        let vk = k.vkCode;
        if no_modifiers() {
            let fg = GetForegroundWindow();
            let send = |v: isize| {
                if let Some(tx) = HOOK_TX.get() {
                    let _ = tx.send(v);
                }
            };
            let own = OWN_HWND.load(std::sync::atomic::Ordering::Relaxed);
            if own != 0 && fg.0 as isize == own {
                let cmd = preview_key(vk);
                if cmd != 0 {
                    send(cmd);
                    return LRESULT(1);
                }
            } else if vk == VK_SPACE.0 as u32 && is_explorer_list(fg) {
                send(fg.0 as isize);
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

/// 前台是资源管理器/桌面/Everything，且焦点在文件列表上（不在地址栏、搜索框、重命名框）
fn is_explorer_list(fg: HWND) -> bool {
    let cls = crate::shell::class_name(fg);
    if !matches!(cls.as_str(), "CabinetWClass" | "ExploreWClass" | "Progman" | "WorkerW") && !crate::everything::is_window(&cls) {
        return false;
    }
    unsafe {
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if GetGUIThreadInfo(tid, &mut gi).is_err() {
            return false;
        }
        if !gi.hwndCaret.is_invalid() && !gi.hwndCaret.0.is_null() {
            return false;
        }
        let fc = crate::shell::class_name(gi.hwndFocus);
        fc == "DirectUIHWND" || fc == "SysListView32"
    }
}

pub fn start_hook(tx: Sender<isize>) {
    let _ = HOOK_TX.set(tx);
    std::thread::spawn(|| unsafe {
        let _h = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_proc), None, 0);        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

/// 从后台进程抢前台：附加到当前前台线程的输入队列再 SetForegroundWindow
pub fn force_foreground(h: HWND) {
    unsafe {
        let fg = GetForegroundWindow();
        let ft = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = ft != me && AttachThreadInput(ft, me, true).as_bool();
        let _ = ShowWindow(h, SW_SHOW);
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if attached {
            let _ = AttachThreadInput(ft, me, false);
        }
    }
}

pub fn set_foreground(h: isize) {
    unsafe {
        let _ = SetForegroundWindow(HWND(h as _));
    }
}

/// 窗口所在显示器的工作区 (x, y, w, h)
pub fn monitor_work_area(h: isize) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let m = MonitorFromWindow(HWND(h as _), MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(m, &mut mi).as_bool() {
            return None;
        }
        let r = mi.rcWork;
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    }
}

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_NAME: &str = "QuickView";

/// 系统"应用模式"是否为深色：WebView2 底色要和页面一致，否则页面画出来之前会闪一下别的颜色
pub fn dark_mode() -> bool {
    unsafe {
        let mut v = 1u32;
        let mut sz = 4u32;
        let k = HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let ok = RegGetValueW(HKEY_CURRENT_USER, &k, &HSTRING::from("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut sz)).is_ok();
        ok && v == 0
    }
}

// 自启用"启动"文件夹里的快捷方式，不用 HKCU\...\Run：本机（Win11 26300）开机时 Explorer 跳过了新写入的 Run 项
// （Shell-Core 日志里 QuickView、QuickCopy 都没有"已开始执行命令"，同次开机 Span、Everything 都执行了），
// 启动文件夹快捷方式同次开机正常启动。"设置 > 启动应用"关掉后系统在 StartupApproved\StartupFolder 记一个奇数首字节。
const APPROVED_RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const APPROVED_LNK: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
const LNK_NAME: &str = "QuickView.lnk";

/// 旧的 Run 自启项（改名前的 Peek 和之前版本的 QuickView）连同它们在 StartupApproved 里的记录一起删掉，
/// 不删的话开机会多起一个，或"设置 > 启动应用"留一条孤儿项
pub fn remove_old_autostart() {
    unsafe {
        for n in ["Peek", RUN_NAME] {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN_KEY), &HSTRING::from(n));
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(APPROVED_RUN), &HSTRING::from(n));
        }
    }
}

fn startup_lnk() -> Option<std::path::PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Startup, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
        Some(std::path::PathBuf::from(s?).join(LNK_NAME))
    }
}

/// 快捷方式在，且没被"设置 > 启动应用"关掉
pub fn autostart_enabled() -> bool {
    if !startup_lnk().is_some_and(|p| p.exists()) {
        return false;
    }
    unsafe {
        let mut b = [0u8; 12];
        let mut sz = 12u32;
        let ok = RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(APPROVED_LNK), &HSTRING::from(LNK_NAME), RRF_RT_REG_BINARY, None, Some(b.as_mut_ptr() as _), Some(&mut sz)).is_ok();
        !ok || b[0] & 1 == 0
    }
}

/// 每次启动时调用：快捷方式不在、或指向的 exe 已不存在（换了安装位置）才重写，不动用户在"设置"里的开关
pub fn ensure_autostart() {
    let Some(p) = startup_lnk() else { return };
    if !p.exists() || lnk_target(&p).is_some_and(|t| !std::path::Path::new(&t).exists()) {
        let _ = write_lnk();
    }
}

fn lnk_target(lnk: &std::path::Path) -> Option<String> {
    use windows::core::Interface;
    use windows::Win32::System::Com::*;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        sl.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        sl.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }
}

fn write_lnk() -> windows::core::Result<()> {
    use windows::core::Interface;
    use windows::Win32::System::Com::*;
    let lnk = startup_lnk().ok_or(windows::core::Error::empty())?;
    let exe = std::env::current_exe().unwrap_or_default();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        sl.SetPath(&HSTRING::from(exe.as_os_str()))?;
        if let Some(d) = exe.parent() {
            sl.SetWorkingDirectory(&HSTRING::from(d.as_os_str()))?;
        }
        sl.SetDescription(&HSTRING::from("QuickView 快速预览"))?;
        sl.cast::<IPersistFile>()?.Save(&HSTRING::from(lnk.as_os_str()), true)
    }
}

/// 托盘菜单开关：打开时建快捷方式并清掉"设置"里的禁用记录，关闭时删掉快捷方式
pub fn set_autostart(on: bool) {
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(APPROVED_LNK), &HSTRING::from(LNK_NAME));
    }
    if on {
        let _ = write_lnk();
    } else if let Some(p) = startup_lnk() {
        let _ = std::fs::remove_file(p);
    }
}

pub fn shell_open(path: &str) {
    unsafe {
        ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL);
    }
}

/// 图片/视频像素尺寸（读系统属性，只读文件头，几毫秒），按 EXIF/视频旋转方向交换宽高
pub fn media_size(path: &str) -> Option<(f64, f64)> {
    use windows::Win32::Storage::EnhancedStorage::*;
    use windows::Win32::UI::Shell::IShellItem2;
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        let item: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let get = |k| item.GetUInt32(&k).ok().filter(|v| *v > 0);
        let (w, h, rot) = match (get(PKEY_Image_HorizontalSize), get(PKEY_Image_VerticalSize)) {
            (Some(w), Some(h)) => (w, h, get(PKEY_Photo_Orientation).map(|o| (5..=8).contains(&o)).unwrap_or(false)),
            _ => (get(PKEY_Video_FrameWidth)?, get(PKEY_Video_FrameHeight)?, get(PKEY_Video_Orientation).map(|o| o == 90 || o == 270).unwrap_or(false)),
        };
        Some(if rot { (h as f64, w as f64) } else { (w as f64, h as f64) })
    }
}

/// 系统缩略图（走资源管理器同一套缩略图提供程序），输出 32 位 BMP 字节
pub fn thumbnail_bmp(path: &str, size: i32) -> Option<Vec<u8>> {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let hb = item.GetImage(SIZE { cx: size, cy: size }, SIIGBF_BIGGERSIZEOK).ok()?;
        let out = hbitmap_to_bmp(hb);
        let _ = DeleteObject(hb.into());
        out
    }
}

unsafe fn hbitmap_to_bmp(hb: HBITMAP) -> Option<Vec<u8>> {
    let mut bm = BITMAP::default();
    if GetObjectW(hb.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _)) == 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight);
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    let dc = GetDC(None);
    let n = GetDIBits(dc, hb, 0, h as u32, Some(px.as_mut_ptr() as _), &mut bi, DIB_RGB_COLORS);
    ReleaseDC(None, dc);
    if n == 0 {
        return None;
    }
    // 缩略图常是预乘 alpha 或 alpha 全 0：全 0 时补成不透明
    if px.chunks(4).all(|c| c[3] == 0) {
        for c in px.chunks_mut(4) {
            c[3] = 255;
        }
    }
    Some(bmp32(w, h, &px))
}

/// 自上而下的 BGRA 像素 → 32 位带 alpha 的 BMP 文件字节（BITMAPV4 头，BI_BITFIELDS）
fn bmp32(w: i32, h: i32, px: &[u8]) -> Vec<u8> {
    let hdr = 14 + 108;
    let mut f = Vec::with_capacity(hdr + px.len());
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&((hdr + px.len()) as u32).to_le_bytes());
    f.extend_from_slice(&0u32.to_le_bytes());
    f.extend_from_slice(&(hdr as u32).to_le_bytes());
    f.extend_from_slice(&108u32.to_le_bytes());
    f.extend_from_slice(&w.to_le_bytes());
    f.extend_from_slice(&(-h).to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&32u16.to_le_bytes());
    f.extend_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
    f.extend_from_slice(&(px.len() as u32).to_le_bytes());
    f.extend_from_slice(&[0u8; 8]); // 分辨率
    f.extend_from_slice(&[0u8; 8]); // 调色板
    f.extend_from_slice(&0x00FF0000u32.to_le_bytes());
    f.extend_from_slice(&0x0000FF00u32.to_le_bytes());
    f.extend_from_slice(&0x000000FFu32.to_le_bytes());
    f.extend_from_slice(&0xFF000000u32.to_le_bytes());
    f.extend_from_slice(b"BGRs");
    f.extend_from_slice(&[0u8; 36 + 12]); // 端点 + gamma
    f.extend_from_slice(px);
    f
}

/// 浏览器解不了的文档内嵌图（Office 常见的 EMF/WMF、Keynote 导出的 TIFF）转成 BMP。
/// 图元文件用 GDI 回放：分别画在白底和黑底上，两者之差就是透明度，叠在彩色幻灯片上不会多出白框。
pub fn convert_image(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() > 44 && &data[40..44] == b" EMF" {
        return unsafe { emf_bmp(SetEnhMetaFileBits(data)) };
    }
    // WMF：可放置头（D7 CD C6 9A，22 字节，带边框和每英寸单位数）或裸的标准头
    let placeable = data.len() > 22 && data[..4] == [0xD7, 0xCD, 0xC6, 0x9A];
    if placeable || data.len() > 18 && matches!(data[..4], [1, 0, 9, 0] | [2, 0, 9, 0]) {
        use windows::Win32::System::DataExchange::{SetWinMetaFileBits, METAFILEPICT};
        let i16at = |o: usize| i16::from_le_bytes([data[o], data[o + 1]]) as i32;
        let mut mfp = METAFILEPICT { mm: MM_ANISOTROPIC.0, ..Default::default() };
        let body = if placeable {
            let inch = (u16::from_le_bytes([data[14], data[15]]) as i32).max(1);
            mfp.xExt = (i16at(10) - i16at(6)).abs() * 2540 / inch; // 0.01 mm
            mfp.yExt = (i16at(12) - i16at(8)).abs() * 2540 / inch;
            &data[22..]
        } else {
            data
        };
        return unsafe { emf_bmp(SetWinMetaFileBits(body, None, Some(&mfp))) };
    }
    raster_bmp(data).ok()
}

unsafe fn emf_bmp(emf: HENHMETAFILE) -> Option<Vec<u8>> {
    if emf.is_invalid() {
        return None;
    }
    let mut hd = ENHMETAHEADER::default();
    GetEnhMetaFileHeader(emf, std::mem::size_of::<ENHMETAHEADER>() as u32, Some(&mut hd));
    // rclFrame 单位 0.01 mm，按 96 DPI 换成像素，再放大到长边约 1600 保证清晰（太大则缩小）
    let (fw, fh) = ((hd.rclFrame.right - hd.rclFrame.left) as f64 * 96.0 / 2540.0, (hd.rclFrame.bottom - hd.rclFrame.top) as f64 * 96.0 / 2540.0);
    let k = if fw.max(fh) > 0.0 { (1600.0 / fw.max(fh)).min(4.0) } else { 1.0 };
    let (w, h) = (((fw * k) as i32).clamp(1, 4096), ((fh * k) as i32).clamp(1, 4096));
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let dc = CreateCompatibleDC(None);
    let mut layers = Vec::new();
    for bg in [0xFFu8, 0] {
        let mut bits = std::ptr::null_mut();
        let Ok(hb) = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) else { break };
        let old = SelectObject(dc, hb.into());
        std::ptr::write_bytes(bits as *mut u8, bg, (w * h * 4) as usize);
        let _ = PlayEnhMetaFile(dc, emf, &RECT { left: 0, top: 0, right: w, bottom: h });
        let _ = GdiFlush();
        layers.push(std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec());
        SelectObject(dc, old);
        let _ = DeleteObject(hb.into());
    }
    let _ = DeleteDC(dc);
    let _ = DeleteEnhMetaFile(Some(emf));
    let [white, black] = <[Vec<u8>; 2]>::try_from(layers).ok()?;
    let mut px = black;
    for (p, wp) in px.chunks_mut(4).zip(white.chunks(4)) {
        // 白底 - 黑底 = 255 - alpha；颜色取黑底上的值（已预乘），反预乘回来
        let a = 255 - (wp[0] as i32 - p[0] as i32).max(wp[1] as i32 - p[1] as i32).max(wp[2] as i32 - p[2] as i32).clamp(0, 255);
        for c in &mut p[..3] {
            *c = if a > 0 { (*c as i32 * 255 / a).min(255) as u8 } else { 0 };
        }
        p[3] = a as u8;
    }
    Some(bmp32(w, h, &px))
}

/// 其余格式（TIFF 等）交给系统 WIC 解码
fn raster_bmp(data: &[u8]) -> windows::core::Result<Vec<u8>> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, ExifOrientationMode, BitmapTransform, ColorManagementMode};
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let s = InMemoryRandomAccessStream::new()?;
    let wr = DataWriter::CreateDataWriter(&s)?;
    wr.WriteBytes(data)?;
    wr.StoreAsync()?.join()?;
    wr.DetachStream()?;
    s.Seek(0)?;
    let dec = BitmapDecoder::CreateAsync(&s)?.join()?;
    let (w, h) = (dec.OrientedPixelWidth()?, dec.OrientedPixelHeight()?);
    let pd = dec
        .GetPixelDataTransformedAsync(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Straight, &BitmapTransform::new()?, ExifOrientationMode::RespectExifOrientation, ColorManagementMode::DoNotColorManage)?
        .join()?;
    let px = pd.DetachPixelData()?.to_vec();
    Ok(bmp32(w as i32, h as i32, &px))
}

// ---------- PDF：用系统自带的 Windows.Data.Pdf 按页渲染成图片 ----------
// WebView2 内置查看器要先读完整个文件才出第一页（80 MB 的教材要 5 秒），这里只解析交叉引用表、只渲染看得到的页。
// 最近打开的一个文档留着句柄，滚动时连续取页不用重新加载。
static PDF: std::sync::Mutex<Option<(String, windows::Data::Pdf::PdfDocument)>> = std::sync::Mutex::new(None);

fn pdf_doc(path: &str) -> windows::core::Result<windows::Data::Pdf::PdfDocument> {
    use windows::Data::Pdf::PdfDocument;
    use windows::Storage::StorageFile;
    // 同路径文件被改写后要重新打开：键里带上大小和修改时间
    let key = std::fs::metadata(path).map(|m| format!("{path}|{}|{:?}", m.len(), m.modified().ok())).unwrap_or_else(|_| path.to_string());
    if let Some((p, d)) = PDF.lock().unwrap().as_ref() {
        if *p == key {
            return Ok(d.clone());
        }
    }
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?.join()?;
    let doc = PdfDocument::LoadFromFileAsync(&file)?.join()?;
    *PDF.lock().unwrap() = Some((key, doc.clone()));
    Ok(doc)
}

/// 关闭预览时放掉文档：它把文件内存映射着，不放的话别的程序原地覆盖写这个文件会失败（WinError 1224）
pub fn pdf_release() {
    PDF.lock().unwrap().take();
}

/// 各页尺寸（pt），JSON：[[w,h],...]；加密或损坏的文件返回 Err，页面退回内置查看器
pub fn pdf_pages(path: &str) -> Result<String, String> {
    let e = |x: windows::core::Error| x.message().to_string();
    let doc = pdf_doc(path).map_err(e)?;
    let n = doc.PageCount().map_err(e)?;
    let mut out = String::from("[");
    for i in 0..n {
        let s = doc.GetPage(i).and_then(|p| p.Size()).map_err(e)?;
        out += &format!("{}[{:.1},{:.1}]", if i > 0 { "," } else { "" }, s.Width, s.Height);
    }
    Ok(out + "]")
}

/// 第 n 页（从 0 起）按宽 w 像素渲染成 JPEG
pub fn pdf_render(path: &str, n: u32, w: u32) -> windows::core::Result<Vec<u8>> {
    use windows::Data::Pdf::PdfPageRenderOptions;
    use windows::Graphics::Imaging::BitmapEncoder;
    use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
    let page = pdf_doc(path)?.GetPage(n)?;
    let opt = PdfPageRenderOptions::new()?;
    opt.SetDestinationWidth(w.clamp(64, 4096))?;
    opt.SetBitmapEncoderId(BitmapEncoder::JpegEncoderId()?)?;
    let s = InMemoryRandomAccessStream::new()?;
    page.RenderWithOptionsToStreamAsync(&s, &opt)?.join()?;
    let len = s.Size()? as u32;
    let rd = DataReader::CreateDataReader(&s.GetInputStreamAt(0)?)?;
    rd.LoadAsync(len)?.join()?;
    let mut buf = vec![0u8; len as usize];
    rd.ReadBytes(&mut buf)?;
    Ok(buf)
}

/// 用 Windows 自带 OCR 识别图片文字（优先简体中文）
pub fn ocr(path: &str) -> Result<String, String> {
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapDecoder, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::{FileAccessMode, StorageFile};
    let e = |x: windows::core::Error| x.message().to_string();
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    // 优先 PaddleOCR（准得多）；模型缺失或 Windows ML 出错时退回系统 OCR。QUICKVIEW_OCR=win 强制用系统 OCR（对比测试用）
    if std::env::var("QUICKVIEW_OCR").as_deref() != Ok("win") && crate::paddle::available() {
        match crate::paddle::ocr(path) {
            Ok(t) => return Ok(t),
            Err(x) => eprintln!("paddle ocr: {x}"),
        }
    }
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path)).map_err(e)?.join().map_err(e)?;
    let stream = file.OpenAsync(FileAccessMode::Read).map_err(e)?.join().map_err(e)?;
    let dec = BitmapDecoder::CreateAsync(&stream).map_err(e)?.join().map_err(e)?;
    let max = OcrEngine::MaxImageDimension().unwrap_or(10000) as f64;
    let (w, h) = (dec.PixelWidth().unwrap_or(1).max(1) as f64, dec.PixelHeight().unwrap_or(1).max(1) as f64);
    // Windows OCR 认不清小字（实测字高 14px 准确率 92%，10px 75%，8px 30%），截图类小图先放大再识别；
    // 长边放到约 2400 像素，最多 3 倍（再大没有提升，只变慢），不超过引擎上限
    let k = (2400.0 / w.max(h)).clamp(1.0, 3.0).min(max / w.max(h));
    let bmp = if (k - 1.0).abs() > 0.05 {
        let t = windows::Graphics::Imaging::BitmapTransform::new().map_err(e)?;
        t.SetInterpolationMode(windows::Graphics::Imaging::BitmapInterpolationMode::Cubic).map_err(e)?;
        t.SetScaledWidth((w * k) as u32).map_err(e)?;
        t.SetScaledHeight((h * k) as u32).map_err(e)?;
        dec.GetSoftwareBitmapTransformedAsync(
            BitmapPixelFormat::Bgra8,
            windows::Graphics::Imaging::BitmapAlphaMode::Premultiplied,
            &t,
            windows::Graphics::Imaging::ExifOrientationMode::RespectExifOrientation,
            windows::Graphics::Imaging::ColorManagementMode::DoNotColorManage,
        )
        .map_err(e)?
        .join()
        .map_err(e)?
    } else {
        let b = dec.GetSoftwareBitmapAsync().map_err(e)?.join().map_err(e)?;
        SoftwareBitmap::Convert(&b, BitmapPixelFormat::Bgra8).map_err(e)?
    };
    let mut eng = None;
    for tag in ["zh-Hans-CN", "zh-CN", "zh-Hans"] {
        if let Ok(l) = Language::CreateLanguage(&HSTRING::from(tag)) {
            if OcrEngine::IsLanguageSupported(&l).unwrap_or(false) {
                eng = OcrEngine::TryCreateFromLanguage(&l).ok();
                if eng.is_some() {
                    break;
                }
            }
        }
    }
    let eng = match eng {
        Some(x) => x,
        None => OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| "系统没有可用的 OCR 语言包（设置 → 时间和语言 → 语言 → 添加中文的“光学字符识别”）".to_string())?,
    };
    let res = eng.RecognizeAsync(&bmp).map_err(e)?.join().map_err(e)?;
    let mut out = String::new();
    for line in res.Lines().map_err(e)? {
        let t = line.Text().map(|s| s.to_string()).unwrap_or_default();
        out.push_str(&squeeze_cjk(&t));
        out.push('\n');
    }
    Ok(out.trim_end().to_string())
}

/// OCR 对中文按字加空格，把两个 CJK 字符之间的空格去掉
fn squeeze_cjk(s: &str) -> String {
    let cjk = |c: char| ('\u{2E80}'..='\u{9FFF}').contains(&c) || ('\u{FF00}'..='\u{FFEF}').contains(&c) || ('\u{3000}'..='\u{303F}').contains(&c);
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::new();
    for (i, &c) in cs.iter().enumerate() {
        if c == ' ' && i > 0 && i + 1 < cs.len() && (cjk(cs[i - 1]) || cjk(cs[i + 1])) {
            continue;
        }
        out.push(c);
    }
    out
}

// ---------- 进程间：第二个实例把路径交给常驻实例 ----------
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
static IPC_TX: OnceLock<Sender<String>> = OnceLock::new();
const IPC_CLASS: &str = "QuickViewIPCWindow";

unsafe extern "system" fn ipc_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == WM_COPYDATA {
        let cds = &*(lp.0 as *const COPYDATASTRUCT);
        let n = cds.cbData as usize / 2;
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(cds.lpData as *const u16, n));
        if let Some(tx) = IPC_TX.get() {
            let _ = tx.send(s);
        }
        return LRESULT(1);
    }
    DefWindowProcW(h, m, wp, lp)
}

pub fn start_ipc(tx: Sender<String>) {
    let _ = IPC_TX.set(tx);
    std::thread::spawn(|| unsafe {
        let cls = HSTRING::from(IPC_CLASS);
        let wc = WNDCLASSW { lpfnWndProc: Some(ipc_proc), lpszClassName: windows::core::PCWSTR(cls.as_ptr()), ..Default::default() };
        RegisterClassW(&wc);
        let _ = CreateWindowExW(Default::default(), &cls, &cls, Default::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    });
}

/// 发给已运行实例；成功返回 true
pub fn send_to_running(text: &str) -> bool {
    unsafe {
        let Ok(h) = FindWindowExW(Some(HWND_MESSAGE), None, &HSTRING::from(IPC_CLASS), None) else { return false };
        let w: Vec<u16> = text.encode_utf16().collect();
        let cds = COPYDATASTRUCT { dwData: 1, cbData: (w.len() * 2) as u32, lpData: w.as_ptr() as _ };
        SendMessageW(h, WM_COPYDATA, None, Some(LPARAM(&cds as *const _ as isize)));
        true
    }
}

// ---------- 命名管道 IPC：外部文件管理器免启动新进程直连 ----------
const PIPE_NAME: &str = r"\\.\pipe\QuickView";

/// 命名管道收到的消息
pub enum PipeMsg {
    Toggle { path: String, list_file: Option<String>, fg: isize },
    Switch(String),
}

/// 取当前前台窗口句柄（若是 QuickView 自己则返回 0，避免关闭时把焦点还给自己）。
pub fn foreground_hwnd() -> isize {
    let fg = unsafe { GetForegroundWindow() }.0 as isize;
    if fg == OWN_HWND.load(std::sync::atomic::Ordering::Relaxed) { 0 } else { fg }
}

/// 解析命名管道收到的一条消息。
/// 支持 `Toggle|<path>`、`Toggle|<path>|<list_file>`、`Switch|<path>`、
/// `QuickLook.App.PipeMessages.{Toggle|Switch}|...` 及纯路径。
fn parse_pipe_message(raw: &str, fg: isize) -> Option<PipeMsg> {
    let line = raw.trim_end_matches(|c| c == '\r' || c == '\n').trim();
    if line.is_empty() {
        return None;
    }
    let clean = |s: &str| s.trim().trim_start_matches(r"\\?\").to_string();
    let (is_toggle, rest) = if let Some((cmd, p)) = line.split_once('|') {
        match cmd {
            "Toggle" | "QuickLook.App.PipeMessages.Toggle" => (true, p),
            "Switch" | "QuickLook.App.PipeMessages.Switch" => (false, p),
            _ => (true, p),
        }
    } else {
        (true, line)
    };
    if !is_toggle {
        let path = clean(rest);
        return (!path.is_empty()).then_some(PipeMsg::Switch(path));
    }
    let (path, list_file) = match rest.split_once('|') {
        Some((p, l)) => {
            let l = clean(l);
            (clean(p), (!l.is_empty()).then_some(l))
        }
        None => (clean(rest), None),
    };
    (!path.is_empty()).then_some(PipeMsg::Toggle { path, list_file, fg })
}

/// 启动 `\\.\pipe\QuickView` 命名管道监听线程（每次连接读完 EOF 后关闭，适合单行短消息）。
pub fn start_pipe_ipc(tx: Sender<PipeMsg>) {
    use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{PIPE_ACCESS_INBOUND, ReadFile};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    std::thread::spawn(move || {
        let name = HSTRING::from(PIPE_NAME);
        loop {
            let handle = unsafe {
                CreateNamedPipeW(
                    &name,
                    PIPE_ACCESS_INBOUND,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    4,
                    4096,
                    4096,
                    0,
                    None,
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                std::thread::sleep(std::time::Duration::from_millis(200));
                continue;
            }
            let connected = unsafe { ConnectNamedPipe(handle, None) };
            let ok = connected.is_ok()
                || connected.err().is_some_and(|e| e.code() == ERROR_PIPE_CONNECTED.to_hresult());
            if ok {
                let fg = foreground_hwnd();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let mut read = 0u32;
                    let r = unsafe { ReadFile(handle, Some(&mut chunk), Some(&mut read), None) };
                    if r.is_err() || read == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..read as usize]);
                }
                if let Ok(text) = std::str::from_utf8(&buf) {
                    if let Some(msg) = parse_pipe_message(text, fg) {
                        let _ = tx.send(msg);
                    }
                }
            }
            unsafe {
                let _ = CloseHandle(handle);
            }
        }
    });
}

// ---------- 外观与 Windows 11 原生材质（Mica / Mica Alt / Acrylic） ----------
/// 设置窗口的深浅色标题栏框架、圆角与系统材质背景。
/// `material`: `"mica"` | `"mica_alt"` | `"acrylic"` | `"none"`
pub fn apply_backdrop(hwnd: HWND, dark: bool, material: &str) {
    use windows::Win32::Graphics::Dwm::{
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWCP_ROUND,
        DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW,
        DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE,
    };
    use windows::Win32::UI::Controls::MARGINS;
    unsafe {
        let dark_val = windows::core::BOOL::from(dark);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const _ as _,
            std::mem::size_of::<windows::core::BOOL>() as u32,
        );
        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as _,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let margins = if material == "none" {
            MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: 0, cyBottomHeight: 0 }
        } else {
            MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 }
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let backdrop: DWM_SYSTEMBACKDROP_TYPE = match material {
            "mica" => DWMSBT_MAINWINDOW,
            "mica_alt" => DWMSBT_TABBEDWINDOW,
            "acrylic" => DWMSBT_TRANSIENTWINDOW,
            _ => DWMSBT_NONE,
        };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as _,
            std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        );
    }
}

/// 通知 Arke 窗口同步选中 `path`（走 Arke 集成 API 的 `WM_COPYDATA`，不抢焦点）。
pub fn arke_select(hwnd_raw: isize, path: &str) {
    let payload = serde_json::json!({ "v": 1, "cmd": "select", "path": path }).to_string();
    let bytes = payload.as_bytes();
    let cds = COPYDATASTRUCT {
        dwData: 0x454B5241, // "ARKE"
        cbData: bytes.len() as u32,
        lpData: bytes.as_ptr() as _,
    };
    let own = OWN_HWND.load(std::sync::atomic::Ordering::Relaxed);
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND(hwnd_raw as _),
            WM_COPYDATA,
            WPARAM(own as usize),
            LPARAM(&cds as *const _ as isize),
            SMTO_ABORTIFHUNG,
            300,
            None,
        );
    }
}
