// 检查更新：每 24 小时查一次 GitHub 最新发布；有新版本弹系统通知，点一下就下载、静默安装并重启，也可以在托盘菜单里开自动更新。
// 联网和下载放在子进程 `QuickView.exe --update …` 里做，做完就退出，常驻进程不加载网络库，空闲内存不变。
use crate::UserEvent;
use serde_json::{json, Value};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use tao::event_loop::EventLoopProxy;
use windows::core::{Interface, HSTRING};

const API: &str = "https://api.github.com/repos/Jianyuanxi/quickview/releases/latest";
const DOWNLOAD: &str = "https://github.com/Jianyuanxi/quickview/releases/download/";
const PAGE: &str = "https://github.com/Jianyuanxi/quickview/releases/latest";
/// 通知用的应用标识，名称和图标由安装包写在 HKCU\Software\Classes\AppUserModelId 下（没装过的开发版弹不出通知）
const AUMID: &str = "Jianyuanxi.QuickView";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const CHECK_EVERY: u64 = 24 * 3600;
const RETRY_AFTER: u64 = 3600;
/// 同一个版本通知过以后，隔这么久才再提醒一次；托盘菜单里一直看得到
const REMIND_EVERY: u64 = 7 * 24 * 3600;

pub enum Event {
    /// 检查完：有新版本是 Some；`bool` 为用户手动点的检查（没有更新、出错也要告诉他）
    Found(bool, Result<Option<Release>, String>),
    /// 用户点了“立即更新”
    Go,
    Downloaded(Result<PathBuf, String>),
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Release {
    pub version: String,
    url: String,
    sha256: String,
    note: String,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn dir() -> PathBuf {
    crate::info::data_dir().join("update")
}

// ---------- 子进程：联网 ----------

/// 测试用：QUICKVIEW_UPDATE_API=http://127.0.0.1:端口/latest 换成本地假发布，这时安装包也只认同一个地址下的
fn api() -> (String, String) {
    match std::env::var("QUICKVIEW_UPDATE_API") {
        Ok(u) if u.starts_with("http://127.0.0.1:") => {
            let base = u[..u.rfind('/').unwrap_or(0) + 1].to_string();
            (u, base)
        }
        _ => (API.into(), DOWNLOAD.into()),
    }
}

/// 用系统的 HTTP 客户端，跟随系统代理设置
fn fetch(url: &str) -> Result<Vec<u8>, String> {
    use windows::Foundation::Uri;
    use windows::Storage::Streams::DataReader;
    use windows::Web::Http::Filters::{HttpBaseProtocolFilter, HttpCacheReadBehavior, HttpCacheWriteBehavior};
    use windows::Web::Http::HttpClient;
    let go = || -> windows::core::Result<Result<Vec<u8>, String>> {
        let f = HttpBaseProtocolFilter::new()?;
        f.CacheControl()?.SetReadBehavior(HttpCacheReadBehavior::NoCache)?;
        f.CacheControl()?.SetWriteBehavior(HttpCacheWriteBehavior::NoCache)?;
        let c = HttpClient::Create(&f)?;
        c.DefaultRequestHeaders()?.UserAgent()?.TryParseAdd(&HSTRING::from("QuickView"))?; // GitHub 接口必须带 UA
        let r = c.GetAsync(&Uri::CreateUri(&HSTRING::from(url))?)?.join()?;
        if !r.IsSuccessStatusCode()? {
            return Ok(Err(format!("服务器返回 {}", r.StatusCode()?.0)));
        }
        let b = r.Content()?.ReadAsBufferAsync()?.join()?;
        let mut v = vec![0u8; b.Length()? as usize];
        DataReader::FromBuffer(&b)?.ReadBytes(&mut v)?;
        Ok(Ok(v))
    };
    go().map_err(|e| e.message())?
}

fn parse_version(s: &str) -> Option<[u32; 3]> {
    let v: Vec<u32> = s.trim_start_matches('v').split('.').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    v.try_into().ok()
}

/// 从发布信息里取出比 `current` 新的版本；安装包要在本仓库的下载地址下，并且带 SHA256
fn pick(v: &Value, current: &str, base: &str) -> Result<Option<Release>, String> {
    let tag = v["tag_name"].as_str().unwrap_or("");
    let new = parse_version(tag).ok_or("看不懂发布信息")?;
    if Some(new) <= parse_version(current) {
        return Ok(None);
    }
    let a = v["assets"].as_array().and_then(|a| a.iter().find(|a| a["name"].as_str().is_some_and(|n| n.ends_with("-Setup.exe")))).ok_or("新版本还没有安装包")?;
    let url = a["browser_download_url"].as_str().unwrap_or("");
    let sha = a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).unwrap_or("");
    if !url.starts_with(base) || sha.len() != 64 {
        return Err("安装包信息不对".into());
    }
    let note = v["body"].as_str().unwrap_or("").lines().map(|l| l.trim_start_matches(['-', '*', '#', ' ']).trim()).find(|l| !l.is_empty()).unwrap_or("");
    Ok(Some(Release { version: new.map(|x| x.to_string()).join("."), url: url.into(), sha256: sha.to_ascii_lowercase(), note: note.chars().take(120).collect() }))
}

fn check() -> Result<Option<Release>, String> {
    let (url, base) = api();
    let v: Value = serde_json::from_slice(&fetch(&url)?).map_err(|_| "看不懂发布信息")?;
    pick(&v, VERSION, &base)
}

fn download(r: &Release) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha256};
    if !r.url.starts_with(&api().1) {
        return Err("安装包地址不对".into());
    }
    let b = fetch(&r.url)?;
    let sha: String = Sha256::digest(&b).iter().map(|x| format!("{x:02x}")).collect();
    if sha != r.sha256 {
        return Err("安装包校验不通过".into());
    }
    let p = dir().join(format!("QuickView-{}-Setup.exe", r.version));
    std::fs::create_dir_all(dir()).and_then(|_| std::fs::write(&p, &b)).map_err(|e| e.to_string())?;
    Ok(p)
}

