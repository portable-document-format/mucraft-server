//! Office documents as PDF files: what Gotenberg has an office program for.

use super::form::{field, invalid, Field, Form, Kind};
use super::{Fail, Server};
use mucraft::formats::office::locale;
use mucraft::formats::{AnyDocument, FieldKind, Flow, PagedDocument};
use mucraft::ops::{self, paper, File, Stage};
use mucraft::util::json::Json;
use mucraft::pdf::document::Document;
use mucraft::pdf::edit::Edit;
use mucraft::pdf::lossy::{self, Loss, Usage};
use mucraft::pdf::object::{Dict, Object};
use std::sync::Arc;

pub const FIELDS: &[Field] = &[
    field("password", Kind::Text, "opens protected documents"),
    field("locale", Kind::Text, "en-US: how dates and numbers look"),
    field("paperSize", Kind::Text, "A0 to A5, B4, B5, Letter, Legal or Tabloid, for all pages"),
    field("paperWidth", Kind::Length, "210mm, 21cm, 8.5in"),
    field("paperHeight", Kind::Length, "the same"),
    field("landscape", Kind::Flag, "the paper sideways"),
    field("nativePages", Kind::Text, "1-4, 6"),
    field("singlePage", Kind::Flag, "each sheet of a spreadsheet on one page"),
    field("skipEmptyPages", Kind::Flag, "without the empty pages that a text puts in by itself"),
    field("updateIndexes", Kind::Flag, "tables of contents are made anew (true)"),
    field("showTrackedChanges", Kind::Flag, "with changes marked"),
    field("failOnMissingFonts", Kind::Flag, "answers 409 when a font is missing"),
    field("exportFormFields", Kind::Flag, "fields that can be filled (true)"),
    field("allowDuplicateFieldNames", Kind::Flag, "fields may have the same name"),
    field("nativeBookmarks", Kind::Flag, "bookmarks from headings (true)"),
    field("exportBookmarksToPdfDestination", Kind::Flag, "the document's own bookmarks as places"),
    field("exportPlaceholders", Kind::Flag, "placeholders with their marks"),
    field("exportNotes", Kind::Flag, "comments as annotations"),
    field("exportNotesInMargin", Kind::Flag, "comments in the margin"),
    field("exportNotesPages", Kind::Flag, "with the notes of slides"),
    field("exportOnlyNotesPages", Kind::Flag, "the notes only"),
    field("exportHiddenSlides", Kind::Flag, "with hidden slides"),
    field("useTransitionEffects", Kind::Flag, "with the transitions of slides (true)"),
    field("convertOooTargetToPdfTarget", Kind::Flag, "links to .odt lead to .pdf"),
    field("exportLinksRelativeFsys", Kind::Flag, "links to files as seen from the document"),
    field("addOriginalDocumentAsStream", Kind::Flag, "with the document attached"),
    field("nativeQuality", Kind::Integer, "of JPEG images, 1 to 100 (90)"),
    field("nativeLosslessImageCompression", Kind::Flag, "images without loss"),
    field("nativeReduceImageResolution", Kind::Flag, "images with fewer pixels"),
    field("nativeMaxImageResolution", Kind::Integer, "to so many to an inch: 75, 150, 300, 600 or 1200 (300)"),
    field("downscaleImagesTo", Kind::Integer, "not needed here"),
    field("pagesPerExport", Kind::Integer, "not needed here"),
    field("nativeWatermarkText", Kind::Text, "on every page"),
    field("nativeWatermarkColor", Kind::Text, "#7ffe7f"),
    field("nativeWatermarkFontSize", Kind::Integer, "points"),
    field("nativeWatermarkRotation", Kind::Number, "degrees counter-clockwise"),
    field("nativeWatermarkFont", Kind::Text, "Helvetica"),
    field("nativeTiledWatermarkText", Kind::Text, "again and again on every page"),
    field("nativePdfa", Kind::Text, "not available here"),
    field("nativePdfua", Kind::Text, "not available here"),
    field("nativeTaggedPdf", Kind::Flag, "not available here: the file has no tags"),
    field("initialView", Kind::Text, "default, outline or thumbnails"),
    field("initialPage", Kind::Integer, "the page that is shown first"),
    field("magnification", Kind::Text, "default, fitWindow, fitWidth, fitVisible or zoom"),
    field("zoom", Kind::Integer, "percent"),
    field("pageLayout", Kind::Text, "default, singlePage, oneColumn or twoColumnRight"),
    field("openBookmarkLevels", Kind::Integer, "1 to 10, -1 for all"),
    field("resizeWindowToInitialPage", Kind::Flag, ""),
    field("centerWindow", Kind::Flag, ""),
    field("openInFullScreenMode", Kind::Flag, ""),
    field("displayPDFDocumentTitle", Kind::Flag, "(true)"),
    field("hideViewerMenubar", Kind::Flag, ""),
    field("hideViewerToolbar", Kind::Flag, ""),
    field("hideViewerWindowControls", Kind::Flag, ""),
];

