//! Results that go elsewhere instead of into the answer: to a webhook, or to
//! a bucket that speaks S3.

use super::http::{reason, Request, Response};
use super::load::{address, again, pause, rules, FORBIDDEN};
use super::{late, now, Fail, Server};
use mucraft::crypt::hash::{hmac, HashAlg};
use mucraft::crypt::x509;
use mucraft::util::json::Json;
use mucraft::util::net::{Answer, Loader, Trouble, Url};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const URL: &str = "Gotenberg-Webhook-Url";
const EVENTS: &str = "Gotenberg-Webhook-Events-Url";
const METHOD: &str = "Gotenberg-Webhook-Method";
const HEADERS: &str = "Gotenberg-Webhook-Extra-Http-Headers";
/// Names what a result is called in the bucket.
pub const KEY: &str = "MuCraft-Bucket-Key";

type Headers = Vec<(String, String)>;

fn agent() -> String {
    concat!("MuCraft/", env!("CARGO_PKG_VERSION")).into()
}

/// Tries until it works, or until trying again is of no use: what came of
/// it, and how often it was tried.
fn insist(s: &Server, part: &str, waits: (f64, f64), until: Option<Instant>, go: &dyn Fn() -> Result<Answer, Trouble>) -> (Result<Answer, Trouble>, usize) {
    let most = s.config.get(&format!("{part}-max-retry")).parse().unwrap_or(0);
    let mut tried = 0;
    loop {
        let a = go();
        tried += 1;
        let wait = Duration::from_secs_f64(pause(tried - 1, waits.0, waits.1));
        if tried > most || !again(&a) || until.is_some_and(|u| Instant::now() + wait >= u) {
            return (a, tried);
        }
        std::thread::sleep(wait);
    }
}

fn status(a: &Answer) -> String {
    format!("{} {}", a.status, reason(a.status)).trim_end().to_string()
}

/// Counts as a request that runs, so that the server does not end before it.
struct Busy(Arc<Server>);

