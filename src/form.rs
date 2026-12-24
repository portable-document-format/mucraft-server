//! Forms with files: `multipart/form-data` (RFC 7578), and the values of
//! their fields.

use mucraft::formats::zip::Zip;
use mucraft::ops::{length, truth, File};
use mucraft::util::json::Json;

/// What a field takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Text,
    Flag,
    Number,
    Integer,
    Length,
    /// `500ms`, `2s`.
    Time,
    List,
    Object,
}

/// A field of a route.
pub struct Field {
    pub name: &'static str,
    pub kind: Kind,
    pub help: &'static str,
}

pub const fn field(name: &'static str, kind: Kind, help: &'static str) -> Field {
    Field { name, kind, help }
}

#[derive(Debug, Default)]
pub struct Form {
    pub fields: Vec<(String, String)>,
    pub files: Vec<File>,
}

/// The value of a parameter in a header: `boundary` in
/// `multipart/form-data; boundary=x`.
pub(super) fn parameter(header: &str, name: &str) -> Option<String> {
    let mut rest = &header[header.find(';')? + 1..];
    loop {
        rest = rest.trim_start_matches([' ', '\t', ';']);
        let (k, v) = rest.split_once('=')?;
        let (value, after) = if let Some(q) = v.strip_prefix('"') {
            let mut out = String::new();
            let mut it = q.char_indices();
            let mut end = q.len();
            while let Some((i, c)) = it.next() {
                match c {
                    '"' => {
                        end = i + 1;
                        break;
                    }
                    // Browsers write quotes as %22, others with a stroke.
                    '\\' if q[i + 1..].starts_with(['"', '\\']) => out.extend(it.next().map(|c| c.1)),
                    c => out.push(c),
                }
            }
            (out, &q[end..])
        } else {
            let end = v.find(';').unwrap_or(v.len());
            (v[..end].trim().to_string(), &v[end..])
        };
        if k.trim().eq_ignore_ascii_case(name) {
            return Some(value);
        }
        rest = after;
    }
}