/// What names of files that are converted end with: those that Gotenberg
/// takes, and books, Markdown and JSON-like text that it does not.
const ENDS: &str = "123 602 abw bib bmp cdr cgm cmx csv cwk dbf dif doc docm docx dot dotm dotx dxf emf eps fodg fodp fods fodt fopd gif htm html hwp hwpx jpeg jpg key ltx lwp mcw met mml mw numbers odd odg odm odp ods odt otg oth otp ots ott pages pbm pcd pct pcx pdb pdf pgm png pot potm potx ppm pps ppsm ppsx ppt pptm pptx psd psw pub pwp pxl ras rtf sda sdc sdd sdp sdw sgl slk smf stc std sti stw svg svm swf sxc sxd sxg sxi sxm sxw tga tif tiff txt uof uop uos uot vdx vor vsd vsdm vsdx wb2 wk1 wks wmf wpd wpg wps xbm xhtml xls xlsb xlsm xlsx xlt xltm xltx xlw xml xpm zabw epub mobi azw azw3 fb2 md markdown webp jp2 xps oxps ps wri log tsv";

/// The documents of a form as PDF files, but for those that stages use.
pub fn convert(s: &Arc<Server>, form: &Form, used: &[String]) -> Result<Vec<File>, Fail> {
    for n in ["nativePdfa", "nativePdfua"] {
        if form.text(n).is_some() {
            return Err(Fail(400, format!("Invalid form data: form field '{n}' is not available on this server")));
        }
    }
    if form.text("nativeWatermarkText").is_some() && form.text("nativeTiledWatermarkText").is_some() {
        return Err(Fail(400, "Invalid form data: set 'nativeWatermarkText' or 'nativeTiledWatermarkText', not both".into()));
    }
    let ends = |f: &File| f.name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let list: Vec<&File> = form.files.iter().filter(|f| !used.contains(&f.name) && ENDS.split(' ').any(|e| e == ends(f))).collect();
    if list.is_empty() {
        return Err(Fail(400, "Invalid form data: no form file found for extensions: .".to_string() + &ENDS.replace(' ', ", .")));
    }
    let flow = flow(form)?;
    let after = after(form)?;
    mucraft::codec::par_map(&list, |f| one(s, form, f, &flow, &after)).into_iter().collect()
}

