//! Which request goes where, and the routes for PDF files.

use super::form::{field, invalid, Field, Form, Kind};
use super::http::{Request, Response};
use super::web::From;
use super::{load, office, openapi, send, web, Fail, Server};
use mucraft::ops::{self, File, Stage};
use mucraft::pdf::document::Document;
use mucraft::util::json::Json;
use std::sync::Arc;
use std::time::Instant;

/// The Gotenberg whose routes and fields these are: clients ask for it to know what they may send.
/// `/` and `/debug` tell the version of this program.
pub const VERSION: &str = "9.14.0";

/// Fields that every route with a form takes.
pub const COMMON: &[Field] = &[field("downloadFrom", Kind::List, "files to download first: [{\"url\": …, \"extraHttpHeaders\": {…}, \"filename\": …}]")];

pub const STAGES: &[Field] = &[field("stages", Kind::List, "operations on the PDF files, in order: [{\"op\": \"merge\"}, …]")];

/// Fields of the routes that read.
pub const READ: &[Field] = &[field("password", Kind::Text, "opens encrypted files")];
pub const READ_FORM: &[Field] = &[field("pages", Kind::Text, "the fields on these pages only")];

/// What the routes that read tell.
pub const READERS: [(&str, &str); 7] = [
    ("info", "pages, version, and whether a file is encrypted, tagged, linearized, signed or has fields"),
    ("metadata", "title, author and dates"),
    ("bookmarks", "the bookmarks"),
    ("attachments", "the attached files"),
    ("form", "the fields of the form, with the values that each takes"),
    ("pages", "the size, boxes and turn of each page"),
    ("signatures", "the signatures, what each says and whether it holds"),
];

/// Where the pages of the routes for them come from.
pub const WEB: [(&str, From, &str); 3] = [("html", From::Html, "HTML"), ("markdown", From::Markdown, "Markdown in a page of HTML"), ("url", From::Url, "The page at an address")];

/// The fields of a page that comes from there.
pub fn own(from: From) -> &'static [Field] {
    if from == From::Url { web::URL } else { &[] }
}

type Answer = Result<Response, Fail>;

/// Whether the path is one that everybody may ask.
pub(super) fn open(s: &Server, q: &Request) -> bool {
    q.path.strip_prefix(s.config.get("api-root-path").trim_end_matches('/')) == Some("/health")
}

/// The route of a request, for counting, and the answer.
pub(super) fn dispatch(s: &Arc<Server>, q: Request, trace: &str, until: Instant) -> (String, Answer) {
    if !open(s, &q) {
        if let Err(f) = s.auth.allows(s, &q) {
            return ("none".into(), Err(f));
        }
    }
    let root = s.config.get("api-root-path").trim_end_matches('/').to_string();
    let path = match q.path.strip_prefix(&root) {
        Some("") => "/".to_string(),
        Some(p) if p.starts_with('/') => p.to_string(),
        _ => return ("none".into(), Err(missing(&q.path))),
    };
    let get = |a: Answer| -> Answer {
        match q.method.as_str() {
            "GET" | "HEAD" => a,
            m => Err(Fail(405, format!("The route '{}' does not accept the {m} method. Use one of: GET, HEAD", q.path))),
        }
    };
    let off = |n: &str| s.config.on(n);
    let system = match path.as_str() {
        "/" => get(Ok(Response::new(200, "text/html; charset=UTF-8", concat!("Hey, MuCraft ", env!("CARGO_PKG_VERSION"), " has no UI, it's an API. Its routes are those of Gotenberg 9; <a href=\"openapi.yaml\">openapi.yaml</a> describes them.")))),
        "/health" => get(Ok(health())),
        "/version" => get(Ok(Response::text(200, VERSION))),
        "/metrics" | "/prometheus/metrics" => get(Ok(Response::new(200, "text/plain; version=0.0.4; charset=utf-8", s.metrics()))),
        "/openapi.yaml" => get(Ok(Response::new(200, "application/yaml", openapi::yaml(s)))),
        "/debug" if off("api-enable-debug-route") => get(Ok(debug(s))),
        _ => {
            let (route, a) = post(s, q, &path, trace, until);
            return (route.unwrap_or_else(|| "none".into()), a);
        }
    };
    (if path == "/prometheus/metrics" { "/metrics".into() } else { path }, system)
}

