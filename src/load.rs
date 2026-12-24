//! What requests load from elsewhere: a page at an address, the files that
//! pages name, and those of `downloadFrom`.

use super::form::{base, invalid, parameter, Form};
use super::{late, size, Config, Fail, Server};
use mucraft::formats::web::resolve;
use mucraft::formats::web::script::{Ask, Reply};
use mucraft::formats::xml::Element;
use mucraft::js::regex::Regex;
use mucraft::ops::File;
use mucraft::util::codepage;
use mucraft::util::json::Json;
use mucraft::util::net::{Answer, Cookie, Header, Loader, Rules, Trouble, Url};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What a wrong address is told.
const WANT_URL: &str = "want an absolute URL with an http or https scheme and a host, such as";

pub const FORBIDDEN: &str = "Forbidden: this server does not reach that address";

/// The rules of a part of the server: those of `--webhook-deny-list` and its
/// like.
pub fn rules(c: &Config, part: &str) -> Rules {
    let list = |n: &str| c.list(&format!("{part}-{n}-list")).iter().filter_map(|r| Regex::new(r, "").ok()).collect();
    Rules { allow: list("allow"), deny: list("deny"), no_private: c.on(&format!("{part}-deny-private-ips")), no_public: c.on(&format!("{part}-deny-public-ips")) }
}

/// How long to wait before another try, in seconds: twice as long each time.
pub fn pause(tried: usize, least: f64, most: f64) -> f64 {
    (least * 2f64.powi(tried.min(30) as i32)).min(most)
}

/// Whether another try could help.
pub fn again(a: &Result<Answer, Trouble>) -> bool {
    match a {
        Ok(a) => a.status == 429 || a.status >= 500,
        Err(e) => matches!(e, Trouble::Refused(_) | Trouble::Dropped | Trouble::Late),
    }
}

/// An http address in a field, or what the field wants.
pub fn address(text: &str, example: &str) -> Result<Url, String> {
    let given = text.trim().to_ascii_lowercase();
    match Url::parse(text) {
        Ok(u) if given.starts_with("http://") || given.starts_with("https://") => Ok(u),
        _ => Err(format!("{WANT_URL} {example}")),
    }
}

/// Text with the characters that its server says it has, as UTF-8 with a
/// mark that says so.
fn as_utf8(a: Answer) -> Vec<u8> {
    let kind = a.header("Content-Type").unwrap_or("").to_string();
    let marked = a.body.starts_with(b"\xEF\xBB\xBF") || a.body.starts_with(b"\xFF\xFE") || a.body.starts_with(b"\xFE\xFF");
    let page = parameter(&kind, "charset").and_then(|c| codepage::named(&c.to_ascii_lowercase()));
    match page.filter(|_| !marked && !kind.starts_with("image/")) {
        None => a.body,
        Some(65001) => [b"\xEF\xBB\xBF", &a.body[..]].concat(),
        Some(p) => ("\u{FEFF}".to_string() + &codepage::decode(p, &a.body)).into_bytes(),
    }
}

/// Statuses in a field: 499 stands for 400 to 499.
fn statuses(form: &Form, name: &str, usual: &[u16]) -> Result<Vec<u16>, Fail> {
    let Some(j) = form.json(name) else { return Ok(usual.to_vec()) };
    let one = |v: &Json| v.as_num().filter(|n| (100.0..=599.0).contains(n) && n.fract() == 0.0).map(|n| n as u16);
    j.as_arr().and_then(|l| l.iter().map(one).collect()).ok_or_else(|| Fail(400, invalid(name, form.text(name).unwrap_or(""), "a JSON list of statuses from 100 to 599")))
}

fn counts(list: &[u16], status: u16) -> bool {
    list.iter().any(|s| *s == status || s % 100 == 99 && s / 100 == status / 100)
}

fn words(form: &Form, name: &str) -> Result<Vec<String>, Fail> {
    let Some(j) = form.json(name) else { return Ok(Vec::new()) };
    j.as_arr().and_then(|l| l.iter().map(|v| v.as_str().map(String::from)).collect()).ok_or_else(|| Fail(400, invalid(name, form.text(name).unwrap_or(""), "a JSON list of strings")))
}