impl Busy {
    fn new(s: &Arc<Server>) -> Busy {
        s.counts.active.fetch_add(1, Ordering::Relaxed);
        Busy(s.clone())
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.counts.active.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Where a result goes, and where it is told how it went.
pub struct Hook {
    url: Url,
    events: Url,
    method: &'static str,
    headers: Headers,
    trace: String,
}

impl Hook {
    /// What the headers of a request ask for.
    pub fn read(s: &Server, q: &Request, trace: &str) -> Result<Option<Hook>, Fail> {
        let get = |n: &str| q.header(n).map(str::trim).filter(|v| !v.is_empty());
        let (url, events) = match (get(URL), get(EVENTS)) {
            (None, None) => return Ok(None),
            _ if s.config.on("webhook-disable") => return Err(Fail(400, format!("Webhooks are disabled on this instance; send the request without '{URL}'"))),
            (Some(u), Some(e)) => (u, e),
            (None, _) => return Err(Fail(400, format!("The '{URL}' header is required with '{EVENTS}'"))),
            (_, None) => return Err(Fail(400, format!("The '{EVENTS}' header is required with '{URL}'"))),
        };
        let bad = |n: &str, why: &str| Fail(400, format!("Invalid '{n}' header: {why}"));
        let method = match get(METHOD).unwrap_or("POST").to_ascii_uppercase().as_str() {
            "POST" => "POST",
            "PUT" => "PUT",
            "PATCH" => "PATCH",
            m => return Err(bad(METHOD, &format!("got '{m}', want POST, PUT or PATCH"))),
        };
        let headers = match get(HEADERS).map(Json::parse) {
            None => Vec::new(),
            Some(Ok(Json::Obj(h))) => h.iter().map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect::<Option<_>>().ok_or_else(|| bad(HEADERS, "want strings as values"))?,
            _ => return Err(bad(HEADERS, "want a JSON object, such as {\"X-Key\": \"1\"}")),
        };
        let rules = rules(&s.config, "webhook");
        let read = |n: &str, text: &str, example: &str| {
            let u = address(text, example).map_err(|w| bad(n, &w))?;
            match rules.check(&u) {
                Ok(_) => Ok(u),
                Err(t @ Trouble::Denied(_)) => {
                    s.log("warn", &t.to_string(), &[("trace", trace.into())]);
                    Err(Fail(403, FORBIDDEN.into()))
                }
                Err(t) => Err(bad(n, &t.to_string())),
            }
        };
        let url = read(URL, url, "https://example.com/upload")?;
        let events = read(EVENTS, events, "https://example.com/events")?;
        Ok(Some(Hook { url, events, method, headers, trace: trace.to_string() }))
    }

    /// Does the work and sends its result, after the answer or before it.
    pub fn run(self, s: &Arc<Server>, work: impl FnOnce() -> Result<Response, Fail> + Send + 'static) -> Result<Response, Fail> {
        if s.config.on("webhook-enable-sync-mode") {
            self.finish(s, work());
        } else {
            let busy = Busy::new(s);
            let made = std::thread::Builder::new().name("webhook".into()).spawn(move || self.finish(&busy.0, work()));
            if made.is_err() {
                return Err(Fail(503, "There is no room for another request. Retry shortly".into()));
            }
        }
        Ok(Response { status: 204, headers: Vec::new(), body: Vec::new() })
    }

    fn call(&self, s: &Server, method: &str, url: &Url, kind: Headers, body: &[u8]) -> (Result<Answer, Trouble>, usize) {
        let mut headers = kind;
        headers.push((s.config.get("api-correlation-id-header").into(), self.trace.clone()));
        headers.push(("Gotenberg-Version".into(), super::routes::VERSION.into()));
        headers.extend(self.headers.iter().cloned());
        let time = |n: &str| s.config.seconds(&format!("webhook-{n}"));
        insist(s, "webhook", (time("retry-min-wait"), time("retry-max-wait")), None, &|| {
            let mut l = Loader::new(rules(&s.config, "webhook"), Duration::from_secs_f64(time("client-timeout")));
            l.agent = agent();
            l.most = 1 << 20;
            l.fetch(method, url, &headers, body)
        })
    }

    /// Sends a result, and then the event.
    fn finish(&self, s: &Server, r: Result<Response, Fail>) {
        let sent = r.and_then(|r| {
            let kind = r.headers.into_iter().filter(|h| h.0.starts_with("Content-")).collect();
            let (a, tried) = self.call(s, self.method, &self.url, kind, &r.body);
            let times = format!("after {tried} attempt{}", if tried == 1 { "" } else { "s" });
            match a {
                Ok(a) if a.status < 400 => Ok(()),
                Ok(a) => Err(Fail(500, format!("The webhook URL answered {} {times}", status(&a)))),
                Err(t) => Err(Fail(500, format!("The webhook URL could not be reached {times}: {t}"))),
            }
        });
        let trace = ("trace", Json::from(self.trace.as_str()));
        let text = |s: &str| Json::from(s);
        let mut event = vec![("event", text(if sent.is_ok() { "webhook.success" } else { "webhook.error" })), ("correlationId", trace.1.clone()), ("timestamp", now().into())];
        if let Err(Fail(status, message)) = sent {
            s.log(if status >= 500 { "error" } else { "warn" }, &message, &[trace.clone()]);
            event.push(("error", Json::Obj(vec![("status".into(), Json::Num(status as f64)), ("message".into(), message.into())])));
        } else {
            s.log("info", "result delivered to the webhook", &[trace.clone()]);
        }
        let event = Json::Obj(event.into_iter().map(|(k, v)| (k.to_string(), v)).collect()).to_string();
        let why = match self.call(s, "POST", &self.events, vec![("Content-Type".into(), "application/json".into())], event.as_bytes()) {
            (Ok(a), _) if a.status < 400 => return,
            (Ok(a), n) => format!("it answered {} ({n} times)", status(&a)),
            (Err(t), n) => format!("{t} ({n} times)"),
        };
        s.log("error", &format!("the events URL did not take the event: {why}"), &[trace]);
    }
}

/// An object of the bucket of this server.
pub struct Object {
    key: String,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

impl Object {
    /// What the header of a request names.
    pub fn read(s: &Server, q: &Request) -> Result<Option<Object>, Fail> {
        let Some(key) = q.header(KEY).map(|k| k.trim().trim_start_matches('/')) else { return Ok(None) };
        let bad = |why: &str| Err(Fail(400, format!("Invalid '{KEY}' header: {why}")));
        if s.config.get("s3-bucket").is_empty() {
            return bad("this server has no bucket. Set one with --s3-bucket (S3_BUCKET), or send the request without the header");
        }
        if key.is_empty() || key.len() > 900 || key.split('/').any(|p| matches!(p, "." | "..")) || key.contains("//") {
            return bad("want a name such as reports/2026.pdf, or a folder such as reports/");
        }
        Ok(Some(Object { key: key.to_string() }))
    }

    /// Puts a result there.
    pub fn put(self, s: &Server, r: Response, until: Instant) -> Result<Response, Fail> {
        let get = |n: &str| r.headers.iter().find(|h| h.0 == n).map_or("", |h| h.1.as_str());
        let mut key = self.key;
        if key.ends_with('/') {
            let name = get("Content-Disposition").split("filename=\"").nth(1).and_then(|n| n.split('"').next()).unwrap_or("file");
            key += name;
        }
        let c = &s.config;
        let (bucket, region, end) = (c.get("s3-bucket"), c.get("s3-region"), c.get("s3-endpoint").trim_end_matches('/'));
        let site = match end {
            // A name with dots does not fit the certificate.
            "" if !bucket.contains('.') => format!("https://{bucket}.s3.{region}.amazonaws.com"),
            "" => format!("https://s3.{region}.amazonaws.com/{bucket}"),
            e => format!("{e}/{bucket}"),
        };
        let place: String = key.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        let url = Url::parse(&format!("{site}/{place}")).map_err(|_| Fail(500, format!("The bucket has no address: {site}")))?;
        let keys = Keys { id: c.hidden("AWS_ACCESS_KEY_ID"), word: c.hidden("AWS_SECRET_ACCESS_KEY"), region, service: "s3" };
        let hash = hex(&HashAlg::Sha256.digest(&[&r.body]));
        let (a, tried) = insist(s, "s3", (1.0, 30.0), Some(until), &|| {
            let mut headers: Headers = vec![("Content-Type".into(), get("Content-Type").into()), ("x-amz-content-sha256".into(), hash.clone()), ("x-amz-date".into(), stamp(x509::now()))];
            let token = c.hidden("AWS_SESSION_TOKEN");
            if !token.is_empty() {
                headers.push(("x-amz-security-token".into(), token.into()));
            }
            headers.push(("Authorization".into(), keys.sign("PUT", &url, &headers)));
            let mut l = Loader::new(Default::default(), until.saturating_duration_since(Instant::now()));
            l.agent = agent();
            l.most = 1 << 20;
            l.fetch("PUT", &url, &headers, &r.body)
        });
        let times = if tried == 1 { String::new() } else { format!(" after {tried} attempts") };
        match a {
            Ok(a) if a.status < 300 => Ok(Response { status: 204, headers: Vec::new(), body: Vec::new() }.with(KEY, key)),
            Ok(a) => {
                let text = String::from_utf8_lossy(&a.body);
                let code = text.split("<Code>").nth(1).and_then(|t| t.split("</Code>").next()).map(|c| format!(": {c}")).unwrap_or_default();
                Err(Fail(502, format!("The bucket answered {}{times}{code}", status(&a))))
            }
            Err(Trouble::Late) => Err(late()),
            Err(t) => Err(Fail(502, format!("The bucket could not be reached{times}: {t}"))),
        }
    }
}

/// `20130524T000000Z`
fn stamp(at: i64) -> String {
    let (y, mo, d, h, mi, s) = x509::civil(at);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z")
}

struct Keys<'a> {
    id: &'a str,
    word: &'a str,
    region: &'a str,
    service: &'a str,
}

impl Keys<'_> {
    /// The header `Authorization` for a request with these headers (AWS
    /// Signature Version 4), of which `x-amz-date` and `x-amz-content-sha256`
    /// have to be there. The address has no query.
    fn sign(&self, method: &str, url: &Url, headers: &Headers) -> String {
        let mut all: Vec<(String, String)> = headers.iter().map(|h| (h.0.to_ascii_lowercase(), h.1.trim().to_string())).collect();
        all.push(("host".into(), url.place()));
        all.sort();
        let get = |n: &str| all.iter().find(|h| h.0 == n).map_or("", |h| h.1.as_str());
        let names = all.iter().map(|h| h.0.as_str()).collect::<Vec<_>>().join(";");
        let lines: String = all.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let request = format!("{method}\n{}\n\n{lines}\n{names}\n{}", url.path, get("x-amz-content-sha256"));
        let time = get("x-amz-date");
        let day = time.get(..8).unwrap_or("");
        let scope = format!("{day}/{}/{}/aws4_request", self.region, self.service);
        let text = format!("AWS4-HMAC-SHA256\n{time}\n{scope}\n{}", hex(&HashAlg::Sha256.digest(&[request.as_bytes()])));
        let first = format!("AWS4{}", self.word).into_bytes();
        let key = [day, self.region, self.service, "aws4_request"].iter().fold(first, |k, part| hmac(HashAlg::Sha256, &k, &[part.as_bytes()]));
        let mark = hex(&hmac(HashAlg::Sha256, &key, &[text.as_bytes()]));
        format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={mark}", self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The examples of Amazon's description of the signature.
    #[test]
    fn signed_for_a_bucket() {
        let keys = Keys { id: "AKIAIOSFODNN7EXAMPLE", word: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", region: "us-east-1", service: "s3" };
        let mark = |method: &str, url: &str, body: &str, more: &[(&str, &str)]| {
            let mut h: Headers = more.iter().map(|h| (h.0.to_string(), h.1.to_string())).collect();
            h.push(("x-amz-date".into(), stamp(1369353600)));
            h.push(("x-amz-content-sha256".into(), hex(&HashAlg::Sha256.digest(&[body.as_bytes()]))));
            keys.sign(method, &Url::parse(url).unwrap(), &h)
        };
        assert_eq!(
            mark("GET", "https://examplebucket.s3.amazonaws.com/test.txt", "", &[("Range", "bytes=0-9")]),
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
        let put = mark("PUT", "https://examplebucket.s3.amazonaws.com/test%24file.text", "Welcome to Amazon S3.", &[("Date", "Fri, 24 May 2013 00:00:00 GMT"), ("x-amz-storage-class", "REDUCED_REDUNDANCY")]);
        assert!(put.ends_with("Signature=98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"), "{put}");
    }
}
