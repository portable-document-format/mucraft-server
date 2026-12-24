//! Web pages as PDF files and as images: what Gotenberg has a browser for.

use super::form::{field, invalid, time, Field, Form, Kind};
use super::load::{address, Files};
use super::{Fail, Server};
use mucraft::codec::{jpeg, webp};
use mucraft::formats::web::script::Rules;
use mucraft::formats::web::{open_live, sheet, WebDocument};
use mucraft::formats::{html, markdown, AnyDocument, Flow, PagedDocument};
use mucraft::ops::{paper, select};
use mucraft::output::raster::{encode, Colors, Format};
use mucraft::raster::pixmap::Pixmap;
use mucraft::render::RenderOptions;
use mucraft::util::json::Json;
use mucraft::util::net::Url;
use std::sync::Arc;
use std::time::Instant;

/// Where a page comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum From {
    Html,
    Markdown,
    Url,
}

/// The field of the routes for addresses.
pub const URL: &[Field] = &[field("url", Kind::Text, "the page, https://example.com")];

/// What both print and pictures take.
pub const PAGE: &[Field] = &[
    field("waitDelay", Kind::Time, "waits so long before the page is drawn"),
    field("waitForSelector", Kind::Text, "an element that has to be there"),
    field("waitForExpression", Kind::Text, "a JavaScript expression that has to be true"),
    field("waitForWindowStatus", Kind::Text, "what window.status has to be"),
    field("skipNetworkIdleEvent", Kind::Flag, "does not wait for the network"),
    field("skipNetworkAlmostIdleEvent", Kind::Flag, "does not wait for the network"),
    field("failOnHttpStatusCodes", Kind::List, "statuses of the page that answer 409 ([499, 599]: all from 400 on)"),
    field("failOnResourceHttpStatusCodes", Kind::List, "statuses of what it loads that answer 409"),
    field("ignoreResourceHttpStatusDomains", Kind::List, "domains that these do not count for"),
    field("failOnResourceLoadingFailed", Kind::Flag, "answers 409 when a file that the page names is missing"),
    field("ignoreResourceLoadingFailedDomains", Kind::List, "domains that this does not count for"),
    field("failOnConsoleExceptions", Kind::Flag, "answers 409 when a script fails"),
    field("failOnConsoleMessageTypes", Kind::List, "messages that answer 409"),
    field("cookies", Kind::List, "cookies for what is loaded: [{\"name\": …, \"value\": …, \"domain\": …}]"),
    field("extraHttpHeaders", Kind::Object, "headers for what is loaded; ;scope=REGEX at the end of a value says for which addresses"),
    field("userAgent", Kind::Text, "the name that it is loaded under"),
    field("emulatedMediaType", Kind::Text, "screen or print"),
    field("emulatedMediaFeatures", Kind::Object, "{\"prefers-color-scheme\": \"dark\"}"),
    field("omitBackground", Kind::Flag, "without the white behind the page"),
];

pub const PRINT: &[Field] = &[
    field("paperSize", Kind::Text, "A0 to A5, B4, B5, Letter (as without it), Legal or Tabloid"),
    field("paperWidth", Kind::Length, "8.5in"),
    field("paperHeight", Kind::Length, "11in"),
    field("marginTop", Kind::Length, "0.39in"),
    field("marginBottom", Kind::Length, "0.39in"),
    field("marginLeft", Kind::Length, "0.39in"),
    field("marginRight", Kind::Length, "0.39in"),
    field("landscape", Kind::Flag, "the paper sideways"),
    field("preferCssPageSize", Kind::Flag, "the size that @page rules say"),
    field("scale", Kind::Number, "0.1 to 2"),
    field("printBackground", Kind::Flag, "the background of the page itself"),
    field("singlePage", Kind::Flag, "all on one page"),
    field("nativePages", Kind::Text, "1-5, 8, 11-13"),
    field("nativeBookmarks", Kind::Flag, "bookmarks from headings"),
    field("nativeTaggedPdf", Kind::Flag, "not available here: the file has no tags"),
];

