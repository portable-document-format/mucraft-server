//! The HTTP server: the routes of Gotenberg 9, without a browser or an
//! office program behind them.

mod auth;
pub mod form;
pub mod http;
mod load;
mod office;
mod openapi;
mod routes;
mod send;
mod web;

use mucraft::js::regex::Regex;
use mucraft::util::json::Json;
use mucraft::util::net::Cache;
use mucraft::util::stop;
use http::{Bad, Request, Response};
use std::collections::BTreeMap;
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The settings: name, what it is without being set, and what it does.
pub const FLAGS: &[(&str, &str, &str)] = &[
    ("api-port", "3000", "the port to listen on"),
    ("api-bind-ip", "", "the address to listen on (all)"),
    ("api-root-path", "/", "what all routes start with"),
    ("api-timeout", "30s", "how long a request may take"),
    ("api-body-limit", "", "how large a request may be, as 100MB (without a limit 2GB)"),
    ("api-strict-fields", "false", "answer 400 to a form field that the route does not know, as Gotenberg 9 does, instead of a warning in the log"),
    ("api-correlation-id-header", "Gotenberg-Trace", "the header that names a request"),
    ("api-enable-debug-route", "false", "answer /debug"),
    ("api-enable-basic-auth", "false", "only for those who give the name and the word in GOTENBERG_API_BASIC_AUTH_USERNAME and _PASSWORD"),
    ("api-enable-oidc-auth", "false", "only for those who give a token of an OpenID provider"),
    ("api-oidc-issuer", "", "the address of the provider"),
    ("api-oidc-audience", "", "whom its tokens have to be for"),
    ("api-oidc-jwks-url", "", "where its keys are (it says so itself)"),
    ("api-disable-download-from", "false", "without the field downloadFrom"),
    ("api-download-from-allow-list", "", "as chromium-allow-list, for downloadFrom"),
    ("api-download-from-deny-list", "", "as chromium-deny-list"),
    ("api-download-from-deny-private-ips", "false", "nothing from private networks"),
    ("api-download-from-deny-public-ips", "false", "nothing from the internet"),
    ("api-download-from-max-concurrency", "10", "how many files at a time (0: all)"),
    ("api-download-from-max-entries", "0", "how many files for a request (0: any number)"),
    ("api-download-from-max-retry", "4", "how often a download is tried again"),
    ("chromium-max-concurrency", "", "how many web pages at a time (one for each core)"),
    ("chromium-max-queue-size", "0", "how many may wait (0: any number)"),
    ("chromium-disable-routes", "false", "without the routes for web pages"),
    ("chromium-allow-list", "", "web pages load only what one of these regular expressions matches"),
    ("chromium-deny-list", "", "web pages do not load what one of these matches"),
    ("chromium-deny-private-ips", "false", "web pages load nothing from private networks"),
    ("chromium-deny-public-ips", "false", "web pages load nothing from the internet"),
    ("chromium-cache-limit", "64MB", "how much of what web pages load is kept to be used again (64MB; 0: nothing)"),
    ("libreoffice-max-concurrency", "", "how many office documents at a time (one for each core)"),
    ("libreoffice-max-queue-size", "0", "how many may wait (0: any number)"),
    ("libreoffice-disable-routes", "false", "without the route for office documents"),
    ("pdf-max-concurrency", "", "how many PDF requests at a time (one for each core)"),
    ("pdf-max-queue-size", "0", "how many may wait (0: any number)"),
    ("pdf-disable-routes", "false", "without the routes for PDF files"),
    ("pdf-disable-stages", "false", "without stages after a conversion"),
    ("pdf-allow-list", "", "as chromium-allow-list, for the time-stamp authorities of signatures"),
    ("pdf-deny-list", "", "as chromium-deny-list"),
    ("pdf-deny-private-ips", "false", "none in private networks"),
    ("pdf-deny-public-ips", "false", "none on the internet"),
    ("webhook-disable", "false", "without webhooks"),
    ("webhook-enable-sync-mode", "false", "answer when the webhook has the result, not at once"),
    ("webhook-allow-list", "", "as chromium-allow-list, for webhooks"),
    ("webhook-deny-list", "", "as chromium-deny-list"),
    ("webhook-deny-private-ips", "false", "none in private networks"),
    ("webhook-deny-public-ips", "false", "none on the internet"),
    ("webhook-client-timeout", "30s", "how long a call to a webhook may take"),
    ("webhook-max-retry", "4", "how often a call is tried again"),
    ("webhook-retry-min-wait", "1s", "how long to wait before that, twice as long each time"),
    ("webhook-retry-max-wait", "30s", "how long to wait at most"),
    ("s3-bucket", "", "the bucket for results of requests with the header MuCraft-Bucket-Key"),
    ("s3-region", "us-east-1", "its region"),
    ("s3-endpoint", "", "the server that has it, as https://minio.example.com (Amazon's)"),
    ("s3-max-retry", "4", "how often an upload is tried again"),
    ("gotenberg-graceful-shutdown-duration", "30s", "how long requests may go on after a signal to end"),
    ("log-level", "info", "error, warn, info or debug"),
    ("log-format", "auto", "auto, json, gcp or text"),
    ("log-fields-prefix", "", "what the names of fields in the log start with"),
];

/// What only the environment tells, and nobody is shown.
const HIDDEN: [&str; 5] = ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN", auth::BASIC[0], auth::BASIC[1]];

#[derive(Clone, Default)]
struct Hidden(BTreeMap<&'static str, String>);

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("…")
    }
}