fn missing(path: &str) -> Fail {
    Fail(404, format!("The route '{path}' does not exist. Check the path, and that this server has the routes for it"))
}

fn health() -> Response {
    let up = || Json::Obj(vec![("status".into(), "up".into()), ("timestamp".into(), super::now().into())]);
    let details = Json::Obj(vec![("chromium".into(), up()), ("libreoffice".into(), up())]);
    Response::new(200, "application/json; charset=UTF-8", Json::Obj(vec![("status".into(), "up".into()), ("details".into(), details)]).to_string())
}

fn debug(s: &Server) -> Response {
    let flags = super::FLAGS.iter().map(|f| (f.0.to_string(), s.config.get(f.0).into())).collect();
    let modules = ["api", "chromium", "libreoffice", "pdf"].map(Json::from).to_vec();
    let o = vec![("version", env!("CARGO_PKG_VERSION").into()), ("architecture", std::env::consts::ARCH.into()), ("modules", Json::Arr(modules)), ("flags", Json::Obj(flags))];
    Response::new(200, "application/json; charset=UTF-8", Json::Obj(o.into_iter().map(|(k, v)| (k.to_string(), v)).collect()).to_string())
}

/// The routes that take a form.
fn post(s: &Arc<Server>, q: Request, path: &str, trace: &str, until: Instant) -> (Option<String>, Answer) {
    let on = |n: &str| !s.config.on(n);
    enum To {
        Web { from: From, picture: bool },
        Office,
        Pipe,
        Op(&'static ops::Op),
        Read(&'static str),
    }
    let to = match path {
        p if p.starts_with("/forms/chromium/") && on("chromium-disable-routes") => {
            let (what, from) = p["/forms/chromium/".len()..].split_once('/').unwrap_or_default();
            match (what, WEB.iter().find(|w| w.0 == from)) {
                ("convert" | "screenshot", Some(w)) => To::Web { from: w.1, picture: what == "screenshot" },
                _ => return (None, Err(missing(&q.path))),
            }
        }
        "/forms/libreoffice/convert" if on("libreoffice-disable-routes") => To::Office,
        "/forms/pdf/pipe" if on("pdf-disable-routes") => To::Pipe,
        p if p.starts_with("/forms/pdf/") && on("pdf-disable-routes") => {
            let n = &p["/forms/pdf/".len()..];
            match (READERS.iter().find(|r| r.0 == n), ops::find(n)) {
                (Some(r), _) => To::Read(r.0),
                (_, Some(o)) => To::Op(o),
                _ => return (None, Err(missing(&q.path))),
            }
        }
        _ => return (None, Err(missing(&q.path))),
    };
    let route = Some(path.to_string());
    match q.method.as_str() {
        "POST" => {}
        "OPTIONS" => return (route, Ok(Response { status: 204, headers: vec![("Allow".into(), "OPTIONS, POST".into())], body: Vec::new() })),
        m => return (route, Err(Fail(405, format!("The route '{}' does not accept the {m} method. Use one of: OPTIONS, POST", q.path)))),
    }
    let kind = q.header("Content-Type").unwrap_or("").to_string();
    if !kind.trim().to_ascii_lowercase().starts_with("multipart/form-data") {
        return (route, Err(Fail(415, "The request must be multipart/form-data".into())));
    }
    let away = send::Hook::read(s, &q, trace).and_then(|h| Ok((h, send::Object::read(s, &q)?)));
    let (hook, object) = match away {
        Err(f) => return (route, Err(f)),
        Ok((Some(_), Some(_))) => return (route, Err(Fail(400, format!("A result goes to a webhook or to the bucket: send the request without '{}' or without 'Gotenberg-Webhook-Url'", send::KEY)))),
        Ok((h, o)) if (h.is_some() || o.is_some()) && matches!(to, To::Read(_)) => {
            let name = if h.is_some() { "Gotenberg-Webhook-Url" } else { send::KEY };
            return (route, Err(Fail(400, format!("The route '{}' answers directly: send the request without '{name}'", q.path))));
        }
        Ok(a) => a,
    };
    let name = q.header("Gotenberg-Output-Filename").filter(|n| !n.trim().is_empty()).map(|n| n.to_string());
    let gate = match to {
        To::Web { .. } => &s.web,
        To::Office => &s.office,
        _ => &s.pdf,
    }
    .clone();
    let me = s.clone();
    let work = move || {
        let mut form = Form::parse(&kind, &q.body).map_err(|e| Fail(400, format!("Invalid form data: {e}")))?;
        drop(q);
        mucraft::util::net::set_rules(load::rules(&me.config, "pdf"));
        load::download(&me, &mut form, until)?;
        form.sort();
        match to {
            To::Web { from, picture: false } => {
                known(&me, &form, &[own(from), COMMON, STAGES, web::PAGE, web::PRINT])?;
                let list = stages(&me, &form)?;
                let pdf = web::print(&me, &form, from, until)?;
                finish(list, vec![File::new(format!("{}.pdf", super::uuid()), pdf)], &form, name)
            }
            To::Web { from, picture: true } => {
                known(&me, &form, &[own(from), COMMON, web::PAGE, web::PICTURE])?;
                let (data, end) = web::picture(&me, &form, from, until)?;
                Ok(deliver(vec![File::new(format!("{}.{end}", super::uuid()), data)], name))
            }
            To::Office => {
                known(&me, &form, &[COMMON, STAGES, office::FIELDS])?;
                let list = stages(&me, &form)?;
                let used = assets(&list);
                let made = office::convert(&me, &form, &used)?;
                finish(list, made, &form, name)
            }
            To::Pipe => {
                known(&me, &form, &[COMMON, STAGES])?;
                let list = stages(&me, &form)?;
                if list.is_empty() {
                    return Err(Fail(400, "Invalid form data: form field 'stages' is required".into()));
                }
                has_files(&form)?;
                Ok(deliver(ops::run(&list, &form.files).map_err(failed)?, name))
            }
            To::Op(op) => {
                let mut stage = Stage::new(op.name);
                for (k, v) in &form.fields {
                    let Some(o) = op.option(k) else {
                        strange(&me, k)?;
                        continue;
                    };
                    if !v.is_empty() {
                        stage.options.set(o.name, op.read(k, v).map_err(|e| Fail(400, format!("Invalid form data: {e}")))?);
                    }
                }
                let list = [stage];
                ops::check(&list).map_err(|e| Fail(400, format!("Invalid form data: {}", e.trim_start_matches("stage 0: "))))?;
                has_files(&form)?;
                Ok(deliver(ops::run(&list, &form.files).map_err(failed)?, name))
            }
            To::Read(what) => {
                known(&me, &form, &[COMMON, READ, if what == "form" { READ_FORM } else { &[] }])?;
                has_files(&form)?;
                tell(what, &form)
            }
        }
    };
    let a = match hook {
        Some(h) => {
            let me = s.clone();
            h.run(s, move || me.work(&gate, until, work))
        }
        None => s.work(&gate, until, work).and_then(|r| match object {
            Some(o) => o.put(s, r, until),
            None => Ok(r),
        }),
    };
    (route, a)
}

fn has_files(form: &Form) -> Result<(), Fail> {
    if form.files.is_empty() { Err(Fail(400, "Invalid form data: no form file found: upload at least one under 'files'".into())) } else { Ok(()) }
}

/// What a stage says, as a sentence.
fn failed(e: String) -> Fail {
    if e.contains(mucraft::util::net::DENIED) {
        return Fail(403, load::FORBIDDEN.into());
    }
    let mut c = e.chars();
    Fail(400, c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default())
}

/// Checks the fields of a form against those of its route.
fn known(s: &Server, form: &Form, fields: &[&[Field]]) -> Result<(), Fail> {
    form.check(fields)?.into_iter().try_for_each(|k| strange(s, k))
}

/// A field that the route does not know is passed over, or refused where the
/// server is to be strict.
fn strange(s: &Server, name: &str) -> Result<(), Fail> {
    if s.config.on("api-strict-fields") {
        return Err(Fail(400, format!("Invalid form data: form field '{name}' is unknown to this route")));
    }
    s.log("warn", "a form field is unknown to the route and does nothing", &[("field", format!("{name:.100?}").into())]);
    Ok(())
}

/// The stages of a form, which may be none.
fn stages(s: &Server, form: &Form) -> Result<Vec<Stage>, Fail> {
    let Some(j) = form.json("stages") else { return Ok(Vec::new()) };
    if s.config.on("pdf-disable-stages") {
        return Err(Fail(400, "Invalid form data: form field 'stages' is disabled on this instance; send the request without it".into()));
    }
    let bad = |e: String| Fail(400, format!("Invalid form data: form field 'stages' is invalid: {e}"));
    let list = Stage::list(&j).map_err(bad)?;
    if !list.is_empty() {
        ops::check(&list).map_err(bad)?;
    }
    Ok(list)
}

/// The files that stages name.
pub fn assets(list: &[Stage]) -> Vec<String> {
    list.iter()
        .flat_map(|s| ops::find(&s.op).map_or(&[][..], |o| o.opts).iter().filter(|o| o.kind == ops::Kind::File).filter_map(|o| s.options.get(o.name)?.as_str().map(|n| n.to_string())))
        .collect()
}

/// Takes what a conversion made through the stages.
fn finish(list: Vec<Stage>, made: Vec<File>, form: &Form, name: Option<String>) -> Answer {
    if list.is_empty() {
        return Ok(deliver(made, name));
    }
    let used = assets(&list);
    if let Some(n) = used.iter().find(|n| form.file(n).is_none()) {
        return Err(Fail(400, format!("Invalid form data: form field 'stages' names the file '{n}', which was not uploaded")));
    }
    let mut files = made;
    files.extend(form.files.iter().filter(|f| used.contains(&f.name)).cloned());
    Ok(deliver(ops::run(&list, &files).map_err(failed)?, name))
}

/// What the routes that read answer: an entry for each file.
fn tell(what: &str, form: &Form) -> Answer {
    let word = form.text("password").unwrap_or("");
    let mut out = Json::Obj(Vec::new());
    for f in &form.files {
        let bad = |e: String| Fail(400, format!("Stage '{what}' failed on '{}': {e}", f.name));
        let d = Document::from_shared(f.data.clone()).map_err(|e| bad(format!("not a valid PDF document: {e}")))?;
        if d.needs_password() && !d.authenticate("") && !d.authenticate(word) {
            return Err(bad("the PDF is encrypted, and the 'password' is missing or wrong".into()));
        }
        if d.page_count() == 0 {
            return Err(bad("not a valid PDF document: it has no pages".into()));
        }
        let v = match what {
            "info" => ops::read::info(&d),
            "metadata" => ops::read::metadata(&d),
            "bookmarks" => ops::read::bookmarks(&d),
            "attachments" => ops::read::attachments(&d),
            "pages" => ops::tools::pages(&d),
            "signatures" => ops::tools::signatures(&d),
            _ => {
                let only = form.text("pages").map(|p| ops::select::pages(p, d.page_count())).transpose().map_err(|e| Fail(400, invalid("pages", form.text("pages").unwrap_or(""), &e)))?;
                ops::read::form(&d, only.as_deref())
            }
        };
        out.set(&f.name, v);
    }
    Ok(Response::new(200, "application/json; charset=UTF-8", out.to_string()))
}

/// A name that files can have on every system.
fn safe(name: &str) -> String {
    let s: String = name.chars().map(|c| if c < ' ' || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit());
    if device { format!("_{s}") } else { s }
}

fn media_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "txt" => "text/plain; charset=UTF-8",
        "md" => "text/markdown; charset=UTF-8",
        "xml" => "text/xml",
        _ => "application/octet-stream",
    }
}