fn cookies(form: &Form) -> Result<Vec<Cookie>, Fail> {
    let bad = |i: usize, why: &str| Fail(400, format!("Invalid form data: form field 'cookies' is invalid: cookie {i}: {why}"));
    let Some(Json::Arr(list)) = form.json("cookies") else { return Ok(Vec::new()) };
    let read = |(i, c): (usize, &Json)| {
        let text = |n: &str| c.get(n).and_then(|v| v.as_str()).filter(|v| !v.is_empty());
        let need = |n: &str| text(n).ok_or_else(|| bad(i, &format!("\"{n}\" is required")));
        if let Some(s) = text("sameSite").filter(|s| !["Strict", "Lax", "None"].contains(s)) {
            return Err(bad(i, &format!("\"sameSite\" is invalid (got \"{s}\", want Strict, Lax or None)")));
        }
        Ok(Cookie {
            name: need("name")?.into(),
            value: c.get("value").and_then(|v| v.as_str()).ok_or_else(|| bad(i, "\"value\" is required"))?.into(),
            domain: need("domain")?.trim_matches('.').to_ascii_lowercase(),
            only: false,
            path: text("path").unwrap_or("/").into(),
            secure: c.get("secure").and_then(|v| v.as_bool()).unwrap_or(false),
            until: None,
        })
    };
    list.iter().enumerate().map(read).collect()
}

/// Headers, each with the addresses that `;scope=…` at its end names.
fn headers(form: &Form) -> Result<Vec<Header>, Fail> {
    let bad = |why: String| Fail(400, format!("Invalid form data: form field 'extraHttpHeaders' is invalid: {why}"));
    let Some(Json::Obj(all)) = form.json("extraHttpHeaders") else { return Ok(Vec::new()) };
    if all.len() > 64 {
        return Err(bad(format!("it has {} headers, want at most 64", all.len())));
    }
    let read = |(name, v): (String, Json)| {
        let v = v.as_str().ok_or_else(|| bad(format!("the value of '{name}' is no string")))?;
        let (value, scope) = match v.rfind(";scope=").or_else(|| v.rfind("; scope=")) {
            None => (v, None),
            Some(i) => {
                let r = v[i..].split_once('=').map_or("", |x| x.1).trim();
                (v[..i].trim_end(), Some(Regex::new(r, "").map_err(|e| bad(format!("the scope of '{name}' is no regular expression: {e}")))?))
            }
        };
        Ok(Header { name, value: value.into(), scope })
    };
    all.into_iter().map(read).collect()
}

/// Why a file is not there.
enum Fault {
    /// The form does not have it.
    Missing,
    Status(u16),
    Failed(Trouble),
}

/// The files that a page names: those of the form by their names without
/// folders, others from their addresses.
pub struct Files<'a> {
    form: &'a Form,
    loader: Loader,
    got: Mutex<HashMap<String, Option<Arc<Vec<u8>>>>>,
    faults: Mutex<Vec<(String, Fault)>>,
    /// Statuses of the page, and of what it names, that are failures.
    page: Vec<u16>,
    parts: Vec<u16>,
    /// Domains whose statuses, and whose failures, do not count.
    any_status: Vec<String>,
    any_fault: Vec<String>,
}