/// The settings of a server.
#[derive(Clone, Debug)]
pub struct Config(BTreeMap<&'static str, String>, Hidden);

impl Default for Config {
    fn default() -> Self {
        Config(FLAGS.iter().map(|f| (f.0, f.1.to_string())).collect(), Hidden::default())
    }
}

impl Config {
    /// From the environment (`API_PORT`) and arguments (`--api-port 80`),
    /// which come before it.
    pub fn read(args: &[String]) -> Result<Config, String> {
        let mut c = Config::default();
        for (name, _, _) in FLAGS {
            if let Ok(v) = std::env::var(name.replace('-', "_").to_uppercase()) {
                c.0.insert(name, v);
            }
        }
        c.1 = Hidden(HIDDEN.iter().filter_map(|n| Some((*n, std::env::var(n).ok()?))).collect());
        let mut given_before = std::collections::BTreeSet::new();
        let mut it = args.iter().peekable();
        while let Some(a) = it.next() {
            let given = a.strip_prefix("--").ok_or_else(|| format!("{a} is no setting; see mucraft-server --help"))?;
            let (name, value) = given.split_once('=').map_or((given, None), |(n, v)| (n, Some(v.to_string())));
            let name = if name == "port" { "api-port" } else { name };
            let f = FLAGS.iter().find(|f| f.0 == name).ok_or_else(|| format!("there is no setting --{name}; see mucraft-server --help"))?;
            let value = match value {
                Some(v) => v,
                None if matches!(f.1, "true" | "false") => match it.peek() {
                    Some(v) if matches!(v.as_str(), "true" | "false") => it.next().cloned().unwrap_or_default(),
                    _ => "true".into(),
                },
                None => it.next().cloned().ok_or_else(|| format!("--{name} needs a value"))?,
            };
            // A list that is given again gets longer.
            let first = given_before.insert(f.0);
            let value = if first || !f.0.ends_with("-list") { value } else { format!("{},{value}", c.get(f.0)) };
            c.0.insert(f.0, value);
        }
        c.check()?;
        Ok(c)
    }

    fn check(&self) -> Result<(), String> {
        let bad = |n: &str, want: &str| Err(format!("--{n} must be {want}, not \"{}\"", self.get(n)));
        for (n, usual, _) in FLAGS {
            let v = self.get(n);
            match *n {
                "api-port" if v.parse::<u16>().is_err() => return bad(n, "a port"),
                "api-timeout" | "gotenberg-graceful-shutdown-duration" | "webhook-client-timeout" | "webhook-retry-min-wait" | "webhook-retry-max-wait" if form::time(v).is_none_or(|t| t > 1e6) => return bad(n, "a time such as 30s"),
                "api-body-limit" if !v.is_empty() && size(v).is_none() => return bad(n, "a size such as 100MB"),
                "chromium-cache-limit" if v != "0" && size(v).is_none() => return bad(n, "a size such as 64MB, or 0"),
                "s3-endpoint" if !v.is_empty() => {
                    if let Err(w) = load::address(v, "https://minio.example.com") {
                        return Err(format!("--{n}: {w}"));
                    }
                }
                "s3-bucket" if !v.is_empty() && HIDDEN[..2].iter().any(|n| self.hidden(n).is_empty()) => return Err(format!("--{n} needs {} and {} in the environment", HIDDEN[0], HIDDEN[1])),
                "log-level" if !["error", "warn", "info", "debug"].contains(&v) => return bad(n, "error, warn, info or debug"),
                "log-format" if !["auto", "json", "gcp", "text"].contains(&v) => return bad(n, "auto, json, gcp or text"),
                _ if n.ends_with("-max-concurrency") && !n.starts_with("api") && !v.is_empty() && v.parse::<usize>().is_ok_and(|n| n == 0) => return bad(n, "at least 1"),
                _ if n.ends_with("-list") => {
                    if let Some(e) = self.list(n).iter().find_map(|r| Regex::new(r, "").err()) {
                        return Err(format!("--{n} must be regular expressions: {e}"));
                    }
                }
                _ if (n.ends_with("-concurrency") && !v.is_empty() || n.ends_with("-size") || n.ends_with("-entries") || n.ends_with("-retry")) && v.parse::<usize>().is_err() => return bad(n, "a number"),
                _ if matches!(*usual, "true" | "false") && !matches!(v, "true" | "false") => return bad(n, "true or false"),
                _ => {}
            }
        }
        auth::check(self)
    }

    pub fn set(&mut self, name: &'static str, value: &str) {
        self.0.insert(name, value.to_string());
    }

    pub fn get(&self, name: &str) -> &str {
        self.0.get(name).map_or("", |v| v.as_str())
    }

    fn hidden(&self, name: &str) -> &str {
        self.1 .0.get(name).map_or("", |v| v.as_str())
    }

    fn on(&self, name: &str) -> bool {
        self.get(name) == "true"
    }

    /// Values with commas between them; one with a comma stands in quotes.
    fn list(&self, name: &str) -> Vec<String> {
        let mut out = vec![String::new()];
        let mut quoted = false;
        let mut c = self.get(name).chars().peekable();
        while let Some(x) = c.next() {
            let last = out.last_mut().expect("it starts with one");
            match x {
                '"' if quoted && c.peek() == Some(&'"') => last.extend(c.next()),
                '"' if quoted || last.is_empty() => quoted = !quoted,
                ',' if !quoted => out.push(String::new()),
                x => last.push(x),
            }
        }
        out.retain(|v| !v.is_empty());
        out
    }

    fn seconds(&self, name: &str) -> f64 {
        form::time(self.get(name)).unwrap_or(30.0)
    }

    /// The help of the program about the settings.
    pub fn help() -> String {
        FLAGS.iter().map(|(n, v, h)| format!("  {:<42} {h}{}\n", format!("--{n}"), if v.is_empty() || h.contains('(') { String::new() } else { format!(" ({v})") })).collect()
    }
}

/// `100MB` in bytes.
fn size(s: &str) -> Option<usize> {
    let at = s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len());
    let k = match s[at..].to_ascii_uppercase().as_str() {
        "" | "B" => 1.0,
        "K" | "KB" => 1e3,
        "M" | "MB" => 1e6,
        "G" | "GB" => 1e9,
        "KIB" => 1024.0,
        "MIB" => 1024.0 * 1024.0,
        "GIB" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    s[..at].trim().parse::<f64>().ok().filter(|v| *v > 0.0).map(|v| (v * k) as usize)
}

/// Lets so many through at a time.
pub(crate) struct Gate {
    name: &'static str,
    most: usize,
    /// How many may wait; 0 for any number.
    queue: usize,
    now: Mutex<(usize, usize)>,
    free: Condvar,
}

/// A place within, until it is dropped.
pub(crate) struct Place(Arc<Gate>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.now.lock().unwrap_or_else(|e| e.into_inner()).0 -= 1;
        self.0.free.notify_one();
    }
}

impl Gate {
    fn new(name: &'static str, c: &Config) -> Arc<Gate> {
        let get = |n: &str| c.get(&format!("{name}-{n}")).parse::<usize>().ok();
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        Arc::new(Gate { name, most: get("max-concurrency").unwrap_or(cores), queue: get("max-queue-size").unwrap_or(0), now: Mutex::new((0, 0)), free: Condvar::new() })
    }

    fn enter(self: &Arc<Gate>, until: Instant) -> Result<Place, Fail> {
        let mut now = self.now.lock().unwrap_or_else(|e| e.into_inner());
        if now.0 >= self.most {
            if self.queue > 0 && now.1 >= self.queue {
                return Err(Fail(429, format!("The {} queue is full. Retry shortly", self.name)));
            }
            now.1 += 1;
            while now.0 >= self.most {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    now.1 -= 1;
                    return Err(late());
                }
                now = self.free.wait_timeout(now, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            now.1 -= 1;
        }
        now.0 += 1;
        Ok(Place(self.clone()))
    }
}

/// An answer that says what went wrong.
#[derive(Debug)]
pub(crate) struct Fail(pub u16, pub String);

impl From<String> for Fail {
    fn from(s: String) -> Fail {
        Fail(400, s)
    }
}

fn late() -> Fail {
    Fail(503, "The request took longer than the time limit. Increase it with --api-timeout (API_TIMEOUT)".into())
}

/// Counts for `/metrics`.
#[derive(Default)]
struct Counts {
    /// Requests by route and status: how many, and how long they took
    /// together, in microseconds.
    done: Mutex<BTreeMap<(String, u16), (u64, u64)>>,
    active: AtomicUsize,
}

pub struct Server {
    pub(crate) config: Config,
    web: Arc<Gate>,
    office: Arc<Gate>,
    pdf: Arc<Gate>,
    /// What web pages have loaded.
    cache: Option<Arc<Cache>>,
    auth: auth::Auth,
    counts: Counts,
    ending: AtomicBool,
    connections: AtomicUsize,
}

/// A random name (UUID, version 4).
pub(crate) fn uuid() -> String {
    let mut b = mucraft::crypt::random_bytes(16);
    b[6] = b[6] & 0x0F | 0x40;
    b[8] = b[8] & 0x3F | 0x80;
    let h: String = b.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// The time as RFC 3339 has it.
pub(crate) fn now() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let (y, mo, d, h, mi, s) = mucraft::crypt::x509::civil(t.as_secs() as i64);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{:09}Z", t.subsec_nanos())
}

impl Server {
    pub fn new(config: Config) -> Arc<Server> {
        Arc::new(Server {
            web: Gate::new("chromium", &config),
            office: Gate::new("libreoffice", &config),
            pdf: Gate::new("pdf", &config),
            cache: size(config.get("chromium-cache-limit")).map(|n| Arc::new(Cache::new(n))),
            config,
            auth: auth::Auth::default(),
            counts: Counts::default(),
            ending: AtomicBool::new(false),
            connections: AtomicUsize::new(0),
        })
    }

    /// Writes a line to the log.
    pub(crate) fn log(&self, level: &str, message: &str, fields: &[(&str, Json)]) {
        let rank = |l: &str| ["error", "warn", "info", "debug"].iter().position(|x| *x == l).unwrap_or(2);
        if rank(level) > rank(self.config.get("log-level")) {
            return;
        }
        use std::io::IsTerminal;
        let format = match self.config.get("log-format") {
            "auto" => if std::io::stderr().is_terminal() { "text" } else { "json" },
            f => f,
        };
        let prefix = self.config.get("log-fields-prefix");
        let line = if format == "text" {
            let more: String = fields.iter().map(|(k, v)| format!(" {prefix}{k}={}", v.as_str().map_or_else(|| v.to_string(), |s| s.to_string()))).collect();
            format!("{} {:<5} {message}{more}", now(), level.to_uppercase())
        } else {
            let (l, m, t) = if format == "gcp" { ("severity", "message", "time") } else { ("level", "msg", "ts") };
            let level = if format == "gcp" { level.to_uppercase().replace("WARN", "WARNING") } else { level.to_string() };
            let mut o = vec![(l.to_string(), Json::from(level)), (t.to_string(), now().into()), (m.to_string(), message.into())];
            o.extend(fields.iter().map(|(k, v)| (format!("{prefix}{k}"), v.clone())));
            Json::Obj(o).to_string()
        };
        let _ = writeln!(std::io::stderr(), "{line}");
    }