fn flow(form: &Form) -> Result<Flow, Fail> {
    let named = form.text("paperSize").map(|p| paper(p).map_err(|_| Fail(400, invalid("paperSize", p, "A0, A1, A2, A3, A4, A5, B4, B5, Letter, Legal or Tabloid")))).transpose()?;
    let (w, h) = (form.length("paperWidth"), form.length("paperHeight"));
    let size = match (named, w, h) {
        (None, None, None) => None,
        (None, Some(w), Some(h)) => Some((w, h)),
        (Some(s), w, h) => Some((w.unwrap_or(s.0), h.unwrap_or(s.1))),
        _ => return Err(Fail(400, "Invalid form data: set both 'paperWidth' and 'paperHeight', or 'paperSize'".into())),
    };
    let wide = form.flag("landscape", false);
    let locale = form.text("locale").unwrap_or("");
    if !locale.is_empty() && !locale::is_tag(locale) {
        return Err(Fail(400, invalid("locale", locale, "a tag such as en-AU or de-DE")));
    }
    Ok(Flow {
        size: size.map(|(w, h)| if wide { (w.max(h), w.min(h)) } else { (w, h) }),
        sheet: size,
        motion: form.flag("useTransitionEffects", true),
        landscape: wide,
        no_outline: !form.flag("nativeBookmarks", true),
        password: form.text("password").unwrap_or("").to_string(),
        whole_sheets: form.flag("singlePage", false),
        tracked: form.flag("showTrackedChanges", false),
        hidden_slides: form.flag("exportHiddenSlides", false),
        notes: form.flag("exportNotesPages", false),
        only_notes: form.flag("exportNotesPages", false) && form.flag("exportOnlyNotesPages", false),
        comments: form.flag("exportNotes", false),
        margin_comments: form.flag("exportNotesInMargin", false),
        fields: form.flag("exportFormFields", true),
        places: form.flag("exportBookmarksToPdfDestination", false),
        indexes: form.flag("updateIndexes", true),
        no_blank: form.flag("skipEmptyPages", false),
        locale: locale.into(),
        ..Flow::default()
    })
}

/// The watermark as a stage.
fn after(form: &Form) -> Result<Vec<Stage>, Fail> {
    let (text, tile) = match (form.text("nativeWatermarkText"), form.text("nativeTiledWatermarkText")) {
        (Some(t), _) => (t, false),
        (_, Some(t)) => (t, true),
        _ => return Ok(Vec::new()),
    };
    // Without a size, about as long as the page is wide.
    let size = form.number("nativeWatermarkFontSize").filter(|_| !tile).unwrap_or(if tile { 40.0 } else { (900.0 / text.chars().count().max(1) as f64).clamp(12.0, 150.0) });
    let mut s = Stage::new("stamp-text")
        .with("text", text)
        .with("position", "center")
        .with("opacity", mucraft::util::json::Json::Num(0.5))
        .with("fontSize", mucraft::util::json::Json::Num(size))
        .with("color", form.text("nativeWatermarkColor").filter(|_| !tile).unwrap_or("#7ffe7f"))
        .with("font", form.text("nativeWatermarkFont").filter(|_| !tile).unwrap_or("Helvetica"))
        .with("rotation", mucraft::util::json::Json::Num(form.number("nativeWatermarkRotation").filter(|_| !tile).unwrap_or(45.0)));
    if tile {
        s = s.with("tile", true).with("gap", 60);
    }
    ops::check(std::slice::from_ref(&s)).map_err(|e| Fail(400, format!("Invalid form data: {e}")))?;
    Ok(vec![s])
}

fn one(s: &Arc<Server>, form: &Form, f: &File, flow: &Flow, after: &[Stage]) -> Result<File, Fail> {
    let bad = |e: String| Fail(400, format!("Unable to convert '{}': {e}", f.name));
    let ext = f.name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let doc = AnyDocument::from_shared_in(f.data.clone(), &ext, None, flow).map_err(|e| bad(e.to_string()))?;
    if let AnyDocument::Pdf(d) = &doc {
        if d.needs_password() && !d.authenticate("") && !d.authenticate(&flow.password) {
            return Err(bad(if flow.password.is_empty() { "it is protected: a 'password' is needed".into() } else { "the 'password' is wrong".into() }));
        }
    }
    let lost = doc.missing_fonts();
    if !lost.is_empty() {
        let list = lost.join(", ");
        if form.flag("failOnMissingFonts", false) {
            return Err(Fail(409, format!("The document '{}' uses fonts that the server lacks: {list}", f.name)));
        }
        s.log("warn", "fonts are missing", &[("file", f.name.as_str().into()), ("fonts", list.into())]);
    }
    let pages = super::web::some_pages(form, doc.page_count())?;
    let mut out = Vec::new();
    mucraft::output::write_pdf(&doc, &pages, &mut out).map_err(|e| bad(e.to_string()))?;
    if let AnyDocument::Other(d) = &doc {
        out = fields(d.as_ref(), &pages, form.flag("allowDuplicateFieldNames", false), out).map_err(bad)?;
    }
    let name = format!("{}.pdf", f.name);
    out = dressed(form, f, out).map_err(bad)?;
    let mut made = File::new(name, out);
    if !after.is_empty() {
        made = ops::run(after, &[made]).map_err(bad)?.remove(0);
    }
    Ok(made)
}