/// `--update check` / `--update get <Release JSON>`：结果写到标准输出 {"ok":…} 或 {"err":…}
pub fn child(args: &[String]) {
    std::thread::spawn(|| {
        // 网络卡死时别让子进程一直挂着
        std::thread::sleep(std::time::Duration::from_secs(600));
        std::process::exit(1);
    });
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let r = match args {
        [a] if a == "check" => check().map(|r| json!(r)),
        [a, j] if a == "get" => serde_json::from_str::<Release>(j).map_err(|e| e.to_string()).and_then(|r| download(&r)).map(|p| json!(p)),
        _ => Err("参数不对".into()),
    };
    use std::io::Write;
    let _ = write!(std::io::stdout(), "{}", r.map(|v| json!({ "ok": v })).unwrap_or_else(|e| json!({ "err": e })));
}

fn run<T: serde::de::DeserializeOwned>(args: &[&str]) -> Result<T, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let o = Command::new(exe).arg("--update").args(args).output().map_err(|e| e.to_string())?;
    let mut v: Value = serde_json::from_slice(&o.stdout).map_err(|_| "联网超时")?;
    match v["err"].as_str() {
        Some(e) => Err(e.into()),
        None => serde_json::from_value(v["ok"].take()).map_err(|e| e.to_string()),
    }
}

// ---------- 通知 ----------

static TOAST: std::sync::Mutex<Option<windows::UI::Notifications::ToastNotification>> = std::sync::Mutex::new(None);