    /// Runs some work with a place at a gate, for as long as a request may
    /// take. What takes longer is told to end, and keeps its place until it
    /// does, but nobody waits for it.
    pub(crate) fn work(self: &Arc<Self>, gate: &Arc<Gate>, until: Instant, f: impl FnOnce() -> Result<Response, Fail> + Send + 'static) -> Result<Response, Fail> {
        let place = gate.enter(until)?;
        let (tell, told) = std::sync::mpsc::channel();
        let flag = stop::Flag::default();
        let mine = flag.clone();
        let made = std::thread::Builder::new().name("request".into()).stack_size(64 << 20).spawn(move || {
            let work = || stop::watched(&mine, f).unwrap_or_else(|_| Err(late()));
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|_| Err(Fail(500, "Something failed that should not".into())));
            drop(place);
            let _ = tell.send(r);
        });
        if made.is_err() {
            return Err(Fail(503, "There is no room for another request. Retry shortly".into()));
        }
        told.recv_timeout(until.saturating_duration_since(Instant::now())).unwrap_or_else(|_| {
            flag.store(true, Ordering::Relaxed);
            Err(late())
        })
    }

    /// Answers a request.
    pub fn answer(self: &Arc<Self>, q: Request, from: &str) -> Response {
        let start = Instant::now();
        let header = self.config.get("api-correlation-id-header").to_string();
        let trace = q.header(&header).filter(|t| !t.is_empty()).map_or_else(uuid, |t| t.to_string());
        self.counts.active.fetch_add(1, Ordering::Relaxed);
        let (method, path) = (q.method.clone(), q.path.clone());
        let until = start + Duration::from_secs_f64(self.config.seconds("api-timeout"));
        let (route, r) = routes::dispatch(self, q, &trace, until);
        let route = route.as_str();
        self.counts.active.fetch_sub(1, Ordering::Relaxed);
        let r = r.unwrap_or_else(|Fail(status, message)| {
            self.log(if status >= 500 { "error" } else { "warn" }, &message, &[("trace", trace.as_str().into())]);
            Response::text(status, message)
        });
        let took = start.elapsed();
        {
            let mut done = self.counts.done.lock().unwrap_or_else(|e| e.into_inner());
            let e = done.entry((route.to_string(), r.status)).or_default();
            *e = (e.0 + 1, e.1 + took.as_micros() as u64);
        }
        // Those that only ask whether all is well do not fill the log.
        let quiet = matches!(route, "/" | "/health" | "/version" | "/debug" | "/metrics");
        let fields = [
            ("trace", Json::from(trace.as_str())),
            ("remote_ip", from.into()),
            ("method", method.into()),
            ("path", path.into()),
            ("status", Json::Num(r.status as f64)),
            ("latency_ms", Json::Num((took.as_secs_f64() * 1e5).round() / 100.0)),
            ("bytes_out", r.body.len().into()),
        ];
        self.log(if quiet { "debug" } else { "info" }, "request handled", &fields);
        let r = r.with(&header, trace);
        if r.status == 401 {
            return r.with("WWW-Authenticate", auth::challenge(&self.config));
        }
        // Nobody learns the version without having signed in.
        if auth::on(&self.config) && matches!(r.status, 404 | 405) { r } else { r.with("Gotenberg-Version", routes::VERSION) }
    }

    pub(crate) fn metrics(&self) -> String {
        let mut s = String::new();
        let mut one = |name: &str, kind: &str, help: &str, lines: Vec<(String, String)>| {
            s += &format!("# HELP {name} {help}\n# TYPE {name} {kind}\n");
            lines.iter().for_each(|(l, v)| s += &format!("{name}{l} {v}\n"));
        };
        for g in [&self.web, &self.office, &self.pdf] {
            let (running, waiting) = *g.now.lock().unwrap_or_else(|e| e.into_inner());
            one(&format!("gotenberg_{}_requests_queue_size", g.name), "gauge", "Requests that wait.", vec![(String::new(), waiting.to_string())]);
            one(&format!("gotenberg_{}_requests_running", g.name), "gauge", "Requests that are worked on.", vec![(String::new(), running.to_string())]);
        }
        one("mucraft_requests_active", "gauge", "Requests that have no answer yet.", vec![(String::new(), self.counts.active.load(Ordering::Relaxed).to_string())]);
        let done = self.counts.done.lock().unwrap_or_else(|e| e.into_inner());
        let label = |r: &str, st: u16| format!("{{route=\"{r}\",status=\"{st}\"}}");
        one("mucraft_requests_total", "counter", "Requests that were answered.", done.iter().map(|((r, st), (n, _))| (label(r, *st), n.to_string())).collect());
        one("mucraft_request_duration_seconds_total", "counter", "How long the answers took together.", done.iter().map(|((r, st), (_, t))| (label(r, *st), format!("{:.6}", *t as f64 / 1e6))).collect());
        s
    }

    /// Answers what comes to a listener until a signal says to end, or
    /// [`end`](Self::end) is called.
    pub fn serve(self: &Arc<Self>, listener: TcpListener) -> std::io::Result<()> {
        listener.set_nonblocking(false)?;
        many_may_wait(&listener);
        let here = listener.local_addr()?;
        signals::watch();
        {
            // Wakes the loop below when it is time to end.
            let me = self.clone();
            std::thread::spawn(move || loop {
                if signals::ended() {
                    me.ending.store(true, Ordering::SeqCst);
                }
                if me.ending.load(Ordering::SeqCst) {
                    let mut at = here;
                    if at.ip().is_unspecified() {
                        at.set_ip(if at.is_ipv4() { std::net::Ipv4Addr::LOCALHOST.into() } else { std::net::Ipv6Addr::LOCALHOST.into() });
                    }
                    let _ = TcpStream::connect_timeout(&at, Duration::from_secs(1));
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            });
        }
        self.log("info", "server started", &[("address", here.to_string().into())]);
        for c in listener.incoming() {
            if self.ending.load(Ordering::SeqCst) {
                break;
            }
            let Ok(c) = c else { continue };
            if self.connections.load(Ordering::Relaxed) >= MOST_CONNECTIONS {
                let _ = Response::text(503, "There are too many connections. Retry shortly").write(&mut &c, false, false);
                continue;
            }
            self.connections.fetch_add(1, Ordering::Relaxed);
            let me = self.clone();
            let made = std::thread::Builder::new().stack_size(1 << 20).spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| me.talk(&c)));
                me.connections.fetch_sub(1, Ordering::Relaxed);
            });
            if made.is_err() {
                self.connections.fetch_sub(1, Ordering::Relaxed);
            }
        }
        drop(listener);
        // Requests that have begun get their time.
        let until = Instant::now() + Duration::from_secs_f64(self.config.seconds("gotenberg-graceful-shutdown-duration"));
        self.log("info", "server is ending", &[]);
        while self.counts.active.load(Ordering::Relaxed) > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Their answers are on the way.
        std::thread::sleep(Duration::from_millis(50));
        self.log("info", "server has ended", &[]);
        Ok(())
    }

    pub fn end(&self) {
        self.ending.store(true, Ordering::SeqCst);
    }

    /// The requests of one connection, one after the other.
    fn talk(self: &Arc<Self>, c: &TcpStream) {
        let from = c.peer_addr().map(|a| a.ip().to_string()).unwrap_or_default();
        let _ = c.set_nodelay(true);
        let _ = c.set_write_timeout(Some(Duration::from_secs(60)));
        let most = size(self.config.get("api-body-limit")).unwrap_or(2 << 30);
        let mut r = BufReader::with_capacity(64 << 10, c);
        loop {
            // A connection without a request is not kept for long.
            let _ = c.set_read_timeout(Some(Duration::from_secs(75)));
            // The body of a request that is turned away is not waited for.
            let mut go = |q: &Request, waits: bool| {
                let may = routes::open(self, q) || self.auth.allows(self, q).is_ok();
                if may && waits {
                    (&mut &*c).write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
                }
                Ok(may)
            };
            let q = match http::read(&mut r, most, &mut go) {
                Ok(q) => q,
                Err(Bad::Closed) => return,
                Err(Bad::Status(status, why)) => {
                    let _ = Response::text(status, why).write(&mut &*c, false, false);
                    return rest(c, &mut r);
                }
            };
            let keep = q.keep && !self.ending.load(Ordering::SeqCst);
            let head = q.method == "HEAD";
            let a = self.answer(q, &from);
            if a.write(&mut &*c, keep, head).is_err() || !keep {
                return if a.status == 401 { rest(c, &mut r) };
            }
        }
    }
}