impl<'a> Files<'a> {
    pub fn new(s: &Server, form: &'a Form, until: Instant) -> Result<Files<'a>, Fail> {
        let mut loader = Loader::new(rules(&s.config, "chromium"), until.saturating_duration_since(Instant::now()));
        loader.most = 256 << 20;
        loader.cache = s.cache.clone();
        loader.headers = headers(form)?;
        loader.cookies = Mutex::new(cookies(form)?);
        if let Some(a) = form.text("userAgent") {
            loader.agent = a.into();
        }
        Ok(Files {
            form,
            loader,
            got: Mutex::default(),
            faults: Mutex::default(),
            page: statuses(form, "failOnHttpStatusCodes", &[499, 599])?,
            parts: statuses(form, "failOnResourceHttpStatusCodes", &[])?,
            any_status: words(form, "ignoreResourceHttpStatusDomains")?,
            any_fault: words(form, "ignoreResourceLoadingFailedDomains")?,
        })
    }

    /// The page at an address, as HTML, and where it was at last.
    pub fn page(&self, url: &Url) -> Result<(Vec<u8>, Url), Fail> {
        let a = self.loader.get(url).map_err(|e| match e {
            Trouble::Denied(_) => Fail(403, FORBIDDEN.into()),
            Trouble::NoHost(_) => Fail(400, format!("Invalid form data: form field 'url' is invalid: {e}")),
            Trouble::Late => late(),
            e => Fail(400, format!("The page at '{url}' could not be loaded: {e}")),
        })?;
        if counts(&self.page, a.status) {
            return Err(Fail(409, format!("Invalid HTTP status code from the main page: {} {}", a.status, super::http::reason(a.status)).trim_end().into()));
        }
        let at = a.url.clone();
        let kind = a.header("Content-Type").unwrap_or("text/html").split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        let word = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
        let html = match kind.as_str() {
            k if k.starts_with("image/") => {
                self.got.lock().unwrap_or_else(|e| e.into_inner()).insert(at.to_string(), Some(Arc::new(a.body)));
                format!("<!doctype html><title>{0}</title><body style='margin: 0'><img src=\"{0}\">", word(&at.to_string())).into_bytes()
            }
            k if k.contains("html") || k.contains("xml") || k.is_empty() => as_utf8(a),
            k if k.starts_with("text/") || k.ends_with("json") || k.ends_with("javascript") => {
                let text = mucraft::formats::html::decode(&as_utf8(a));
                format!("\u{FEFF}<!doctype html><pre style='white-space: pre-wrap; overflow-wrap: break-word'>{}", word(text.trim_start_matches('\u{FEFF}'))).into_bytes()
            }
            k => return Err(Fail(400, format!("The page at '{url}' could not be loaded: it is no web page but {k}"))),
        };
        Ok((html, at))
    }

    /// Loads the sheets, scripts and pictures that a page names, many at a time.
    pub fn ahead(&self, html: &Element, path: &str) {
        fn walk(e: &Element, add: &mut dyn FnMut(&str)) {
            match e.tag() {
                "link" if e.attr("rel").is_some_and(|r| r.to_ascii_lowercase().split_ascii_whitespace().any(|r| r == "stylesheet")) => {
                    if let Some(h) = e.attr("href") {
                        add(h);
                    }
                }
                // Which picture of a set is taken comes out later.
                "img" | "script" if e.attr("srcset").is_none() => {
                    if let Some(h) = e.attr("src") {
                        add(h);
                    }
                }
                _ => {}
            }
            e.elements().for_each(|c| walk(c, add));
        }
        let mut names: Vec<String> = Vec::new();
        let base = mucraft::formats::web::base_of(html, path);
        walk(html, &mut |h| {
            let n = resolve(&base, h);
            if !names.contains(&n) {
                names.push(n);
            }
        });
        let urls: Vec<Url> = names.iter().filter_map(|n| Url::parse(n).ok()).collect();
        self.loader.get_all(&urls, 12, &|i, a| {
            self.take(&urls[i], a);
        });
    }

    /// Keeps an answer, or what went wrong.
    fn take(&self, url: &Url, a: Result<Answer, Trouble>) -> Option<Arc<Vec<u8>>> {
        let (data, fault) = match a {
            Ok(a) if a.status >= 400 => (None, Some(Fault::Status(a.status))),
            Ok(a) => (Some(Arc::new(as_utf8(a))), None),
            Err(e) => (None, Some(Fault::Failed(e))),
        };
        if let Some(f) = fault {
            self.faults.lock().unwrap_or_else(|e| e.into_inner()).push((url.to_string(), f));
        }
        self.got.lock().unwrap_or_else(|e| e.into_inner()).insert(url.to_string(), data.clone());
        data
    }

    /// A file by the name that the page has for it.
    pub fn get(&self, name: &str) -> Option<Vec<u8>> {
        if let Ok(url) = Url::parse(name) {
            let known = self.got.lock().unwrap_or_else(|e| e.into_inner()).get(&url.to_string()).cloned();
            return known.unwrap_or_else(|| self.take(&url, self.loader.part(&url))).map(|d| d.to_vec());
        }
        let found = if name.contains("://") || name.starts_with("//") { None } else { self.form.file(name.rsplit(['/', '\\']).next().unwrap_or("")) };
        if found.is_none() {
            let mut f = self.faults.lock().unwrap_or_else(|e| e.into_inner());
            if !f.iter().any(|(n, _)| n == name) {
                f.push((name.to_string(), Fault::Missing));
            }
        }
        found.map(|f| f.data.to_vec())
    }

    /// What a script of the page asks for.
    pub fn ask(&self, a: &Ask) -> Option<Reply> {
        let Ok(url) = Url::parse(&a.url) else {
            return self.get(&a.url).map(|body| Reply { status: 200, headers: Vec::new(), body, url: a.url.clone() });
        };
        let fault = match self.loader.fetch(&a.method, &url, &a.headers, &a.body) {
            Ok(r) => {
                if r.status >= 400 {
                    self.faults.lock().unwrap_or_else(|e| e.into_inner()).push((url.to_string(), Fault::Status(r.status)));
                }
                return Some(Reply { status: r.status, headers: r.headers, body: r.body, url: r.url.to_string() });
            }
            Err(e) => Fault::Failed(e),
        };
        self.faults.lock().unwrap_or_else(|e| e.into_inner()).push((url.to_string(), fault));
        None
    }

    /// Fails when what could not be loaded is among what must be, and notes
    /// the rest.
    pub fn check(&self, s: &Server) -> Result<(), Fail> {
        let faults = self.faults.lock().unwrap_or_else(|e| e.into_inner());
        if faults.is_empty() {
            return Ok(());
        }
        let within = |u: &str, list: &[String]| Url::parse(u).is_ok_and(|u| list.iter().any(|d| u.within(d)));
        let list = |f: &dyn Fn(&str, &Fault) -> Option<String>| faults.iter().filter_map(|(u, w)| f(u, w)).collect::<Vec<_>>().join(", ");
        let status = list(&|u, w| match w {
            Fault::Status(n) if counts(&self.parts, *n) && !within(u, &self.any_status) => Some(format!("{u}: {n} {}", super::http::reason(*n)).trim_end().into()),
            _ => None,
        });
        if !status.is_empty() {
            return Err(Fail(409, format!("Invalid HTTP status code from resources: {status}")));
        }
        if self.form.flag("failOnResourceLoadingFailed", false) {
            let lost = list(&|u, w| match w {
                Fault::Missing => Some(u.to_string()),
                // Slow and distrusted servers do not count.
                Fault::Failed(Trouble::Late | Trouble::Tls(_)) | Fault::Status(_) => None,
                Fault::Failed(e) => (!within(u, &self.any_fault)).then(|| if matches!(e, Trouble::Denied(_)) { format!("{u}: forbidden") } else { format!("{u}: {e}") }),
            });
            if !lost.is_empty() {
                return Err(Fail(409, format!("The page could not load: {lost}")));
            }
        }
        let all = list(&|u, w| {
            Some(match w {
                Fault::Missing => u.to_string(),
                Fault::Status(n) => format!("{u}: {n}"),
                Fault::Failed(e) => format!("{u}: {e}"),
            })
        });
        s.log("warn", "the page names files that could not be loaded", &[("files", all.into())]);
        Ok(())
    }
}

/// Loads the files of `downloadFrom` into the form.
pub fn download(s: &Server, form: &mut Form, until: Instant) -> Result<(), Fail> {
    let Some(text) = form.text("downloadFrom").map(|t| t.to_string()) else {
        form.fields.retain(|f| f.0 != "downloadFrom");
        return Ok(());
    };
    let bad = |why: &str| Fail(400, format!("Invalid form data: form field 'downloadFrom' {why}"));
    if s.config.on("api-disable-download-from") {
        return Err(bad("is disabled on this instance; send the request without it"));
    }
    let Ok(Json::Arr(list)) = Json::parse(&text) else { return Err(Fail(400, invalid("downloadFrom", &text, "a JSON list"))) };
    let number = |n: &str| s.config.get(&format!("api-download-from-{n}")).parse::<usize>().unwrap_or(0);
    let most = number("max-entries");
    if most > 0 && list.len() > most {
        return Err(bad(&format!("is invalid: it has {} entries, want at most {most}", list.len())));
    }
    struct Entry {
        url: Url,
        headers: Vec<(String, String)>,
        name: Option<String>,
    }
    let mut entries = Vec::new();
    for (i, e) in list.iter().enumerate() {
        let wrong = |why: &str| bad(&format!("entry {i} is invalid ({why})"));
        let url = address(e.get("url").and_then(|u| u.as_str()).unwrap_or(""), "https://example.com/file.pdf").map_err(|w| wrong(&w))?;
        let headers = match e.get("extraHttpHeaders") {
            None | Some(Json::Null) => Vec::new(),
            Some(Json::Obj(h)) => h.iter().map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect::<Option<_>>().ok_or_else(|| wrong("want strings in \"extraHttpHeaders\""))?,
            _ => return Err(wrong("want a JSON object in \"extraHttpHeaders\"")),
        };
        let name = e.get("filename").and_then(|n| n.as_str()).map(base).filter(|n| !n.is_empty());
        entries.push(Entry { url, headers, name });
    }
    let mut loader = Loader::new(rules(&s.config, "api-download-from"), until.saturating_duration_since(Instant::now()));
    loader.most = size(s.config.get("api-body-limit")).unwrap_or(2 << 30);
    let tries = number("max-retry");
    let one = |i: usize, e: &Entry| -> Result<File, Fail> {
        let lost = |why: String| Fail(400, format!("Unable to download file from '{}': {why}", e.url));
        let mut tried = 0;
        let a = loop {
            let a = loader.fetch("GET", &e.url, &e.headers, &[]);
            let wait = Duration::from_secs_f64(pause(tried, 1.0, 30.0));
            if tried >= tries || !again(&a) || Instant::now() + wait >= until {
                break a;
            }
            tried += 1;
            std::thread::sleep(wait);
        };
        let a = a.map_err(|t| match t {
            Trouble::Denied(_) => Fail(403, FORBIDDEN.into()),
            Trouble::NoHost(_) => bad(&format!("entry {i} is invalid ({t})")),
            Trouble::Late => late(),
            t => lost(t.to_string()),
        })?;
        if !(200..300).contains(&a.status) {
            return Err(lost(format!("the server answered {} {}", a.status, super::http::reason(a.status)).trim_end().into()));
        }
        let told = || {
            let h = a.header("Content-Disposition")?;
            parameter(h, "filename*").and_then(|v| v.splitn(3, '\'').nth(2).map(super::http::unescape)).or_else(|| parameter(h, "filename")).map(|n| base(&n))
        };
        let last = || Some(base(&super::http::unescape(e.url.path.split('?').next().unwrap_or("")))).filter(|n| n.trim_matches('.').contains('.'));
        let name = e.name.clone().or_else(|| told().filter(|n| !n.is_empty())).or_else(last).ok_or_else(|| lost("nothing names the file. Set 'filename' on the entry, such as [{\"url\":\"https://example.com/file\",\"filename\":\"file.pdf\"}], or make the server send a 'Content-Disposition' header with a filename".into()))?;
        Ok(File::new(name, a.body))
    };
    let lines = match number("max-concurrency") {
        0 => entries.len(),
        n => n.min(entries.len()),
    };
    let next = std::sync::atomic::AtomicUsize::new(0);
    let made: Mutex<Vec<Option<Result<File, Fail>>>> = Mutex::new(entries.iter().map(|_| None).collect());
    std::thread::scope(|t| {
        for _ in 0..lines.min(256) {
            t.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(e) = entries.get(i) else { return };
                let r = one(i, e);
                made.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(r);
            });
        }
    });
    let mut room = loader.most;
    for f in made.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().flatten() {
        let f = f?;
        room = room.checked_sub(f.data.len()).ok_or_else(|| Fail(413, "The downloaded files are too large".into()))?;
        form.add(f);
    }
    form.fields.retain(|f| f.0 != "downloadFrom");
    Ok(())
}