/// 弹系统通知；`click` 是点通知时做什么："go" 开始更新、"page" 打开发布页、"" 什么都不做
fn toast(proxy: &EventLoopProxy<UserEvent>, title: &str, text: &str, click: &str) {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager};
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let buttons = if click == "go" { r#"<actions><action content="立即更新" arguments="go"/><action content="以后再说" arguments=""/></actions>"# } else { "" };
    let xml = format!(
        r#"<toast launch="{click}"><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual>{buttons}<audio silent="true"/></toast>"#,
        esc(title),
        esc(text)
    );
    let p = proxy.clone();
    let show = || -> windows::core::Result<()> {
        let x = XmlDocument::new()?;
        x.LoadXml(&HSTRING::from(xml))?;
        let t = ToastNotification::CreateToastNotification(&x)?;
        t.SetTag(&HSTRING::from("update"))?; // 新通知顶掉旧的，通知中心里只留一条
        t.Activated(&TypedEventHandler::new(move |_, a: windows::core::Ref<windows::core::IInspectable>| {
            let arg = a.ok()?.cast::<ToastActivatedEventArgs>()?.Arguments()?.to_string();
            match arg.as_str() {
                "go" => drop(p.send_event(UserEvent::Update(Event::Go))),
                "page" => crate::native::shell_open(PAGE),
                _ => {}
            }
            Ok(())
        }))?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?.Show(&t)?;
        *TOAST.lock().unwrap() = Some(t); // 留着对象，进了通知中心再点也还能收到
        Ok(())
    };
    let _ = show();
}

// ---------- 常驻进程：什么时候查、查到了怎么办 ----------

pub struct Updater {
    proxy: EventLoopProxy<UserEvent>,
    pub auto: bool,
    /// 下次自动检查的时间（unix 秒）
    next: u64,
    /// 上次通知的版本和时间
    told: (String, u64),
    pub found: Option<Release>,
    checking: bool,
    downloading: bool,
    /// 用户点了更新：下载完马上装，不等空闲
    asked: bool,
    ready: Option<PathBuf>,
}