/// One file as it is, several in a ZIP file.
pub fn deliver(files: Vec<File>, name: Option<String>) -> Response {
    let own = |f: &File| safe(f.name.rsplit('/').next().unwrap_or("file"));
    let (kind, file, body) = if let [f] = &files[..] {
        let n = own(f);
        let end = n.rfind('.').map_or("", |i| &n[i..]).to_string();
        (media_type(&n), name.map_or(n, |o| safe(&o) + &end), f.data.to_vec())
    } else {
        let mut zip = mucraft::formats::zip::ZipWriter::new();
        let mut had: Vec<String> = Vec::new();
        for f in &files {
            let n = own(f);
            let (stem, end) = n.rfind('.').filter(|i| *i > 0).map_or((n.as_str(), ""), |i| n.split_at(i));
            let free = |n: &str, had: &[String]| !had.contains(&n.to_lowercase());
            let n = if free(&n, &had) { n.clone() } else { (2..).map(|i| format!("{stem} ({i}){end}")).find(|n| free(n, &had)).unwrap_or_default() };
            had.push(n.to_lowercase());
            // What is compressed already is only stored.
            zip.add(&n, &f.data, !n.ends_with(".pdf") && !n.ends_with(".png") && !n.ends_with(".jpg"));
        }
        ("application/zip", format!("{}.zip", name.map_or_else(super::uuid, |o| safe(&o))), zip.finish())
    };
    let plain: String = file.chars().map(|c| if c.is_ascii() && !matches!(c, '"' | '\\') { c } else { '_' }).collect();
    let mut place = format!("attachment; filename=\"{plain}\"");
    if plain != file {
        let coded: String = file.bytes().map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        place += &format!("; filename*=UTF-8''{coded}");
    }
    Response::new(200, kind, body).with("Content-Disposition", place)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivered() {
        let head = |r: &Response, n: &str| r.headers.iter().find(|h| h.0 == n).map(|h| h.1.clone()).unwrap_or_default();
        let one = |n: &str, o: Option<&str>| deliver(vec![File::new(n, *b"x")], o.map(|o| o.to_string()));
        let r = one("a/report.docx.pdf", None);
        assert_eq!((head(&r, "Content-Type"), head(&r, "Content-Disposition"), &r.body[..]), ("application/pdf".into(), "attachment; filename=\"report.docx.pdf\"".into(), &b"x"[..]));
        assert_eq!(head(&one("a.png", Some("in:voice.png")), "Content-Disposition"), "attachment; filename=\"in_voice.png.png\"");
        assert_eq!(head(&one("a.pdf", Some("facture-été")), "Content-Disposition"), "attachment; filename=\"facture-_t_.pdf\"; filename*=UTF-8''facture-%C3%A9t%C3%A9.pdf");
        assert_eq!(head(&one("con.pdf", None), "Content-Disposition"), "attachment; filename=\"_con.pdf\"");
        let r = deliver(vec![File::new("a.pdf", *b"1"), File::new("A.pdf", *b"2"), File::new("b.txt", *b"3")], Some("all".into()));
        assert!(head(&r, "Content-Disposition").contains("all.zip"));
        let z = mucraft::formats::zip::Zip::open(r.body.into()).unwrap();
        assert_eq!(z.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["a.pdf", "A (2).pdf", "b.txt"]);
    }
}