/// Puts the form fields that the document has into the file.
fn fields(doc: &dyn PagedDocument, pages: &[usize], same: bool, data: Vec<u8>) -> Result<Vec<u8>, String> {
    let mut list = Vec::new();
    // Names by which fields go into the file, and those that they have.
    let mut names: Vec<(String, String)> = Vec::new();
    for (i, &p) in pages.iter().enumerate() {
        let h = doc.page_size(p).1;
        for f in doc.fields(p) {
            let own = Some(f.name.trim().replace('.', "_")).filter(|n| !n.is_empty()).unwrap_or_else(|| format!("Field {}", names.len() + 1));
            let name = (1..).map(|n| if n == 1 { own.clone() } else { format!("{own} {n}") }).find(|n| names.iter().all(|k| k.0 != *n)).unwrap_or_default();
            names.push((name.clone(), own));
            let mut o = Json::Obj(Vec::new());
            let kind = match f.kind {
                FieldKind::Text { .. } => "text",
                FieldKind::Check => "checkbox",
                FieldKind::Choice { .. } if f.options.is_empty() => "text",
                FieldKind::Choice { .. } => "combo",
            };
            o.set("name", Json::Str(name));
            o.set("type", kind.into());
            o.set("page", Json::Num((i + 1) as f64));
            for (k, v) in [("x", f.rect.x0), ("y", h - f.rect.y1), ("width", f.rect.width()), ("height", f.rect.height()), ("fontSize", f.size)] {
                o.set(k, Json::Num((v as f64 * 100.0).round() / 100.0));
            }
            if !f.value.is_empty() {
                o.set("value", Json::Str(f.value));
            }
            if kind == "combo" {
                o.set("options", Json::Arr(f.options.into_iter().map(Json::Str).collect()));
                o.set("editable", Json::Bool(f.kind == FieldKind::Choice { edit: true }));
            }
            if !f.hint.is_empty() {
                o.set("tooltip", Json::Str(f.hint));
            }
            if let Some(m) = f.most.filter(|_| kind == "text") {
                o.set("maxLength", Json::Num(m as f64));
            }
            o.set("multiline", Json::Bool(f.kind == FieldKind::Text { lines: true }));
            o.set("border", Json::Bool(kind == "checkbox"));
            list.push(o);
        }
    }
    if list.is_empty() {
        return Ok(data);
    }
    let made = ops::run(&[Stage::new("add-field").with("fields", Json::Arr(list))], &[File::new("made.pdf", data)])?.remove(0).data;
    if !same || names.iter().all(|n| n.0 == n.1) {
        return Ok(made.to_vec());
    }
    // Fields of one name are one field that is in several places.
    let doc = Document::from_shared(made).map_err(|e| e.to_string())?;
    let mut e = Edit::new(&doc);
    let mut catalog = e.catalog();
    let (at, mut form) = e.sub(&catalog, b"AcroForm");
    let all: Vec<_> = e.resolve(form.get(b"Fields").unwrap_or(&Object::Null)).as_array().into_iter().flatten().filter_map(|o| o.as_ref()).collect();
    let mut roots: Vec<(String, Object, Vec<Object>)> = Vec::new();
    for ((_, own), r) in names.iter().zip(all) {
        let mut d = e.dict(r);
        let i = match roots.iter().position(|k| k.0 == *own) {
            Some(i) => i,
            None => {
                let mut top = Dict::new();
                for k in [&b"FT"[..], b"Ff", b"V", b"DV", b"DA", b"Opt", b"MaxLen", b"T"] {
                    if let Some(v) = d.get(k) {
                        top.set(k, v.clone());
                    }
                }
                roots.push((own.clone(), Object::Ref(e.add(Object::from(top))), Vec::new()));
                roots.len() - 1
            }
        };
        for k in [&b"FT"[..], b"Ff", b"V", b"DV", b"T"] {
            d.remove(k);
        }
        d.set(b"Parent", roots[i].1.clone());
        roots[i].2.push(Object::Ref(r));
        e.set(r, Object::from(d));
    }
    for (_, r, kids) in &roots {
        if let Some(r) = r.as_ref() {
            let mut d = e.dict(r);
            d.set(b"Kids", Object::from(kids.clone()));
            e.set(r, Object::from(d));
        }
    }
    form.set(b"Fields", Object::from(roots.into_iter().map(|r| r.1).collect::<Vec<_>>()));
    e.put(&mut catalog, b"AcroForm", at, form);
    let root = e.root();
    e.set(root, Object::from(catalog));
    e.rewrite(Default::default()).map(|v| v.into_vec()).map_err(|e| e.to_string())
}