impl Updater {
    pub fn new(proxy: EventLoopProxy<UserEvent>, just_updated: bool) -> Self {
        let v: Value = std::fs::read(crate::info::data_dir().join("update.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // 刚开机时先别抢网络，至少等一分钟；时钟往回调过的也按一天内算
        let next = v["next"].as_u64().unwrap_or(0).clamp(now() + 60, now() + CHECK_EVERY);
        if just_updated {
            toast(&proxy, &format!("QuickView 已更新到 {VERSION}"), "点这里看更新了什么", "page");
        }
        Updater {
            proxy,
            auto: v["auto"].as_bool().unwrap_or(false),
            next,
            told: (v["told"].as_str().unwrap_or("").into(), v["told_at"].as_u64().unwrap_or(0)),
            found: None,
            checking: false,
            downloading: false,
            asked: false,
            ready: None,
        }
    }

    fn save(&self) {
        let v = json!({ "auto": self.auto, "next": self.next, "told": self.told.0, "told_at": self.told.1 });
        let _ = std::fs::write(crate::info::data_dir().join("update.json"), v.to_string());
    }

    pub fn set_auto(&mut self, on: bool) {
        self.auto = on;
        self.save();
        if on {
            self.check(false);
        }
    }

    pub fn check(&mut self, manual: bool) {
        if self.checking || self.downloading {
            return;
        }
        self.checking = true;
        let p = self.proxy.clone();
        std::thread::spawn(move || {
            let _ = p.send_event(UserEvent::Update(Event::Found(manual, run(&["check"]))));
        });
    }

    fn download(&mut self) {
        let Some(r) = self.found.clone() else { return };
        if self.downloading || self.ready.is_some() {
            return;
        }
        self.downloading = true;
        let p = self.proxy.clone();
        std::thread::spawn(move || {
            let _ = p.send_event(UserEvent::Update(Event::Downloaded(run(&["get", &json!(r).to_string()]))));
        });
    }

    /// 每 30 秒调一次；`idle` 是预览窗口没开着。返回 true 表示安装程序已启动，本进程该退出了
    pub fn tick(&mut self, idle: bool) -> bool {
        if now() >= self.next {
            self.next = now() + RETRY_AFTER; // 查成功后再改成一天
            if self.ready.is_none() {
                let _ = std::fs::remove_dir_all(dir()); // 上次更新用过的安装包
                self.check(false);
            }
        }
        (idle || self.asked) && self.install()
    }

    pub fn handle(&mut self, e: Event, idle: bool) -> bool {
        match e {
            Event::Found(manual, r) => {
                self.checking = false;
                match r {
                    Ok(Some(r)) => {
                        self.next = now() + CHECK_EVERY;
                        let due = self.told.0 != r.version || now().saturating_sub(self.told.1) >= REMIND_EVERY;
                        self.found = Some(r.clone());
                        if self.auto && !manual {
                            self.download();
                        } else if manual || due {
                            self.told = (r.version.clone(), now());
                            toast(&self.proxy, &format!("QuickView {} 可以更新了", r.version), &r.note, "go");
                        }
                    }
                    Ok(None) => {
                        self.next = now() + CHECK_EVERY;
                        if manual {
                            toast(&self.proxy, "QuickView 已是最新版本", &format!("当前版本 {VERSION}"), "");
                        }
                    }
                    Err(e) if manual => toast(&self.proxy, "检查更新失败", &format!("{e}。点这里打开下载页"), "page"),
                    Err(_) => {}
                }
                self.save();
            }
            Event::Go => {
                self.asked = true;
                if self.ready.is_none() {
                    toast(&self.proxy, "正在下载更新…", "下载完会自动安装并重启 QuickView", "");
                }
                self.download();
                return self.install();
            }
            Event::Downloaded(r) => {
                self.downloading = false;
                match r {
                    Ok(p) => self.ready = Some(p),
                    Err(e) => {
                        if self.asked {
                            toast(&self.proxy, "更新失败", &format!("{e}。点这里打开下载页"), "page");
                        }
                        self.asked = false;
                    }
                }
                return (idle || self.asked) && self.install();
            }
        }
        false
    }

    /// 启动静默安装；安装程序带 /UPDATED=1 时装完会重新打开 QuickView
    fn install(&mut self) -> bool {
        let Some(p) = self.ready.take() else { return false };
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        let cmd = |flags| Command::new(&p).args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/UPDATED=1"]).creation_flags(flags).spawn();
        if cmd(CREATE_BREAKAWAY_FROM_JOB).or_else(|_| cmd(0)).is_ok() {
            return true;
        }
        self.asked = false;
        toast(&self.proxy, "更新失败", "安装程序打不开。点这里打开下载页", "page");
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_release() {
        let rel = |tag: &str, url: &str, digest: &str| {
            json!({"tag_name": tag, "body": "\n- 修复 A\n- 新增 B", "assets": [{"name": "x.zip"}, {"name": "QuickView-Setup.exe", "browser_download_url": url, "digest": digest}]})
        };
        let (ok_url, ok_sha) = (format!("{DOWNLOAD}v0.1.12/QuickView-0.1.12-Setup.exe"), format!("sha256:{}", "A".repeat(64)));
        let r = pick(&rel("v0.1.12", &ok_url, &ok_sha), "0.1.9", DOWNLOAD).ok().flatten().unwrap(); // 12 > 9，不能按字符串比
        assert_eq!((r.version.as_str(), r.note.as_str(), r.sha256), ("0.1.12", "修复 A", "a".repeat(64)));
        assert!(matches!(pick(&rel("v0.1.12", &ok_url, &ok_sha), "0.1.12", DOWNLOAD), Ok(None)));
        assert!(matches!(pick(&rel("v0.1.12", &ok_url, &ok_sha), "0.2.0", DOWNLOAD), Ok(None)));
        assert!(pick(&rel("v0.1.12", "https://example.com/a-Setup.exe", &ok_sha), "0.1.9", DOWNLOAD).is_err());
        assert!(pick(&rel("v0.1.12", &ok_url, ""), "0.1.9", DOWNLOAD).is_err());
        assert!(pick(&rel("nightly", &ok_url, &ok_sha), "0.1.9", DOWNLOAD).is_err());
    }
}