/// The most connections at a time, and how many more may wait for one.
const MOST_CONNECTIONS: usize = 4096;

/// Makes room for connections that come at once: std lets 128 wait, and the
/// system drops the others.
#[cfg(unix)]
fn many_may_wait(l: &TcpListener) {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn listen(socket: i32, waiting: i32) -> i32;
    }
    // SAFETY: a socket that listens may be told so again, with another
    // number. If that fails the old one stays.
    unsafe { listen(l.as_raw_fd(), MOST_CONNECTIONS as i32) };
}

#[cfg(not(unix))]
fn many_may_wait(_: &TcpListener) {}

/// Reads what is still coming, or the answer would get lost.
fn rest(c: &TcpStream, r: &mut impl std::io::Read) {
    let _ = c.shutdown(std::net::Shutdown::Write);
    let _ = c.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = std::io::copy(&mut std::io::Read::take(r, 16 << 20), &mut std::io::sink());
}

/// Runs a server with these settings until it is told to end.
pub fn run(config: Config) -> std::io::Result<()> {
    let ip = config.get("api-bind-ip");
    let port: u16 = config.get("api-port").parse().unwrap_or(3000);
    let listener = if ip.is_empty() { TcpListener::bind(("::", port)).or_else(|_| TcpListener::bind(("0.0.0.0", port)))? } else { TcpListener::bind((ip, port))? };
    Server::new(config).serve(listener)
}

/// Signals that say to end.
mod signals {
    use super::{AtomicBool, Ordering};

    static ENDED: AtomicBool = AtomicBool::new(false);

    pub fn ended() -> bool {
        ENDED.load(Ordering::SeqCst)
    }

    #[cfg(unix)]
    pub fn watch() {
        extern "C" {
            fn signal(number: i32, action: usize) -> usize;
        }
        extern "C" fn note(_: i32) {
            ENDED.store(true, Ordering::SeqCst);
        }
        // SAFETY: the C library that std uses has this function; the action
        // only sets a flag, which is allowed at any time.
        unsafe {
            for n in [2, 15] {
                signal(n, note as extern "C" fn(i32) as usize);
            }
        }
    }

    #[cfg(windows)]
    pub fn watch() {
        extern "system" {
            fn SetConsoleCtrlHandler(action: extern "system" fn(u32) -> i32, add: i32) -> i32;
        }
        extern "system" fn note(_: u32) -> i32 {
            ENDED.store(true, Ordering::SeqCst);
            1
        }
        // SAFETY: a function of the system with a handler that only sets a
        // flag.
        unsafe {
            SetConsoleCtrlHandler(note, 1);
        }
    }

    #[cfg(not(any(unix, windows)))]
    pub fn watch() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use mucraft::ops::File;
    use mucraft::pdf::document::Document;
    use std::io::Read;

    fn server(args: &[&str]) -> Arc<Server> {
        let args: Vec<String> = ["--log-level", "error"].iter().chain(args).map(|s| s.to_string()).collect();
        Server::new(Config::read(&args).unwrap())
    }

    fn form(parts: &[(&str, &str)], files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = Vec::new();
        for (k, v) in parts {
            b.extend(format!("--X\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").bytes());
        }
        for (n, d) in files {
            let k = if n.ends_with(".zip") { "archives" } else { "files" };
            b.extend(format!("--X\r\nContent-Disposition: form-data; name=\"{k}\"; filename=\"{n}\"\r\n\r\n").bytes());
            b.extend(*d);
            b.extend(b"\r\n");
        }
        b.extend(b"--X--\r\n");
        b
    }

    fn post(s: &Arc<Server>, path: &str, parts: &[(&str, &str)], files: &[(&str, &[u8])]) -> Response {
        let q = Request { method: "POST".into(), path: path.into(), headers: vec![("Content-Type".into(), "multipart/form-data; boundary=X".into()), ("Gotenberg-Trace".into(), "t1".into())], body: form(parts, files), ..Request::default() };
        s.answer(q, "")
    }

    fn get(s: &Arc<Server>, method: &str, path: &str) -> Response {
        s.answer(Request { method: method.into(), path: path.into(), ..Request::default() }, "")
    }

    fn text(r: &Response) -> String {
        String::from_utf8_lossy(&r.body).into_owned()
    }

    fn pdf(r: &Response) -> Document {
        assert_eq!(r.status, 200, "{}", text(r));
        Document::from_bytes(r.body.clone()).unwrap()
    }

    const HTML: &[u8] = b"<!doctype html><title>T</title><link rel=stylesheet href=a.css><h1>One</h1><p>text</p><img src='x/p.svg'><h1>Two</h1>";