fn find(d: &[u8], what: &[u8], from: usize) -> Option<usize> {
    let first = *what.first()?;
    let mut at = from;
    while let Some(i) = d.get(at..)?.iter().position(|b| *b == first) {
        at += i;
        if d[at..].starts_with(what) {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// The last part of a name, without what could lead out of a folder.
pub(super) fn base(name: &str) -> String {
    let n = name.rsplit(['/', '\\']).next().unwrap_or("").replace("%22", "\"");
    n.chars().filter(|c| *c >= ' ').collect()
}

impl Form {
    /// Reads the body of a request of this content type.
    pub fn parse(kind: &str, body: &[u8]) -> Result<Form, String> {
        let boundary = parameter(kind, "boundary").filter(|b| !b.is_empty()).ok_or("the request has no boundary between its parts")?;
        let mark = format!("--{boundary}").into_bytes();
        let mut form = Form::default();
        let mut at = find(body, &mark, 0).ok_or("the request has no parts")? + mark.len();
        let between = [b"\r\n", &mark[..]].concat();
        loop {
            if body.get(at..at + 2) == Some(b"--") {
                return Ok(form);
            }
            // To the end of the line with the boundary.
            at = find(body, b"\r\n", at).ok_or("a part of the request is cut off")? + 2;
            let (mut name, mut file) = (None, None);
            loop {
                let end = find(body, b"\r\n", at).ok_or("a part of the request is cut off")?;
                let l = String::from_utf8_lossy(&body[at..end]).into_owned();
                at = end + 2;
                if l.is_empty() {
                    break;
                }
                if let Some((k, v)) = l.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("Content-Disposition") {
                        name = parameter(v, "name");
                        file = parameter(v, "filename*").and_then(|v| v.splitn(3, '\'').nth(2).map(super::http::unescape)).or_else(|| parameter(v, "filename"));
                    }
                }
            }
            let mut end = at;
            loop {
                end = find(body, &between, end).ok_or("a part of the request is cut off")?;
                // A line that only starts like the boundary is a part's own.
                let rest = &body[end + between.len()..];
                let rest = &rest[rest.iter().take_while(|b| matches!(b, b' ' | b'\t')).count()..];
                if rest.starts_with(b"--") || rest.starts_with(b"\r\n") {
                    break;
                }
                end += 2;
            }
            let data = &body[at..end];
            at = end + between.len();
            let name = name.ok_or("a part of the request has no name")?;
            match file {
                Some(f) => {
                    // An empty choice of a file is none.
                    if f.is_empty() && data.is_empty() {
                        continue;
                    }
                    let f = base(&f);
                    if f.is_empty() {
                        return Err(format!("a file under '{name}' has no name"));
                    }
                    if name == "archives" {
                        form.unpack(&f, data)?;
                    } else {
                        form.add(File::new(f, data));
                    }
                }
                None => form.fields.push((name, String::from_utf8_lossy(data).into_owned())),
            }
        }
    }

    /// A file that comes later takes the place of one with the same name.
    pub(super) fn add(&mut self, f: File) {
        self.files.retain(|o| o.name != f.name);
        self.files.push(f);
    }

    /// Takes the files of a ZIP file in, without their folders.
    fn unpack(&mut self, name: &str, data: &[u8]) -> Result<(), String> {
        let zip = Zip::open(data.into()).ok_or_else(|| format!("'{name}' under 'archives' is no ZIP file"))?;
        let mut room = 1usize << 31;
        for e in &zip.entries {
            let n = base(&e.name);
            if n.is_empty() || e.name.ends_with('/') || e.name.starts_with("__MACOSX/") {
                continue;
            }
            let d = zip.read(e).ok_or_else(|| format!("'{}' in '{name}' cannot be read", e.name))?;
            room = room.checked_sub(d.len()).ok_or_else(|| format!("'{name}' is too large when it is unpacked"))?;
            self.add(File::new(n, d));
        }
        Ok(())
    }

    /// Files by their names, the numbers in these being numbers: `2.pdf`
    /// comes before `10.pdf`.
    pub fn sort(&mut self) {
        self.files.sort_by(|a, b| order(&a.name, &b.name));
    }

    pub fn file(&self, name: &str) -> Option<&File> {
        self.files.iter().find(|f| f.name == name)
    }

    /// Whether the fields are of their kinds. Returns those that are not
    /// among these.
    pub fn check(&self, known: &[&[Field]]) -> Result<Vec<&str>, String> {
        let mut strange = Vec::new();
        for (k, v) in &self.fields {
            let Some(f) = known.iter().flat_map(|k| k.iter()).find(|f| f.name == k) else {
                let moved = match k.as_str() {
                    "merge" | "split" | "flatten" | "splitMode" | "splitSpan" | "splitUnify" => "; Gotenberg 9 moved it to a stage: use 'stages'",
                    "preferCssPageSize" | "nativePageRanges" | "generateDocumentOutline" | "generateTaggedPdf" | "metadata" | "pdfa" | "pdfua" => "; Gotenberg 9 has another name or a stage for it",
                    _ => {
                        strange.push(k.as_str());
                        continue;
                    }
                };
                // Without them the file would not be what was asked for.
                return Err(format!("Invalid form data: form field '{k}' is unknown to this route{moved}"));
            };
            if v.is_empty() {
                continue;
            }
            let (right, want) = match f.kind {
                Kind::Text => (true, ""),
                Kind::Flag => (truth(v).is_some(), "true or false"),
                Kind::Number => (number(v).is_some(), "a number"),
                Kind::Integer => (v.trim().parse::<i64>().is_ok(), "an integer"),
                Kind::Length => (length(&Json::from(v.as_str())).is_some_and(|l| l >= 0.0), "a length such as 8.5in, 21cm or 595pt"),
                Kind::Time => (time(v).is_some(), "a duration such as 500ms or 2s"),
                Kind::List => (matches!(Json::parse(v), Ok(Json::Arr(_))), "a JSON list"),
                Kind::Object => (matches!(Json::parse(v), Ok(Json::Obj(_))), "a JSON object"),
            };
            if !right {
                return Err(invalid(k, v, want));
            }
        }
        Ok(strange)
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        self.fields.iter().rev().find(|f| f.0 == name).map(|f| f.1.as_str()).filter(|v| !v.is_empty())
    }

    pub fn flag(&self, name: &str, usual: bool) -> bool {
        self.text(name).and_then(truth).unwrap_or(usual)
    }

    pub fn number(&self, name: &str) -> Option<f64> {
        self.text(name).and_then(number)
    }

    /// In points.
    pub fn length(&self, name: &str) -> Option<f32> {
        self.text(name).and_then(|v| length(&Json::from(v)))
    }

    pub fn json(&self, name: &str) -> Option<Json> {
        self.text(name).and_then(|v| Json::parse(v).ok())
    }
}

pub fn invalid(name: &str, value: &str, want: &str) -> String {
    format!("Invalid form data: form field '{name}' is invalid (got '{value}', want {want})")
}

fn number(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Seconds.
pub fn time(s: &str) -> Option<f64> {
    let s = s.trim();
    let mut rest = s;
    let mut sum = 0.0;
    if s == "0" {
        return Some(0.0);
    }
    while !rest.is_empty() {
        let n = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let v = number(&rest[..n])?;
        rest = &rest[n..];
        let u = rest.find(|c: char| c.is_ascii_digit()).unwrap_or(rest.len());
        sum += v * match &rest[..u] {
            "ns" => 1e-9,
            "us" | "µs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return None,
        };
        rest = &rest[u..];
    }
    (!s.is_empty()).then_some(sum)
}

/// Names in the order that people have them in.
pub fn order(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut a, mut b) = (a, b);
    while let (Some(x), Some(y)) = (a.chars().next(), b.chars().next()) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let cut = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            let (n, m) = (cut(a), cut(b));
            let (p, q) = (a[..n].trim_start_matches('0'), b[..m].trim_start_matches('0'));
            let o = p.len().cmp(&q.len()).then_with(|| p.cmp(q));
            if o.is_ne() {
                return o;
            }
            (a, b) = (&a[n..], &b[m..]);
        } else {
            if x != y {
                return x.cmp(&y);
            }
            (a, b) = (&a[x.len_utf8()..], &b[y.len_utf8()..]);
        }
    }
    a.len().cmp(&b.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts() {
        let body = b"x\r\n--B\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\none\r\ntwo\r\n--B\r\nContent-Disposition: form-data; name=\"files\"; filename=\"../d/10 \\\"q\\\".pdf\"\r\nContent-Type: application/pdf\r\n\r\n\r\n--Bx\r\n--B\r\nContent-Disposition: form-data; name=files; filename*=UTF-8''2%C3%A9.pdf\r\n\r\nD\r\n--B--\r\n";
        let mut f = Form::parse("multipart/form-data; charset=x; boundary=\"B\"", body).unwrap();
        assert_eq!(f.fields, [("a".to_string(), "one\r\ntwo".to_string())]);
        f.sort();
        assert_eq!(f.files.iter().map(|f| (f.name.as_str(), &f.data[..])).collect::<Vec<_>>(), [("2é.pdf", &b"D"[..]), ("10 \"q\".pdf", b"\r\n--Bx")]);
        for n in 0..body.len() - 4 {
            assert!(Form::parse("multipart/form-data; boundary=B", &body[..n]).is_err());
        }
        assert!(Form::parse("multipart/form-data", body).is_err());
    }

    #[test]
    fn values() {
        let fields = [field("n", Kind::Number, ""), field("f", Kind::Flag, ""), field("l", Kind::Length, ""), field("t", Kind::Time, "")];
        let form = |k: &str, v: &str| Form { fields: vec![(k.into(), v.into())], files: vec![] };
        for (k, v) in [("n", "1.5"), ("f", "true"), ("f", "False"), ("l", "2cm"), ("t", "1m30s"), ("t", "500ms"), ("n", "")] {
            assert!(form(k, v).check(&[&fields]).is_ok(), "{k} {v}");
        }
        for (k, v) in [("n", "x"), ("f", "yes"), ("l", "-1"), ("t", "5"), ("t", "s")] {
            assert!(form(k, v).check(&[&fields]).unwrap_err().contains(&format!("'{k}' is invalid (got '{v}'")), "{k} {v}");
        }
        assert_eq!(form("z", "").check(&[&fields]), Ok(vec!["z"]));
        assert!(form("merge", "true").check(&[&fields]).unwrap_err().contains("unknown to this route; Gotenberg 9 moved it"));
        assert_eq!((form("l", "1").length("l"), form("t", "1.5s").text("t").and_then(time)), (Some(72.0), Some(1.5)));
        let mut v = vec!["10.pdf", "9b.pdf", "a", "2.pdf", "9.pdf", "A", "a1", "02.pdf"];
        v.sort_by(|a, b| order(a, b));
        assert_eq!(v, ["2.pdf", "02.pdf", "9.pdf", "9b.pdf", "10.pdf", "A", "a", "a1"]);
    }
}