pub const PICTURE: &[Field] = &[
    field("format", Kind::Text, "png, jpeg or webp"),
    field("quality", Kind::Integer, "of JPEG, 1 to 100"),
    field("width", Kind::Integer, "pixels (800)"),
    field("height", Kind::Integer, "pixels (600)"),
    field("clip", Kind::Flag, "only as high as that"),
    field("selector", Kind::Text, "only this element"),
    field("deviceScaleFactor", Kind::Number, "pixels of the image to one of the page"),
    field("optimizeForSpeed", Kind::Flag, "faster, for a larger file"),
];

/// A page, or where it is.
enum Page {
    Text(Vec<u8>),
    At(Url),
}

/// The page of the form, in which Markdown has been put where it is asked
/// for.
fn source(form: &Form, from: From) -> Result<Page, Fail> {
    if from == From::Url {
        let u = form.text("url").ok_or_else(|| Fail(400, "Invalid form data: form field 'url' is required".into()))?;
        let at = address(u, "https://example.com").map_err(|e| Fail(400, format!("Invalid form data: form field 'url' is invalid (got '{u}', {e})")))?;
        return Ok(Page::At(at));
    }
    let index = form.file("index.html").ok_or_else(|| Fail(400, "Invalid form data: form file 'index.html' is required".into()))?;
    if from == From::Html {
        return Ok(Page::Text(index.data.to_vec()));
    }
    let text = html::decode(&index.data);
    let mut out = String::with_capacity(text.len());
    let mut rest = &text[..];
    while let Some(i) = rest.find("{{") {
        let (before, after) = rest.split_at(i);
        out.push_str(before);
        let Some(end) = after.find("}}") else {
            rest = after;
            break;
        };
        let call = after[2..end].trim().trim_matches('-').trim();
        let name = call.strip_prefix("toHTML").map(|n| n.trim().trim_matches(['"', '`', '\'']));
        let Some(name) = name else { return Err(Fail(400, format!("Invalid form data: 'index.html' has '{{{{ {call} }}}}', want '{{{{ toHTML \"file.md\" }}}}'"))) };
        let f = form.file(name).ok_or_else(|| Fail(400, format!("Invalid form data: 'index.html' names the Markdown file '{name}', which was not uploaded")))?;
        out.push_str(&harmless(&markdown::fragment(&mucraft::formats::office::plain::decode(&f.data))));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    // The text is UTF-8 now, whatever it says.
    Ok(Page::Text([b"\xEF\xBB\xBF", out.as_bytes()].concat()))
}

/// HTML without scripts.
fn harmless(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    let find = |s: &str, what: &str| s.as_bytes().windows(what.len()).position(|w| w.eq_ignore_ascii_case(what.as_bytes()));
    while let Some(i) = find(rest, "<script") {
        out.push_str(&rest[..i]);
        rest = find(&rest[i..], "</script").map_or("", |e| &rest[i + e..]);
        rest = rest.find('>').map_or("", |e| &rest[e + 1..]);
    }
    out.push_str(rest);
    out
}

/// What scripts can say, as far as it can fail a request.
const CONSOLE: &[&str] = &["log", "debug", "info", "warning", "error", "assert"];

/// How a page is laid out, as far as print and pictures share it.
fn common(form: &Form, limit: f64) -> Result<Flow, Fail> {
    let mut flow = Flow::default();
    if let Some(t) = form.text("waitDelay").filter(|v| time(v).is_some_and(|t| t >= limit)) {
        return Err(Fail(400, format!("Invalid form data: form field 'waitDelay' is invalid (got '{t}', must be shorter than the API timeout of {limit}s: raise --api-timeout (API_TIMEOUT) or lower the delay)")));
    }
    let kinds = form.json("failOnConsoleMessageTypes").and_then(|l| Some(l.as_arr()?.iter().all(|k| k.as_str().is_some_and(|k| CONSOLE.contains(&k)))));
    if let (Some(v), Some(false) | None) = (form.text("failOnConsoleMessageTypes"), kinds) {
        return Err(Fail(400, invalid("failOnConsoleMessageTypes", v, &format!("a JSON list of {}", CONSOLE.join(", ")))));
    }
    match form.text("emulatedMediaType") {
        None => {}
        Some("print") => flow.paper_scripts = true,
        Some("screen") => flow.screen = true,
        Some(v) => return Err(Fail(400, invalid("emulatedMediaType", v, "screen or print"))),
    }
    if let Some(Json::Obj(f)) = form.json("emulatedMediaFeatures") {
        flow.features = f.into_iter().map(|(k, v)| (k.to_lowercase(), v.as_str().map_or_else(|| v.to_string(), |s| s.to_string()))).collect();
    }
    flow.url = "file:///index.html".into();
    Ok(flow)
}

/// Lays the page out, with what it names, after its scripts have run in a
/// window of this size.
fn open(s: &Server, form: &Form, page: Page, flow: &Flow, window: (f32, f32), until: Instant) -> Result<WebDocument, Fail> {
    let files = Files::new(s, form, until)?;
    let (page, path, usual, flow) = match page {
        Page::Text(p) => (p, "index.html".to_string(), "index.html".to_string(), flow.clone()),
        Page::At(u) => {
            let (p, at) = files.page(&u)?;
            (p, at.to_string(), at.to_string(), Flow { url: at.to_string(), ..flow.clone() })
        }
    };
    let load = |name: &str| files.get(name);
    let text = |n: &str| form.text(n).map(|t| t.to_string());
    let rules = Rules {
        view: window,
        // Laying the page out takes some time after that, too.
        until: until - until.saturating_duration_since(Instant::now()) / 10,
        rest: form.text("waitDelay").and_then(time).unwrap_or(0.0),
        idle: !form.flag("skipNetworkIdleEvent", true) || !form.flag("skipNetworkAlmostIdleEvent", true),
        selector: text("waitForSelector"),
        expression: text("waitForExpression"),
        status: text("waitForWindowStatus"),
    };
    let (mut d, seen) = open_live(&page, &path, &load, &|a| files.ask(a), &flow, &rules, &|html| files.ahead(html, &path));
    files.check(s)?;
    let limit = "within the time limit. Increase it with --api-timeout (API_TIMEOUT), or check";
    if let Some(w) = &seen.wrong {
        let n = if rules.expression.is_some() && seen.missing != Some("selector") { "waitForExpression" } else { "waitForSelector" };
        return Err(Fail(400, format!("Invalid form data: form field '{n}' is invalid (got '{}': {})", form.text(n).unwrap_or(""), w.lines().next().unwrap_or(""))));
    }
    match seen.missing {
        Some("selector") => return Err(Fail(503, format!("The selector '{}' (waitForSelector) did not become visible {limit} the selector.", form.text("waitForSelector").unwrap_or("")))),
        Some("expression") => return Err(Fail(503, format!("The expression '{}' (waitForExpression) did not become true {limit} the expression.", form.text("waitForExpression").unwrap_or("")))),
        Some(_) => return Err(Fail(503, format!("window.status did not become '{}' (waitForWindowStatus) {limit} the page.", form.text("waitForWindowStatus").unwrap_or("")))),
        None => {}
    }
    if form.flag("failOnConsoleExceptions", false) && !seen.failures.is_empty() {
        return Err(Fail(409, format!("The scripts of the page failed: {}", seen.failures.join("; "))));
    }
    let kinds = form.json("failOnConsoleMessageTypes");
    let counts = |k: &str| kinds.as_ref().and_then(|l| l.as_arr()).is_some_and(|l| l.iter().any(|v| v.as_str() == Some(k)));
    let told: Vec<String> = seen.console.iter().filter(|m| counts(&m.0)).map(|m| format!("{}: {}", m.0, m.1)).collect();
    if !told.is_empty() {
        return Err(Fail(409, format!("The page wrote to the console: {}", told.join("; "))));
    }
    if !seen.failures.is_empty() {
        s.log("warn", "scripts of the page failed", &[("failures", seen.failures.join("; ").into())]);
    }
    if d.info.title.is_empty() {
        d.info.title = usual;
    }
    Ok(d)
}

/// Numbers of pages as `1-5, 8, 11-13`, from 0.
pub fn some_pages(form: &Form, count: usize) -> Result<Vec<usize>, Fail> {
    match form.text("nativePages") {
        None => Ok((0..count).collect()),
        Some(v) => {
            // A range may go on past the end.
            let v = v.replace(' ', "");
            let ends = |p: &str| match p.split_once('-').map(|(a, b)| (a.parse::<usize>(), b.parse::<usize>())) {
                Some((Ok(a), Ok(b))) if (1..=count).contains(&a) && b > count => format!("{a}-{count}"),
                _ => p.to_string(),
            };
            let known = v.split(',').map(ends).collect::<Vec<_>>().join(",");
            let mut p = select::pages(&known, count).map_err(|e| Fail(400, format!("Invalid form data: form field 'nativePages' is invalid (got '{v}'): {e}")))?;
            p.sort_unstable();
            p.dedup();
            Ok(p)
        }
    }
}

/// The page as a PDF file.
pub fn print(s: &Arc<Server>, form: &Form, from: From, until: Instant) -> Result<Vec<u8>, Fail> {
    let page = source(form, from)?;
    let mut flow = common(form, s.config.seconds("api-timeout"))?;
    let mut size = paper(form.text("paperSize").unwrap_or("Letter")).map_err(|_| Fail(400, invalid("paperSize", form.text("paperSize").unwrap_or(""), "A0, A1, A2, A3, A4, A5, B4, B5, Letter, Legal or Tabloid")))?;
    size = (form.length("paperWidth").unwrap_or(size.0), form.length("paperHeight").unwrap_or(size.1));
    if form.flag("landscape", false) {
        size = (size.1, size.0);
    }
    if size.0 < 3.0 || size.1 < 3.0 || size.0 > 14_400.0 || size.1 > 14_400.0 {
        return Err(Fail(400, "Invalid form data: a page has from 3 to 14400 points each way".into()));
    }
    // Chromium takes whole points for the paper.
    size = (sheet(size.0.ceil()), sheet(size.1.ceil()));
    flow.size = Some(size);
    flow.margin = ["marginTop", "marginRight", "marginBottom", "marginLeft"].map(|n| Some(form.length(n).unwrap_or(0.39 * 72.0)));
    if flow.margin[1].unwrap_or(0.0) + flow.margin[3].unwrap_or(0.0) >= size.0 || flow.margin[0].unwrap_or(0.0) + flow.margin[2].unwrap_or(0.0) >= size.1 {
        return Err(Fail(400, "Invalid form data: the margins leave no room on the paper".into()));
    }
    (flow.prefer_css, flow.chromium) = (form.flag("preferCssPageSize", false), true);
    if let Some(k) = form.number("scale") {
        if !(0.1..=2.0).contains(&k) {
            return Err(Fail(400, invalid("scale", form.text("scale").unwrap_or(""), "a number from 0.1 to 2")));
        }
        flow.scale = Some(k as f32);
    }
    flow.no_canvas = !form.flag("printBackground", false);
    flow.no_outline = !form.flag("nativeBookmarks", false);
    flow.one_page = form.flag("singlePage", false).then_some(0.0);
    let part = |n: &str| form.file(n).map(|f| html::decode(&f.data)).unwrap_or_default();
    (flow.header, flow.footer) = (part("header.html"), part("footer.html"));
    if form.flag("nativeTaggedPdf", false) {
        s.log("warn", "nativeTaggedPdf is not available: the file has no tags", &[]);
    }
    let doc = open(s, form, page, &flow, (800.0, 600.0), until)?;
    let pages = some_pages(form, doc.page_count())?;
    let mut out = Vec::new();
    mucraft::output::write_pdf(&AnyDocument::Other(Box::new(doc)), &pages, &mut out).map_err(|e| Fail(500, e.to_string()))?;
    Ok(out)
}

/// The page as an image, and what its name ends with.
pub fn picture(s: &Arc<Server>, form: &Form, from: From, until: Instant) -> Result<(Vec<u8>, &'static str), Fail> {
    let page = source(form, from)?;
    let mut flow = common(form, s.config.seconds("api-timeout"))?;
    // Pictures are of screens, unless paper is asked for.
    flow.screen = form.text("emulatedMediaType") != Some("print");
    let quality = form.number("quality").unwrap_or(100.0);
    if !(1.0..=100.0).contains(&quality) {
        return Err(Fail(400, invalid("quality", form.text("quality").unwrap_or(""), "an integer from 1 to 100")));
    }
    let (format, end) = match form.text("format").unwrap_or("png") {
        "png" => (Format::Png, "png"),
        "jpeg" | "jpg" => (Format::Jpeg(jpeg::encode::EncodeOptions { quality: quality as u8, ..Default::default() }), "jpeg"),
        "webp" => (Format::Webp(webp::EncodeOptions { quality: 90, lossless: false }), "webp"),
        f => return Err(Fail(400, invalid("format", f, "png, jpeg or webp"))),
    };
    let side = |n: &str, usual: f64| match form.number(n) {
        Some(v) if !(1.0..=16_000.0).contains(&v) => Err(Fail(400, invalid(n, form.text(n).unwrap_or(""), "an integer from 1 to 16000"))),
        v => Ok(v.unwrap_or(usual) as f32),
    };
    let (w, h) = (side("width", 800.0)?, side("height", 600.0)?);
    let scale = form.number("deviceScaleFactor").unwrap_or(1.0) as f32;
    if !(0.1..=10.0).contains(&scale) {
        return Err(Fail(400, invalid("deviceScaleFactor", form.text("deviceScaleFactor").unwrap_or(""), "a number from 0.1 to 10")));
    }
    let selector = form.text("selector");
    flow.size = Some((w * 0.75, h * 0.75));
    flow.margin = [Some(0.0); 4];
    flow.no_page_rules = true;
    // As high as the page, unless only the window is wanted.
    let whole = !form.flag("clip", false) || selector.is_some();
    flow.one_page = whole.then_some(h * 0.75);
    flow.pick = selector.unwrap_or("").to_string();
    let doc = open(s, form, page, &flow, (w, h), until)?;
    let spot = match selector {
        None => None,
        Some(v) => Some(doc.picked().ok_or_else(|| Fail(400, format!("Invalid form data: form field 'selector' is invalid: nothing that is visible matches '{v}'")))?.1),
    };
    let zoom = scale / 0.75;
    let (pw, ph) = doc.page_size(0);
    if pw as f64 * ph as f64 * (zoom as f64).powi(2) > 4e8 {
        return Err(Fail(400, "The image would be too large".into()));
    }
    let doc = AnyDocument::Other(Box::new(doc));
    let mut pix = doc.render(0, &RenderOptions { zoom, alpha: form.flag("omitBackground", false), ..Default::default() }).map_err(|e| Fail(500, e.to_string()))?;
    if let Some(r) = spot {
        pix = cut(&pix, [r.x0 * zoom, r.y0 * zoom, r.x1 * zoom, r.y1 * zoom]);
    }
    let level = if form.flag("optimizeForSpeed", false) { 1 } else { 6 };
    Ok((encode(&pix, format, Colors::Rgb, level).map_err(|e| Fail(500, e.to_string()))?, end))
}

/// A part of an image.
fn cut(p: &Pixmap, r: [f32; 4]) -> Pixmap {
    let x0 = (r[0].floor() as i32).clamp(0, p.w - 1);
    let y0 = (r[1].floor() as i32).clamp(0, p.h - 1);
    let (x1, y1) = ((r[2].ceil() as i32).clamp(x0 + 1, p.w), (r[3].ceil() as i32).clamp(y0 + 1, p.h));
    let mut q = Pixmap::new(mucraft::geom::IRect { x0: 0, y0: 0, x1: x1 - x0, y1: y1 - y0 }, p.n, p.alpha);
    let row = p.w as usize * p.n;
    let wide = (x1 - x0) as usize * p.n;
    for (y, o) in q.data.chunks_exact_mut(wide).enumerate() {
        o.copy_from_slice(&p.data[(y0 as usize + y) * row + x0 as usize * p.n..][..wide]);
    }
    q
}