/// Images, the original, and how a viewer shows the file.
fn dressed(form: &Form, f: &File, data: Vec<u8>) -> Result<Vec<u8>, String> {
    let lossless = form.flag("nativeLosslessImageCompression", false);
    let fewer = form.flag("nativeReduceImageResolution", false);
    let quality = form.number("nativeQuality");
    if quality.is_some_and(|q| !(1.0..=100.0).contains(&q)) {
        return Err("'nativeQuality' must be from 1 to 100".into());
    }
    let attach = form.flag("addOriginalDocumentAsStream", false);
    let doc = Document::from_bytes(data).map_err(|e| e.to_string())?;
    let mut e = Edit::new(&doc);
    if fewer || quality.is_some_and(|q| q < 90.0) && !lossless {
        let dpi = if fewer { form.number("nativeMaxImageResolution").unwrap_or(300.0) as f32 } else { f32::INFINITY };
        lossy::images(&mut e, &Usage::of(&doc), &Loss { dpi, quality: if lossless { 100 } else { quality.unwrap_or(90.0) as u8 } });
    }
    if form.flag("convertOooTargetToPdfTarget", false) {
        targets(&doc, &mut e);
    }
    viewer(form, &doc, &mut e)?;
    let out = e.rewrite(mucraft::pdf::writer::WriteOptions { object_streams: true, ..Default::default() }).map_err(|e| e.to_string())?.into_vec();
    if !attach {
        return Ok(out);
    }
    let own = File::new(f.name.clone(), f.data.clone());
    let stage = Stage::new("attach").with("file", f.name.as_str()).with("relationship", "Source");
    Ok(ops::run(&[stage], &[File::new("made.pdf", out), own])?.remove(0).data.to_vec())
}

/// Links to documents of OpenDocument lead to PDF files of the same name.
fn targets(doc: &Document, e: &mut Edit) {
    for p in 0..doc.page_count() {
        let Ok(page) = doc.page_node(p) else { continue };
        let list = e.resolve(page.dict.get(b"Annots").unwrap_or(&Object::Null)).as_array().map(|a| a.to_vec()).unwrap_or_default();
        for r in list.iter().filter_map(|o| o.as_ref()) {
            let mut d = e.dict(r);
            let Some(mut a) = d.get(b"A").and_then(|a| e.resolve(a).as_dict().cloned()) else { continue };
            let Some(u) = a.get(b"URI").and_then(|u| u.as_string()).map(|u| String::from_utf8_lossy(u).into_owned()) else { continue };
            let (path, rest) = u.split_at(u.find(['#', '?']).unwrap_or(u.len()));
            let Some(stem) = [".odt", ".ods", ".odp", ".odg"].iter().find_map(|x| path.len().checked_sub(4).filter(|n| path.is_char_boundary(*n) && path[*n..].eq_ignore_ascii_case(x)).map(|n| &path[..n])) else { continue };
            a.set(b"URI", Object::string(format!("{stem}.pdf{rest}").as_bytes()));
            d.set(b"A", Object::from(a));
            e.set(r, Object::from(d));
        }
    }
}