    #[test]
    fn system_routes() {
        let s = server(&["--api-root-path", "/api/", "--api-enable-debug-route"]);
        assert_eq!(get(&s, "GET", "/").status, 404);
        assert_eq!((get(&s, "GET", "/api/").status, get(&s, "GET", "/api").status, get(&s, "POST", "/api/version").status), (200, 200, 405));
        assert_eq!(text(&get(&s, "GET", "/api/version")), routes::VERSION);
        assert!(text(&get(&s, "GET", "/api/health")).starts_with("{\"status\":\"up\""));
        assert!(text(&get(&s, "GET", "/api/debug")).contains("\"api-timeout\":\"30s\""));
        assert!(text(&get(&s, "GET", "/api/metrics")).contains("mucraft_requests_total{route=\"/version\",status=\"200\"} 1"));
        let y = text(&get(&s, "GET", "/api/openapi.yaml"));
        assert!(y.contains("  /forms/pdf/stamp-text:\n") && y.contains("  /forms/chromium/convert/html:\n"));
        let r = get(&s, "GET", "/api/forms/pdf/merge");
        assert_eq!((r.status, text(&r).as_str()), (405, "The route '/api/forms/pdf/merge' does not accept the GET method. Use one of: OPTIONS, POST"));
        assert_eq!(get(&server(&[]), "GET", "/debug").status, 404);
        for bad in [&["--api-port", "x"][..], &["--nope"], &["--api-timeout", "5"], &["--chromium-max-concurrency", "0"], &["--chromium-cache-limit", "much"]] {
            assert!(Config::read(&bad.iter().map(|s| s.to_string()).collect::<Vec<_>>()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn pages_printed_and_pictured() {
        let s = server(&[]);
        let files: &[(&str, &[u8])] = &[("index.html", HTML), ("a.css", b"h1 + p { color: red } h1:last-of-type { break-before: page }"), ("p.svg", b"<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'><rect width='10' height='10' fill='blue'/></svg>"), ("footer.html", b"<p class=pageNumber style='font-size: 9px'></p>")];
        let html = "/forms/chromium/convert/html";
        let d = pdf(&post(&s, html, &[], files));
        assert_eq!((d.page_count(), d.page(0).unwrap().size(), ops_title(&d)), (2, (612.0, 792.0), "T".into()));
        assert!(!d.catalog().contains(b"Outlines"));
        assert!(mucraft::text::extract_text(&d.page(1).unwrap()).trim_end().ends_with('2'));
        let d = pdf(&post(&s, html, &[("paperSize", "a5"), ("landscape", "True"), ("nativeBookmarks", "true"), ("nativePages", "2-7"), ("marginTop", "1cm")], files));
        assert_eq!((d.page_count(), d.page(0).unwrap().size(), d.catalog().contains(b"Outlines")), (1, (595.92, 420.0), true));
        let css = [("index.html", &b"<style>@page{size:A4}</style>x"[..])];
        assert_eq!(pdf(&post(&s, html, &[("preferCssPageSize", "true")], &css)).page(0).unwrap().size(), (594.96, 841.92));
        for (k, v, want) in [("paperSize", "A9", "form field 'paperSize' is invalid (got 'A9', want A0"), ("landscape", "foo", "(got 'foo', want true or false)"), ("scale", "3", "0.1 to 2"), ("nativePages", "9", "past the last page"), ("merge", "true", "'merge' is unknown to this route; Gotenberg 9 moved it"), ("stages", "[{\"op\":\"x\"}]", "form field 'stages' is invalid: stage 0"), ("waitForExpression", "a b", "form field 'waitForExpression' is invalid (got 'a b': SyntaxError"), ("failOnConsoleMessageTypes", "[\"x\"]", "a JSON list of log")] {
            let r = post(&s, html, &[(k, v)], files);
            assert!(r.status == 400 && text(&r).contains(want), "{k}: {} {}", r.status, text(&r));
        }
        // A field that nobody knows does nothing, unless the server is strict.
        assert_eq!(post(&s, html, &[("nope", "1")], files).status, 200);
        let r = post(&server(&["--api-strict-fields"]), html, &[("nope", "1")], files);
        assert!(r.status == 400 && text(&r).contains("'nope' is unknown to this route"));
        assert_eq!(post(&s, html, &[("failOnResourceLoadingFailed", "true")], &files[..1]).status, 409);
        assert_eq!(post(&s, html, &[("waitForSelector", "#never")], files).status, 503);
        assert_eq!(post(&s, html, &[], &files[1..]).status, 400);
        // Its scripts.
        let page = b"<p id=p></p><script>setTimeout(async () => { p.textContent = 'made ' + (await (await fetch('n.txt')).text()); window.ready = true; console.error('odd'); no() }, 4000)</script>";
        let made: &[(&str, &[u8])] = &[("index.html", page), ("n.txt", b"later")];
        for (k, v, status, want) in [("landscape", "true", 200, ""), ("waitDelay", "5s", 200, "made later"), ("waitForExpression", "window.ready", 200, "made later"), ("waitForExpression", "window.never", 503, "waitForExpression"), ("waitForWindowStatus", "x", 503, "waitForWindowStatus")] {
            let r = post(&s, html, &[(k, v)], made);
            let t = if status == 200 { mucraft::text::extract_text(&pdf(&r).page(0).unwrap()) } else { text(&r) };
            assert!(r.status == status && (if want.is_empty() { t.trim().is_empty() } else { t.contains(want) }), "{k}: {} {t}", r.status);
        }
        for (k, v, want) in [("failOnConsoleExceptions", "true", "ReferenceError: no is not defined"), ("failOnConsoleMessageTypes", "[\"error\"]", "error: odd")] {
            let r = post(&s, html, &[("waitDelay", "5s"), (k, v)], made);
            assert!(r.status == 409 && text(&r).contains(want), "{k}: {} {}", r.status, text(&r));
        }
        // Stages after it, with a file that they name.
        let stages = r#"[{"op":"stamp-pdf","source":"s.pdf"},{"op":"select","pages":"1"}]"#;
        let mut more = files.to_vec();
        let stamp = post(&s, html, &[], &[("index.html", b"<p>STAMP</p>")]).body;
        more.push(("s.pdf", &stamp));
        let d = pdf(&post(&s, html, &[("stages", stages)], &more));
        assert!(d.page_count() == 1 && mucraft::text::extract_text(&d.page(0).unwrap()).contains("STAMP"));

        let r = post(&s, "/forms/chromium/convert/markdown", &[], &[("index.html", b"<body>{{ toHTML \"a.md\" }}</body>"), ("a.md", "# Сарлавҳа\n<script>x</script>\n\n**b**".as_bytes())]);
        let t = mucraft::text::extract_text(&pdf(&r).page(0).unwrap());
        assert!(t.contains("Сарлавҳа") && !t.contains("script"), "{t}");
        let r = post(&s, "/forms/chromium/convert/markdown", &[], &[("index.html", b"{{ toHTML \"b.md\" }}")]);
        assert!(r.status == 400 && text(&r).contains("b.md"));

        let shot = "/forms/chromium/screenshot/html";
        let size = |r: Response| {
            assert_eq!(r.status, 200, "{}", text(&r));
            let p = mucraft::codec::png::decode_png(&r.body).unwrap();
            (p.width, p.height)
        };
        assert_eq!(size(post(&s, shot, &[], files)), (800, 600));
        assert_eq!(size(post(&s, shot, &[("width", "300"), ("height", "20"), ("clip", "true"), ("deviceScaleFactor", "2")], files)), (600, 40));
        assert!(size(post(&s, shot, &[("height", "20")], files)).1 > 100);
        assert_eq!(size(post(&s, shot, &[("selector", "img")], files)), (10, 10));
        assert!(post(&s, shot, &[("format", "jpeg")], files).body.starts_with(&[0xFF, 0xD8]) && post(&s, shot, &[("format", "webp")], files).body.starts_with(b"RIFF"));
        assert_eq!(post(&s, shot, &[("selector", ".none")], files).status, 400);
    }

    /// A small site: what it answers to a path, and the requests it got.
    fn site(answer: fn(&Request) -> Response) -> (String, Arc<Mutex<Vec<Request>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let got: Arc<Mutex<Vec<Request>>> = Arc::default();
        let log = got.clone();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let (c, log) = (c.unwrap(), log.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(&c);
                    while let Ok(q) = http::read(&mut r, 1 << 30, &mut |_, _| Ok(true)) {
                        let a = answer(&q);
                        log.lock().unwrap().push(q);
                        a.write(&mut &c, true, false).unwrap();
                    }
                });
            }
        });
        (at, got)
    }

    fn shop(q: &Request) -> Response {
        let html = "text/html; charset=windows-1251";
        match q.path.as_str() {
            "/page" => Response::new(302, "text/plain", "").with("Location", "/dir/page.html?x=1").with("Set-Cookie", "seen=1; Path=/"),
            "/dir/page.html" => Response::new(200, html, b"<title>\xD1\xE0\xE9\xF2</title><link rel=stylesheet href=/s.css?v=2><p>\xCF\xF0\xE8\xE2\xE5\xF2</p><img src=../p.svg><img src=gone.png><a href=next.html>on</a><a href='#p2'>here</a><h2 id=p2>two</h2>".to_vec()),
            "/s.css" => Response::new(200, "text/css", "@import 'more/t.css'; h2 { break-before: page }"),
            "/more/t.css" => Response::new(200, "text/css", "h2 { background: url(u.svg) }"),
            "/p.svg" | "/more/u.svg" => Response::new(200, "image/svg+xml", "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'><rect width='10' height='10' fill='blue'/></svg>"),
            "/plain" => Response::new(200, "text/plain", "a <b> c"),
            "/zip" => Response::new(200, "application/zip", "PK"),
            "/named" => Response::new(200, "application/x", "from a site").with("Content-Disposition", "attachment; filename=\"dir/named.txt\""),
            "/files/b.txt" => Response::new(200, "text/plain", "by its path"),
            "/500" => Response::text(500, "broken"),
            _ => Response::text(404, "none"),
        }
    }

    fn send(s: &Arc<Server>, path: &str, headers: &[(&str, &str)], parts: &[(&str, &str)]) -> Response {
        let kind = ("Content-Type", "multipart/form-data; boundary=X");
        let headers = [kind, ("Gotenberg-Trace", "t1")].iter().chain(headers).map(|h| (h.0.to_string(), h.1.to_string())).collect();
        s.answer(Request { method: "POST".into(), path: path.into(), headers, body: form(parts, &[("index.html", HTML)]), ..Request::default() }, "")
    }

    /// Takes what comes, but for the paths that say otherwise.
    fn taker(q: &Request) -> Response {
        match q.path.as_str() {
            "/500" => Response::text(500, "broken"),
            "/404" => Response::text(404, "none"),
            "/bucket/no.pdf" => Response::new(403, "application/xml", "<Error><Code>AccessDenied</Code></Error>"),
            _ => Response::text(200, ""),
        }
    }