fn viewer(form: &Form, doc: &Document, e: &mut Edit) -> Result<(), String> {
    let mut c = e.catalog();
    let one_of = |n: &str, list: &[(&str, &'static [u8])]| -> Result<Option<&'static [u8]>, String> {
        let v = form.text(n).unwrap_or("default");
        list.iter().find(|x| x.0 == v).map(|x| Some(x.1).filter(|v| !v.is_empty())).ok_or_else(|| format!("'{n}' must be {}, not '{v}'", list.iter().map(|x| x.0).collect::<Vec<_>>().join(", ")))
    };
    let mut mode = one_of("initialView", &[("default", b""), ("outline", b"UseOutlines"), ("thumbnails", b"UseThumbs")])?;
    let mut prefs = Dict::new();
    if form.flag("openInFullScreenMode", false) {
        prefs.set(b"NonFullScreenPageMode", Object::name(mode.unwrap_or(b"UseNone")));
        mode = Some(b"FullScreen");
    }
    if let Some(m) = mode {
        c.set(b"PageMode", Object::name(m));
    }
    if let Some(l) = one_of("pageLayout", &[("default", b""), ("singlePage", b"SinglePage"), ("oneColumn", b"OneColumn"), ("twoColumnRight", b"TwoColumnRight")])? {
        c.set(b"PageLayout", Object::name(l));
    }
    let titled = doc.info_string("Title").is_some_and(|t| !t.is_empty());
    for (field, key, usual) in [
        ("resizeWindowToInitialPage", &b"FitWindow"[..], false),
        ("centerWindow", b"CenterWindow", false),
        ("displayPDFDocumentTitle", b"DisplayDocTitle", titled),
        ("hideViewerMenubar", b"HideMenubar", false),
        ("hideViewerToolbar", b"HideToolbar", false),
        ("hideViewerWindowControls", b"HideWindowUI", false),
    ] {
        if form.flag(field, usual) && (field != "displayPDFDocumentTitle" || titled) {
            prefs.set(key, Object::Bool(true));
        }
    }
    if !prefs.is_empty() {
        c.set(b"ViewerPreferences", Object::from(prefs));
    }
    let fit = one_of("magnification", &[("default", b""), ("fitWindow", b"Fit"), ("fitWidth", b"FitH"), ("fitVisible", b"FitBH"), ("zoom", b"XYZ")])?;
    let first = form.number("initialPage").unwrap_or(1.0);
    if fit.is_some() || first != 1.0 {
        if first < 1.0 || first as usize > doc.page_count() {
            return Err(format!("'initialPage' {first} is not a page of the document"));
        }
        let page = doc.page_node(first as usize - 1).ok().and_then(|p| p.id).ok_or("a page is no object")?;
        let mut v = vec![Object::Ref(page), Object::name(fit.unwrap_or(b"XYZ"))];
        match fit {
            Some(b"Fit") => {}
            Some(b"FitH" | b"FitBH") => v.push(Object::Null),
            Some(b"XYZ") => v.extend([Object::Null, Object::Null, Object::Real(form.number("zoom").unwrap_or(100.0) / 100.0)]),
            _ => v.extend([Object::Null, Object::Null, Object::Null]),
        }
        c.set(b"OpenAction", Object::from(v));
    }
    if let Some(levels) = form.number("openBookmarkLevels") {
        open_levels(e, &c, levels as i64);
    }
    let root = e.root();
    e.set(root, Object::from(c));
    Ok(())
}

/// Opens bookmarks down to a level, all of them with -1.
fn open_levels(e: &mut Edit, catalog: &Dict, levels: i64) {
    fn walk(e: &mut Edit, d: &Dict, level: i64, most: i64) -> i64 {
        let (mut shown, mut next) = (0, d.get(b"First").and_then(|o| o.as_ref()));
        while let Some(r) = next.filter(|_| level < 64) {
            let mut m = e.dict(r);
            next = m.get(b"Next").and_then(|o| o.as_ref());
            let below = walk(e, &m, level + 1, most);
            shown += 1;
            if below > 0 {
                let open = most < 0 || level < most;
                shown += if open { below } else { 0 };
                m.set(b"Count", Object::Int(if open { below } else { -below }));
                e.set(r, Object::from(m));
            }
        }
        shown
    }
    let Some(r) = catalog.get(b"Outlines").and_then(|o| o.as_ref()) else { return };
    let mut o = e.dict(r);
    let n = walk(e, &o, 1, levels);
    o.set(b"Count", Object::Int(n));
    e.set(r, Object::from(o));
}