    #[test]
    fn results_sent_to_webhooks() {
        let (at, got) = site(taker);
        let html = "/forms/chromium/convert/html";
        let quick = ["--webhook-retry-min-wait", "1ms", "--webhook-max-retry", "2"];
        let s = server(&quick);
        let sync = server(&[&quick[..], &["--webhook-enable-sync-mode"]].concat());
        let events = format!("{at}/events");
        let call = |s: &Arc<Server>, to: &str, parts: &[(&str, &str)]| {
            got.lock().unwrap().clear();
            let more = [("Gotenberg-Webhook-Url", to), ("Gotenberg-Webhook-Events-Url", events.as_str()), ("Gotenberg-Webhook-Method", "put"), ("Gotenberg-Webhook-Extra-Http-Headers", r#"{"X-Key":"1"}"#), ("Gotenberg-Output-Filename", "result")];
            let r = send(s, html, &more, parts);
            assert_eq!((r.status, r.body.len()), (204, 0), "{}", text(&r));
            for _ in 0..500 {
                if got.lock().unwrap().iter().any(|q| q.path == "/events") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let mut sent = std::mem::take(&mut *got.lock().unwrap());
            let last = sent.pop().unwrap();
            assert_eq!((last.method.as_str(), last.header("Content-Type"), last.header("X-Key"), last.header("Gotenberg-Trace")), ("POST", Some("application/json"), Some("1"), Some("t1")));
            (sent, String::from_utf8(last.body).unwrap())
        };
        for s in [&s, &sync] {
            let (sent, event) = call(s, &format!("{at}/upload?x=1"), &[]);
            assert_eq!(sent.len(), 1);
            let q = &sent[0];
            assert_eq!((q.method.as_str(), q.path.as_str(), q.query.as_str(), q.header("Content-Type"), q.header("Content-Disposition"), q.header("X-Key")), ("PUT", "/upload", "x=1", Some("application/pdf"), Some("attachment; filename=\"result.pdf\""), Some("1")));
            assert!(q.body.starts_with(b"%PDF") && q.header("Gotenberg-Version").is_some());
            assert!(event.starts_with(r#"{"event":"webhook.success","correlationId":"t1","timestamp":"2"#), "{event}");
        }
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        for (to, parts, tries, want) in [
            (format!("{at}/upload"), &[("paperSize", "A9")][..], 0, r#""error":{"status":400,"message":"Invalid form data: form field 'paperSize' is invalid (got 'A9'"#),
            (format!("{at}/500"), &[], 3, "The webhook URL answered 500 Internal Server Error after 3 attempts"),
            (format!("{at}/404"), &[], 1, "The webhook URL answered 404 Not Found after 1 attempt\""),
            (format!("http://127.0.0.1:{port}/"), &[], 0, "The webhook URL could not be reached after 3 attempts: the connection was refused"),
        ] {
            let (sent, event) = call(&s, &to, parts);
            assert!(sent.len() == tries && event.contains("webhook.error") && event.contains(want), "{} {event}", sent.len());
        }

        let (url, on) = ("Gotenberg-Webhook-Url", "Gotenberg-Webhook-Events-Url");
        let upload = format!("{at}/upload");
        let both = [(url, upload.as_str()), (on, events.as_str())];
        let shut = server(&["--webhook-deny-private-ips"]);
        let off = server(&["--webhook-disable"]);
        for (s, path, headers, status, want) in [
            (&s, html, &both[..1], 400, "The 'Gotenberg-Webhook-Events-Url' header is required with 'Gotenberg-Webhook-Url'"),
            (&s, html, &both[1..], 400, "The 'Gotenberg-Webhook-Url' header is required with 'Gotenberg-Webhook-Events-Url'"),
            (&s, html, &[(url, "x.com"), both[1]], 400, "Invalid 'Gotenberg-Webhook-Url' header: want an absolute URL with an http or https scheme and a host, such as https://example.com/upload"),
            (&s, html, &[both[0], (on, "http://nope.invalid/")], 400, "Invalid 'Gotenberg-Webhook-Events-Url' header: the host 'nope.invalid' does not resolve"),
            (&s, html, &[both[0], both[1], ("Gotenberg-Webhook-Method", "GET")], 400, "want POST, PUT or PATCH"),
            (&s, html, &[both[0], both[1], ("Gotenberg-Webhook-Extra-Http-Headers", "[]")], 400, "want a JSON object"),
            (&s, "/forms/pdf/info", &both, 400, "answers directly"),
            (&shut, html, &both, 403, "Forbidden"),
            (&off, html, &both, 400, "disabled on this instance"),
        ] {
            let r = send(s, path, headers, &[]);
            assert!(r.status == status && text(&r).contains(want), "{want}: {} {}", r.status, text(&r));
        }
    }

    #[test]
    fn results_put_into_a_bucket() {
        let (at, got) = site(taker);
        let mut c = Config::default();
        for (k, v) in [("log-level", "error"), ("s3-bucket", "bucket"), ("s3-endpoint", at.as_str())] {
            c.set(k, v);
        }
        assert!(c.check().unwrap_err().contains("AWS_ACCESS_KEY_ID"));
        c.1 .0.extend(HIDDEN.map(|n| (n, format!("{n}-value"))));
        c.check().unwrap();
        assert!(!format!("{c:?}").contains("-value"));
        let s = Server::new(c);
        let put = |s: &Arc<Server>, key: &str| send(s, "/forms/chromium/screenshot/html", &[("MuCraft-Bucket-Key", key), ("Gotenberg-Output-Filename", "shot")], &[]);
        for (key, path, named) in [("a b/ж.png", "/bucket/a b/ж.png", "a b/ж.png"), ("/dir/", "/bucket/dir/shot.png", "dir/shot.png")] {
            let r = put(&s, key);
            assert_eq!((r.status, r.headers.iter().find(|h| h.0 == "MuCraft-Bucket-Key").map(|h| h.1.as_str())), (204, Some(named)), "{}", text(&r));
            let q = got.lock().unwrap().pop().unwrap();
            assert_eq!((q.method.as_str(), http::unescape(&q.path).as_str(), q.header("Content-Type"), q.header("x-amz-security-token")), ("PUT", path, Some("image/png"), Some("AWS_SESSION_TOKEN-value")));
            let sign = q.header("Authorization").unwrap();
            assert!(sign.starts_with("AWS4-HMAC-SHA256 Credential=AWS_ACCESS_KEY_ID-value/2") && sign.contains("/us-east-1/s3/aws4_request, SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date;x-amz-security-token, Signature="), "{sign}");
        }
        for (s, key, status, want) in [(&s, "no.pdf", 502, "The bucket answered 403 Forbidden: AccessDenied"), (&s, "../x", 400, "want a name"), (&s, "", 400, "want a name"), (&server(&[]), "a.pdf", 400, "this server has no bucket")] {
            let r = put(s, key);
            assert!(r.status == status && text(&r).contains(want), "{key}: {} {}", r.status, text(&r));
        }
    }

    #[test]
    fn pages_at_addresses() {
        let s = server(&["--api-timeout", "5s"]);
        let (at, got) = site(shop);
        let url = |p: &str| format!("{at}{p}");
        let print = "/forms/chromium/convert/url";
        let page = url("/page");
        let r = post(&s, print, &[("url", &page), ("cookies", r#"[{"name":"a","value":"b","domain":"127.0.0.1"},{"name":"c","value":"d","domain":"other.example"}]"#), ("extraHttpHeaders", r#"{"X-All":"1","X-Css":"2;scope=\\.css(\\?|$)"}"#), ("userAgent", "me")], &[("footer.html", b"<p class=url style='font-size: 9px'></p>")]);
        let d = pdf(&r);
        let text = |n: usize| mucraft::text::extract_text(&d.page(n).unwrap());
        assert_eq!((d.page_count(), ops_title(&d).as_str()), (2, "Сайт"));
        assert!(text(0).contains("Привет") && text(1).contains("two") && text(1).contains(&url("/dir/page.html?x=1")), "{}", text(1));
        let first = d.page(0).unwrap();
        let links: Vec<String> = d.dict_get(first.dict(), b"Annots").as_array().unwrap().iter().map(|a| format!("{:?}", d.resolve(a))).collect();
        assert!(links.len() == 2 && links[0].contains("next.html") && links[1].contains("Dest"), "{links:?}");
        {
            let got = got.lock().unwrap();
            let one = |p: &str| {
                let all: Vec<&Request> = got.iter().filter(|q| q.path == p).collect();
                assert_eq!(all.len(), 1, "{p} is loaded once");
                all[0]
            };
            assert_eq!((one("/page").header("Cookie"), one("/s.css").header("Cookie"), one("/s.css").query.as_str()), (Some("a=b"), Some("a=b; seen=1"), "v=2"));
            assert_eq!((one("/more/t.css").header("X-Css"), one("/p.svg").header("X-Css"), one("/p.svg").header("x-all")), (Some("2"), None, Some("1")));
            assert_eq!((one("/more/u.svg").header("User-Agent"), one("/dir/gone.png").method.as_str()), (Some("me"), "GET"));
        }
        let shot = post(&s, "/forms/chromium/screenshot/url", &[("url", &url("/p.svg")), ("width", "20"), ("height", "20"), ("clip", "true")], &[]);
        let p = mucraft::codec::png::decode_png(&shot.body).unwrap();
        assert_eq!((p.width, p.height), (20, 20));
        assert!(mucraft::text::extract_text(&pdf(&post(&s, print, &[("url", &url("/plain"))], &[])).page(0).unwrap()).contains("a <b> c"));
        // Files of the form next to those of a site.
        let html = format!("<link rel=stylesheet href='{at}/s.css'><img src=x.svg><h2>one</h2><h2>two</h2>");
        assert_eq!(pdf(&post(&s, "/forms/chromium/convert/html", &[], &[("index.html", html.as_bytes())])).page_count(), 3);

        let nobody = format!("[\"{}\"]", at.rsplit_once(':').unwrap().0.trim_start_matches("http://"));
        for (path, fields, status, want) in [
            ("", &[][..], 400, "form field 'url' is required"),
            ("file:///etc/passwd", &[], 400, "'url' is invalid (got 'file:///etc/passwd', want an absolute URL with an http or https scheme and a host, such as https://example.com)"),
            ("http://nope.invalid/", &[], 400, "form field 'url' is invalid: the host 'nope.invalid' does not resolve"),
            ("http://127.0.0.1:1/", &[], 400, "the connection was refused"),
            ("/zip", &[], 400, "it is no web page but application/zip"),
            ("/none", &[], 409, "Invalid HTTP status code from the main page: 404 Not Found"),
            ("/none", &[("failOnHttpStatusCodes", "[500]")], 200, ""),
            ("/500", &[("failOnHttpStatusCodes", "[599]")], 409, "500 Internal Server Error"),
            ("/page", &[("failOnHttpStatusCodes", "[1]")], 400, "want a JSON list of statuses"),
            ("/page", &[("failOnResourceHttpStatusCodes", "[499]")], 409, "from resources: http://127.0.0.1"),
            ("/page", &[("failOnResourceHttpStatusCodes", "[499]"), ("ignoreResourceHttpStatusDomains", &nobody)], 200, ""),
            ("/page", &[("failOnResourceLoadingFailed", "true")], 200, ""),
            ("/page", &[("cookies", "[{\"name\":\"a\"}]")], 400, "cookie 0: \"value\" is required"),
            ("/page", &[("extraHttpHeaders", "{\"a\":\"b;scope=(\"}")], 400, "the scope of 'a'"),
        ] {
            let u = if path.starts_with('/') { url(path) } else { path.to_string() };
            let r = post(&s, print, &[&[("url", u.as_str())], fields].concat(), &[]);
            assert!(r.status == status && (status == 200 || text_of(&r).contains(want)), "{path} {fields:?}: {} {}", r.status, text_of(&r));
        }
        let lost = b"<img src=http://127.0.0.1:1/x.png><p>x";
        let html = "/forms/chromium/convert/html";
        assert_eq!(post(&s, html, &[("failOnResourceLoadingFailed", "true")], &[("index.html", lost)]).status, 409);
        assert_eq!(post(&s, html, &[("failOnResourceLoadingFailed", "true"), ("ignoreResourceLoadingFailedDomains", "[\"127.0.0.1\"]")], &[("index.html", lost)]).status, 200);

        // What may not be reached.
        let shut = server(&["--chromium-deny-private-ips", "--chromium-allow-list=^http://127\\.0\\.0\\.1:\\d+/(p|s|more),\"^x{1,2}\""]);
        assert_eq!(shut.config.list("chromium-allow-list").len(), 2);
        let r = post(&shut, print, &[("url", &page), ("failOnResourceLoadingFailed", "true")], &[]);
        assert!(r.status == 403 && text_of(&r) == load::FORBIDDEN, "the address it points on to is not on the list");
        assert_eq!(post(&shut, print, &[("url", &url("/plain"))], &[]).status, 200);
        let shut = server(&["--chromium-deny-private-ips"]);
        assert_eq!(post(&shut, print, &[("url", &page)], &[]).status, 403);
        assert_eq!(post(&shut, html, &[("failOnResourceLoadingFailed", "true")], &[("index.html", format!("<img src={at}/p.svg>").as_bytes())]).status, 409);
    }

    #[test]
    fn files_downloaded_first() {
        let s = server(&["--api-timeout", "20s", "--api-download-from-max-entries", "3", "--api-download-from-max-retry", "1"]);
        let (at, got) = site(shop);
        let office = "/forms/libreoffice/convert";
        let from = format!(r#"[{{"url":"{at}/named","extraHttpHeaders":{{"Authorization":"Bearer x"}}}},{{"url":"{at}/files/b.txt?q"}},{{"url":"{at}/plain","filename":"../a.txt"}}]"#);
        let r = post(&s, office, &[("downloadFrom", &from), ("stages", r#"[{"op":"merge"}]"#)], &[]);
        let d = pdf(&r);
        let all: Vec<String> = (0..d.page_count()).map(|i| mucraft::text::extract_text(&d.page(i).unwrap()).trim().to_string()).collect();
        assert_eq!(all, ["a <b> c", "by its path", "from a site"]);
        assert_eq!(got.lock().unwrap().iter().find(|q| q.path == "/named").unwrap().header("Authorization"), Some("Bearer x"));
        for (from, status, want) in [
            (format!("[{{\"url\":\"{at}/named\"}},{{\"url\":\"/x\"}}]"), 400, "'downloadFrom' entry 1 is invalid (want an absolute URL with an http or https scheme and a host, such as https://example.com/file.pdf)"),
            (format!("[{{\"url\":\"{at}/zip\"}}]"), 400, "nothing names the file"),
            (format!("[{{\"url\":\"{at}/none\"}}]"), 400, "the server answered 404 Not Found"),
            ("[{\"url\":\"http://nope.invalid/a.txt\"}]".into(), 400, "entry 0 is invalid (the host 'nope.invalid' does not resolve)"),
            ("[1,2,3,4]".into(), 400, "at most 3"),
            ("{}".into(), 400, "a JSON list"),
        ] {
            let r = post(&s, office, &[("downloadFrom", &from)], &[]);
            assert!(r.status == status && text(&r).contains(want), "{from}: {} {}", r.status, text(&r));
        }
        let before = got.lock().unwrap().len();
        assert_eq!(post(&s, office, &[("downloadFrom", &format!("[{{\"url\":\"{at}/500\"}}]"))], &[]).status, 400);
        assert_eq!(got.lock().unwrap().len() - before, 2, "it is tried again");
        let from = format!("[{{\"url\":\"{at}/named\"}}]");
        assert_eq!(post(&server(&["--api-disable-download-from"]), office, &[("downloadFrom", &from)], &[]).status, 400);
        assert_eq!(post(&server(&["--api-download-from-deny-list", "/named$"]), office, &[("downloadFrom", &from)], &[]).status, 403);
    }

    fn text_of(r: &Response) -> String {
        if r.body.starts_with(b"%PDF") { "a PDF file".into() } else { text(r) }
    }

    /// A PDF file of pages that are 100, 101, 102... wide, each with a text, a
    /// bookmark and a form field.
    fn sample(pages: usize) -> Vec<u8> {
        let mut s = String::from("%PDF-1.7\n");
        let mut put = |n: usize, o: String| s += &format!("{n} 0 obj\n{o}\nendobj\n");
        let refs = |from: usize| (0..pages).map(|i| format!("{} 0 R", from + i)).collect::<Vec<_>>().join(" ");
        put(1, format!("<< /Type /Catalog /Pages 2 0 R /Outlines 3 0 R /AcroForm << /Fields [{}] >> >>", refs(300)));
        put(2, format!("<< /Type /Pages /Kids [{}] /Count {pages} >>", refs(100)));
        put(3, format!("<< /First 200 0 R /Last {} 0 R /Count {pages} >>", 199 + pages));
        put(4, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
        for i in 0..pages {
            put(100 + i, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} 200] /Resources << /Font << /F 4 0 R >> >> /Contents {} 0 R /Annots [{} 0 R] >>", 100 + i, 400 + i, 300 + i));
            let link = |j: usize, k: &str| if j < pages && j != i { format!("/{k} {} 0 R", 200 + j) } else { String::new() };
            put(200 + i, format!("<< /Title (Page {i}) /Parent 3 0 R /Dest [{} 0 R /Fit] {} {} >>", 100 + i, link(i.wrapping_sub(1), "Prev"), link(i + 1, "Next")));
            put(300 + i, format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (field{i}) /V (v{i}) /Rect [10 10 60 30] /P {} 0 R >>", 100 + i));
            let c = format!("BT /F 12 Tf 10 100 Td (page {i}) Tj ET");
            put(400 + i, format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len()));
        }
        s += "trailer << /Root 1 0 R /Size 500 >>\n";
        s.into_bytes()
    }

    fn ops_title(d: &Document) -> String {
        d.info_string("Title").unwrap_or_default()
    }

    #[test]
    fn files_and_documents() {
        let s = server(&[]);
        let data = sample(3);
        let one = post(&s, "/forms/pdf/select", &[("pages", "2,1")], &[("b.pdf", &data)]);
        assert_eq!(pdf(&one).page_count(), 2);
        let head = |r: &Response, n: &str| r.headers.iter().find(|h| h.0 == n).map(|h| h.1.clone()).unwrap_or_default();
        assert_eq!((head(&one, "Content-Disposition").as_str(), head(&one, "Gotenberg-Trace").as_str()), ("attachment; filename=\"b.pdf\"", "t1"));
        let r = post(&s, "/forms/pdf/pipe", &[("stages", r#"[{"op":"split","every":2}]"#)], &[("b.pdf", &data)]);
        assert!(r.body.starts_with(b"PK") && head(&r, "Content-Type") == "application/zip");
        // Several files, in the order of their names; one in a ZIP file.
        let mut z = mucraft::formats::zip::ZipWriter::new();
        z.add("dir/2.pdf", &one.body, true);
        let zip = z.finish();
        assert_eq!(pdf(&post(&s, "/forms/pdf/merge", &[], &[("10.pdf", &data), ("a.zip", &zip)])).page_count(), 5);
        let r = post(&s, "/forms/pdf/info", &[], &[("b.pdf", &data), ("2.pdf", &one.body)]);
        assert_eq!(text(&r), r#"{"2.pdf":{"pages":2,"version":"1.7","encrypted":false,"tagged":false,"linearized":false,"formFields":true,"signed":false},"b.pdf":{"pages":3,"version":"1.7","encrypted":false,"tagged":false,"linearized":false,"formFields":true,"signed":false}}"#);
        assert_eq!(text(&post(&s, "/forms/pdf/form", &[("pages", "2")], &[("b.pdf", &data)])), r#"{"b.pdf":[{"name":"field1","type":"text","value":"v1","pages":[2]}]}"#);
        assert!(text(&post(&s, "/forms/pdf/bookmarks", &[], &[("b.pdf", &data)])).contains(r#"{"title":"Page 2","pageNumber":3}"#));
        // What MuPDF's tools do.
        assert!(text(&post(&s, "/forms/pdf/pages", &[], &[("b.pdf", &data)])).starts_with(r#"{"b.pdf":[{"page":1,"#));
        assert_eq!(text(&post(&s, "/forms/pdf/signatures", &[], &[("b.pdf", &data)])), r#"{"b.pdf":[]}"#);
        let shown = post(&s, "/forms/pdf/show", &[("what", "trailer")], &[("b.pdf", &data)]);
        assert!(shown.status == 200 && text(&shown).contains("/Root"), "{}", text(&shown));
        assert_eq!(pdf(&post(&s, "/forms/pdf/poster", &[("across", "2"), ("down", "1")], &[("b.pdf", &data)])).page_count(), 6);
        let svg = post(&s, "/forms/pdf/render", &[("format", "svg"), ("pages", "1")], &[("b.pdf", &data)]);
        assert!(svg.status == 200 && text(&svg).contains("<svg"), "{}", head(&svg, "Content-Type"));
        for (path, fields, status, want) in [
            ("/forms/pdf/rotate", &[("angle", "x")][..], 400, "angle"),
            ("/forms/pdf/rotate", &[("angle", "45")], 400, "Stage 'rotate' failed on 'b.pdf': \"angle\" must be a multiple of 90"),
            ("/forms/pdf/rotate", &[("angel", "90")], 400, "angle"),
            ("/forms/pdf/nope", &[], 404, "does not exist"),
            ("/forms/pdf/pipe", &[], 400, "'stages' is required"),
        ] {
            let r = post(&s, path, fields, &[("b.pdf", &data)]);
            assert!(r.status == status && text(&r).contains(want), "{path}: {} {}", r.status, text(&r));
        }
        assert!(text(&post(&s, "/forms/pdf/info", &[], &[("b.pdf", b"no pdf")])).contains("Stage 'info' failed on 'b.pdf'"));

        let office = "/forms/libreoffice/convert";
        let r = post(&s, office, &[("magnification", "zoom"), ("zoom", "50"), ("nativeWatermarkText", "WM"), ("addOriginalDocumentAsStream", "true")], &[("t.txt", b"hello")]);
        let d = pdf(&r);
        assert!(head(&r, "Content-Disposition").contains("t.txt.pdf") && d.catalog().contains(b"OpenAction"));
        assert!(mucraft::text::extract_text(&d.page(0).unwrap()).contains("WM") && mucraft::pdf::files::list(&d).len() == 1);
        assert_eq!(pdf(&post(&s, office, &[("stages", r#"[{"op":"merge"}]"#), ("paperSize", "A5")], &[("a.txt", b"1"), ("b.csv", b"1,2"), ("c.bin", b"")])).page_count(), 2);
        assert_eq!(post(&s, office, &[], &[("c.bin", b"1")]).status, 400);
        let _ = File::new("", *b"");
    }

    #[test]
    fn over_the_wire() {
        let s = server(&["--api-timeout", "200ms", "--pdf-max-concurrency", "1", "--pdf-max-queue-size", "1"]);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        let me = s.clone();
        let running = std::thread::spawn(move || me.serve(l));
        let mut c = TcpStream::connect(at).unwrap();
        // Two requests on one connection, the second one in chunks.
        c.write_all(b"GET /version HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let body = form(&[], &[("a.pdf", &sample(1))]);
        c.write_all(format!("POST /forms/pdf/info HTTP/1.1\r\nContent-Type: multipart/form-data; boundary=X\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n", body.len()).as_bytes()).unwrap();
        c.write_all(&body).unwrap();
        c.write_all(b"\r\n0\r\n\r\n").unwrap();
        let mut all = String::new();
        c.read_to_string(&mut all).unwrap();
        assert!(all.contains(&format!("\r\n\r\n{}HTTP/1.1 200", routes::VERSION)) && all.ends_with("\"signed\":false}}"), "{all}");
        // A place is taken: one waits until its time is over, the next is
        // sent away.
        let place = s.pdf.enter(Instant::now()).unwrap();
        let me = s.clone();
        let waits = std::thread::spawn(move || post(&me, "/forms/pdf/info", &[], &[]).status);
        while s.pdf.now.lock().unwrap().1 == 0 {
            std::thread::yield_now();
        }
        assert_eq!(post(&s, "/forms/pdf/info", &[], &[]).status, 429);
        assert_eq!(waits.join().unwrap(), 503);
        drop(place);
        assert_eq!(post(&s, "/forms/pdf/info", &[], &[]).status, 400);
        // Work that takes too long ends, and its place is free again.
        let late = s.work(&s.pdf, Instant::now() + Duration::from_millis(50), || loop {
            stop::check();
        });
        assert_eq!(late.err().unwrap().0, 503);
        drop(s.pdf.enter(Instant::now() + Duration::from_secs(20)).unwrap());
        s.end();
        running.join().unwrap().unwrap();
        assert!(TcpStream::connect(at).is_err());
    }
}
