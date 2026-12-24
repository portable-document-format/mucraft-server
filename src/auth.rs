//! Who may use the server: those with a name and a word (Basic, RFC 7617),
//! or with a token of an OpenID provider (RFC 7519).

use super::http::Request;
use super::load::{address, FORBIDDEN};
use super::{Config, Fail, Server};
use mucraft::crypt::bigint::BigUint;
use mucraft::crypt::ec::{p256, p384, p521};
use mucraft::crypt::hash::HashAlg;
use mucraft::crypt::rsa::{digest_info_prefix, verify_pkcs1, verify_pss};
use mucraft::crypt::x509::{self, PublicKey};
use mucraft::util::base64_decode;
use mucraft::util::json::Json;
use mucraft::util::net::{Loader, Trouble, Url};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where the environment has the name and the word.
pub const BASIC: [&str; 2] = ["GOTENBERG_API_BASIC_AUTH_USERNAME", "GOTENBERG_API_BASIC_AUTH_PASSWORD"];

/// How long the keys of a provider are used, and how long it is left alone
/// after it was asked.
const FRESH: Duration = Duration::from_secs(3600);
const REST: Duration = Duration::from_secs(10);

/// A key of a provider.
#[derive(Clone)]
struct Key {
    id: Option<String>,
    alg: Option<String>,
    key: PublicKey,
}

#[derive(Default)]
struct Ring {
    keys: Arc<Vec<Key>>,
    got: Option<Instant>,
    asked: Option<Instant>,
}

#[derive(Default)]
pub struct Auth(Mutex<Ring>);

/// Whether requests need to say who they are from.
pub fn on(c: &Config) -> bool {
    c.on("api-enable-basic-auth") || c.on("api-enable-oidc-auth")
}

/// What an answer 401 asks for.
pub fn challenge(c: &Config) -> &'static str {
    if c.on("api-enable-oidc-auth") { "Bearer" } else { "Basic realm=\"MuCraft\", charset=\"UTF-8\"" }
}

/// Whether the settings go together.
pub fn check(c: &Config) -> Result<(), String> {
    let (basic, oidc) = (c.on("api-enable-basic-auth"), c.on("api-enable-oidc-auth"));
    if basic && oidc {
        return Err("--api-enable-basic-auth and --api-enable-oidc-auth cannot be on together".into());
    }
    if basic && BASIC.iter().any(|n| c.hidden(n).is_empty()) {
        return Err(format!("--api-enable-basic-auth needs {} and {} in the environment", BASIC[0], BASIC[1]));
    }
    if oidc {
        for n in ["api-oidc-issuer", "api-oidc-audience"] {
            if c.get(n).is_empty() {
                return Err(format!("--api-enable-oidc-auth needs --{n}"));
            }
        }
        for n in ["api-oidc-issuer", "api-oidc-jwks-url"] {
            if !c.get(n).is_empty() {
                address(c.get(n), "https://tenant.example.com/").map_err(|w| format!("--{n}: {w}"))?;
            }
        }
    }
    Ok(())
}

/// Whether two texts are the same, in a time that does not tell where they
/// differ.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (HashAlg::Sha256.digest(&[a.as_bytes()]), HashAlg::Sha256.digest(&[b.as_bytes()]));
    std::hint::black_box(a.iter().zip(&b).fold(0, |d, (a, b)| d | (a ^ b))) == 0
}

impl Auth {
    /// Whether a request may be answered.
    pub fn allows(&self, s: &Server, q: &Request) -> Result<(), Fail> {
        let c = &s.config;
        if !on(c) {
            return Ok(());
        }
        let wrong = |why: &str| {
            s.log("debug", &format!("not signed in: {why}"), &[]);
            Fail(401, "Unauthorized: the credentials are missing or wrong".into())
        };
        let (scheme, rest) = q.header("Authorization").and_then(|h| h.trim().split_once(' ')).ok_or_else(|| wrong("no credentials"))?;
        if c.on("api-enable-basic-auth") {
            let given = String::from_utf8(base64_decode(rest)).unwrap_or_default();
            let (name, word) = given.split_once(':').unwrap_or_default();
            // Both are looked at, whatever the first says.
            let right = same(name, c.hidden(BASIC[0])) & same(word, c.hidden(BASIC[1]));
            return if scheme.eq_ignore_ascii_case("basic") && right { Ok(()) } else { Err(wrong("another name or word")) };
        }
        if !scheme.eq_ignore_ascii_case("bearer") {
            return Err(wrong("no bearer token"));
        }
        let token = Token::read(rest.trim()).map_err(|w| wrong(&w))?;
        let ask = |new: bool| self.keys(c, new).map_err(|w| {
            s.log("error", &format!("the keys of the OpenID provider cannot be read: {w}"), &[]);
            Fail(503, "The keys of the OpenID provider cannot be read. Retry shortly".into())
        });
        let old = ask(false)?;
        if !token.signed(&old) {
            // The provider may have a new key.
            let new = ask(true)?;
            if Arc::ptr_eq(&old, &new) || !token.signed(&new) {
                return Err(wrong("no key of the provider made the signature"));
            }
        }
        token.claims(c.get("api-oidc-issuer"), c.get("api-oidc-audience"), x509::now()).map_err(|w| wrong(&w))
    }

    /// The keys of the provider; `new` when those that are known do not do.
    fn keys(&self, c: &Config, new: bool) -> Result<Arc<Vec<Key>>, String> {
        let mut r = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let within = |t: Option<Instant>, d: Duration| t.is_some_and(|t| t.elapsed() < d);
        if within(r.got, FRESH) && !new || within(r.asked, REST) {
            return if r.got.is_some() { Ok(r.keys.clone()) } else { Err("it was asked a moment ago".into()) };
        }
        r.asked = Some(Instant::now());
        match load(c) {
            Ok(k) => (r.keys, r.got) = (Arc::new(k), Some(Instant::now())),
            Err(e) if r.got.is_none() => return Err(e),
            Err(_) => {}
        }
        Ok(r.keys.clone())
    }
}

/// Asks the provider for its keys.
fn load(c: &Config) -> Result<Vec<Key>, String> {
    let mut l = Loader::new(Default::default(), Duration::from_secs(10));
    l.agent = concat!("MuCraft/", env!("CARGO_PKG_VERSION")).into();
    l.most = 1 << 20;
    let get = |u: &str| -> Result<Json, String> {
        let url = Url::parse(u).map_err(|_| format!("'{u}' is no address"))?;
        let a = l.get(&url).map_err(|t| if matches!(t, Trouble::Denied(_)) { FORBIDDEN.into() } else { format!("{u}: {t}") })?;
        if a.status != 200 {
            return Err(format!("{u} answered {}", a.status));
        }
        Json::parse(&String::from_utf8_lossy(&a.body)).map_err(|e| format!("{u}: {e}"))
    };
    let issuer = c.get("api-oidc-issuer");
    let place = match c.get("api-oidc-jwks-url") {
        "" => {
            let about = get(&format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/')))?;
            let text = |n: &str| about.get(n).and_then(|v| v.as_str()).unwrap_or("");
            if text("issuer") != issuer {
                return Err(format!("the provider calls itself '{}', not '{issuer}'", text("issuer")));
            }
            text("jwks_uri").to_string()
        }
        u => u.to_string(),
    };
    let set = get(&place)?;
    Ok(set.get("keys").and_then(|k| k.as_arr()).unwrap_or_default().iter().filter_map(Key::read).collect())
}

impl Key {
    /// A key as JSON (RFC 7517, RFC 7518, RFC 8037).
    fn read(j: &Json) -> Option<Key> {
        let text = |n: &str| j.get(n).and_then(|v| v.as_str());
        let bytes = |n: &str| text(n).map(base64_decode);
        if text("use").is_some_and(|u| u != "sig") {
            return None;
        }
        let key = match text("kty")? {
            "RSA" => {
                let (n, e) = (bytes("n")?, bytes("e")?);
                if BigUint::from_be(&n).bits() < 2048 {
                    return None;
                }
                PublicKey::Rsa { n, e }
            }
            "EC" => {
                let curve = match text("crv")? {
                    "P-256" => p256(),
                    "P-384" => p384(),
                    "P-521" => p521(),
                    _ => return None,
                };
                let (x, y) = (BigUint::from_be(&bytes("x")?), BigUint::from_be(&bytes("y")?));
                if !curve.on_curve(&x, &y) {
                    return None;
                }
                PublicKey::Ec { curve, x, y }
            }
            "OKP" if text("crv") == Some("Ed25519") => PublicKey::Ed25519(bytes("x")?.try_into().ok()?),
            _ => return None,
        };
        Some(Key { id: text("kid").map(String::from), alg: text("alg").map(String::from), key })
    }
}

struct Token<'a> {
    alg: String,
    key: Option<String>,
    /// What is signed.
    text: &'a str,
    mark: Vec<u8>,
    claims: Json,
}

impl<'a> Token<'a> {
    fn read(s: &'a str) -> Result<Token<'a>, String> {
        let bad = || "it is no signed token".to_string();
        let (text, mark) = s.rsplit_once('.').ok_or_else(bad)?;
        let (head, claims) = text.split_once('.').ok_or_else(bad)?;
        if s.contains(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.')) || claims.contains('.') {
            return Err(bad());
        }
        let json = |s: &str| String::from_utf8(base64_decode(s)).ok().and_then(|t| Json::parse(&t).ok()).ok_or_else(bad);
        let head = json(head)?;
        if head.get("crit").is_some() {
            return Err("it needs something that is not known here".into());
        }
        let get = |n: &str| head.get(n).and_then(|v| v.as_str()).map(String::from);
        Ok(Token { alg: get("alg").ok_or_else(bad)?, key: get("kid"), text, mark: base64_decode(mark), claims: json(claims)? })
    }

    /// Whether one of the keys made the signature.
    fn signed(&self, keys: &[Key]) -> bool {
        keys.iter()
            .filter(|k| self.key.is_none() || k.id.is_none() || self.key == k.id)
            .filter(|k| k.alg.as_ref().is_none_or(|a| *a == self.alg))
            .any(|k| verify(&self.alg, &k.key, self.text.as_bytes(), &self.mark))
    }

    /// Whether the token is from there, for this server, and for now.
    fn claims(&self, issuer: &str, audience: &str, now: i64) -> Result<(), String> {
        let c = &self.claims;
        if c.get("iss").and_then(|v| v.as_str()) != Some(issuer) {
            return Err("it is from another issuer".into());
        }
        let is = |v: &Json| v.as_str() == Some(audience);
        if !c.get("aud").is_some_and(|a| is(a) || a.as_arr().is_some_and(|l| l.iter().any(is))) {
            return Err("it is for another audience".into());
        }
        let time = |n: &str| c.get(n).and_then(|v| v.as_num());
        if time("exp").is_none_or(|t| t <= now as f64) {
            return Err("its time is over".into());
        }
        // Clocks differ a little.
        if c.get("nbf").is_some() && time("nbf").is_none_or(|t| t > now as f64 + 60.0) {
            return Err("its time has not come".into());
        }
        Ok(())
    }
}

/// Checks a signature (RFC 7518, RFC 8037): never with an algorithm that is
/// not for keys of this kind.
fn verify(alg: &str, key: &PublicKey, text: &[u8], mark: &[u8]) -> bool {
    if alg == "EdDSA" {
        return matches!(key, PublicKey::Ed25519(k) if mucraft::crypt::ed25519::verify(k, text, mark));
    }
    let hash = match alg.get(2..) {
        Some("256") => HashAlg::Sha256,
        Some("384") => HashAlg::Sha384,
        Some("512") => HashAlg::Sha512,
        _ => return false,
    };
    let digest = hash.digest(&[text]);
    match (&alg[..2], key) {
        ("RS", PublicKey::Rsa { n, e }) => digest_info_prefix(hash.name()).is_some_and(|p| verify_pkcs1(n, e, mark, &digest, p)),
        ("PS", PublicKey::Rsa { n, e }) => verify_pss(n, e, mark, &digest, hash, hash, Some(hash.output_len())),
        ("ES", PublicKey::Ec { curve, x, y }) => {
            let own = match hash {
                HashAlg::Sha256 => "P-256",
                HashAlg::Sha384 => "P-384",
                _ => "P-521",
            };
            curve.name == own && mark.len() == 2 * curve.size && curve.verify(&(x.clone(), y.clone()), &digest, &BigUint::from_be(&mark[..curve.size]), &BigUint::from_be(&mark[curve.size..]))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mucraft::crypt::hash::hmac;
    use crate::http::Response;
    use mucraft::util::base64_encode;
    use std::io::{BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn key(json: &str) -> Key {
        Key::read(&Json::parse(json).unwrap()).unwrap()
    }

    /// The examples of RFC 7515 (A.2, A.3, A.4) and of RFC 8037 (A.4).
    #[test]
    fn signatures_of_the_examples() {
        let lines: Vec<&str> = include_str!("jws_examples.txt").lines().collect();
        let all: Vec<(Key, &str)> = lines.chunks(2).map(|l| (key(l[0]), l[1])).collect();
        for (i, (_, token)) in all.iter().enumerate() {
            let (text, mark) = token.rsplit_once('.').unwrap();
            let alg = ["RS256", "ES256", "ES512", "EdDSA"][i];
            let mark = base64_decode(mark);
            for (j, (k, _)) in all.iter().enumerate() {
                assert_eq!(verify(alg, &k.key, text.as_bytes(), &mark), i == j, "{alg} {j}");
            }
            assert!(!verify(alg, &all[i].0.key, &text.as_bytes()[1..], &mark));
            for other in ["none", "HS256", "PS256", "ES384", "RS512", ""] {
                assert!(!verify(other, &all[i].0.key, text.as_bytes(), &mark), "{alg} as {other}");
            }
        }
        let t = Token::read(all[1].1).unwrap();
        assert!(t.signed(&[all[0].0.clone(), all[1].0.clone()]) && !t.signed(&[all[0].0.clone()]));
        assert_eq!(t.claims("joe", "x", 0), Err("it is for another audience".into()));
    }

    fn url64(b: &[u8]) -> String {
        base64_encode(b).trim_end_matches('=').replace('+', "-").replace('/', "_")
    }

    fn token(d: u32, head: &str, claims: &str) -> String {
        let text = format!("{}.{}", url64(head.as_bytes()), url64(claims.as_bytes()));
        let (r, s) = p256().sign(&BigUint::from_be(&d.to_be_bytes()), &HashAlg::Sha256.digest(&[text.as_bytes()]), HashAlg::Sha256).unwrap();
        format!("{text}.{}", url64(&[r.to_be(32), s.to_be(32)].concat()))
    }

    fn public(d: u32, id: &str) -> String {
        let (x, y) = p256().public_key(&BigUint::from_be(&d.to_be_bytes())).unwrap();
        format!(r#"{{"kty":"EC","crv":"P-256","use":"sig","kid":"{id}","x":"{}","y":"{}"}}"#, url64(&x.to_be(32)), url64(&y.to_be(32)))
    }

    fn ask(s: &Arc<Server>, method: &str, path: &str, header: &str) -> Response {
        let headers = if header.is_empty() { Vec::new() } else { vec![("Authorization".into(), header.into())] };
        s.answer(Request { method: method.into(), path: path.into(), headers, ..Request::default() }, "")
    }

    fn header<'a>(r: &'a Response, n: &str) -> Option<&'a str> {
        r.headers.iter().find(|h| h.0 == n).map(|h| h.1.as_str())
    }

    #[test]
    fn signed_in_with_a_name() {
        let mut c = Config::default();
        c.set("api-enable-basic-auth", "true");
        c.set("log-level", "error");
        assert!(check(&c).unwrap_err().contains(BASIC[1]));
        c.1 .0.extend([(BASIC[0], "me".to_string()), (BASIC[1], "wörd:2".to_string())]);
        check(&c).unwrap();
        let mut both = c.clone();
        both.set("api-enable-oidc-auth", "true");
        assert!(check(&both).unwrap_err().contains("together"));
        let s = Server::new(c);
        let with = |t: &str| format!("Basic {}", base64_encode(t.as_bytes()));
        let right = with("me:wörd:2");
        for (h, status) in [("", 401), ("Basic", 401), ("Basic !", 401), (&with("me:word"), 401), (&with("you:wörd:2"), 401), (&with("me"), 401), (&right.replace("Basic", "Bearer"), 401), (&right, 200), (&right.replace("Basic", "basic"), 200)] {
            let r = ask(&s, "GET", "/version", h);
            assert_eq!((r.status, header(&r, "WWW-Authenticate").is_some(), header(&r, "Gotenberg-Version").is_some()), (status, status == 401, status == 200), "{h}");
            assert!(header(&r, "Gotenberg-Trace").is_some());
        }
        assert_eq!((ask(&s, "GET", "/health", "").status, ask(&s, "GET", "/nope", "").status, ask(&s, "POST", "/forms/pdf/merge", "").status), (200, 401, 401));
        let r = ask(&s, "GET", "/nope", &right);
        assert_eq!((r.status, header(&r, "Gotenberg-Version")), (404, None));

        // The body of one who may not is not waited for.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        let me = s.clone();
        let runs = std::thread::spawn(move || me.serve(l));
        let mut c = TcpStream::connect(at).unwrap();
        c.write_all(b"POST /forms/pdf/merge HTTP/1.1\r\nExpect: 100-continue\r\nContent-Length: 1000000\r\n\r\n").unwrap();
        let mut a = String::new();
        c.read_to_string(&mut a).unwrap();
        assert!(a.starts_with("HTTP/1.1 401 Unauthorized\r\n") && a.contains("Connection: close"), "{a}");
        s.end();
        runs.join().unwrap().unwrap();
    }

    #[test]
    fn signed_in_with_a_token() {
        // A provider, which has another key after the first time.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let site = format!("http://{}/tenant/", l.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let (me, count) = (site.clone(), asked.clone());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let q = crate::http::read(&mut BufReader::new(&c), 1000, &mut |_, _| Ok(true)).unwrap();
                let body = match q.path.as_str() {
                    "/tenant/.well-known/openid-configuration" => format!(r#"{{"issuer":"{me}","jwks_uri":"{me}keys"}}"#),
                    "/tenant/keys" => format!(r#"{{"keys":[{{"kty":"oct","k":"AA"}},{}]}}"#, if count.fetch_add(1, Ordering::SeqCst) == 0 { public(7, "one") } else { public(8, "two") }),
                    _ => String::new(),
                };
                let _ = Response::new(200, "application/json", body).write(&mut &c, false, false);
            }
        });
        let args = ["--log-level", "error", "--api-enable-oidc-auth", "--api-oidc-issuer", &site, "--api-oidc-audience", "pdf"].map(String::from);
        assert!(Config::read(&args[..5]).unwrap_err().contains("--api-oidc-audience"));
        let s = Server::new(Config::read(&args).unwrap());
        let now = x509::now();
        let claims = |iss: &str, aud: &str, exp: i64, more: &str| format!(r#"{{"iss":"{iss}","aud":{aud},"exp":{exp}{more}}}"#);
        let good = claims(&site, r#"["x","pdf"]"#, now + 60, "");
        let one = r#"{"alg":"ES256","kid":"one"}"#;
        let get = |t: &str| ask(&s, "GET", "/version", &format!("Bearer {t}")).status;
        assert_eq!((get(&token(7, one, &good)), get(&token(7, r#"{"alg":"ES256"}"#, &claims(&site, "\"pdf\"", now + 60, &format!(",\"nbf\":{}", now + 5)))) ), (200, 200));
        for (what, t) in [
            ("issuer", token(7, one, &claims("http://else/", "\"pdf\"", now + 60, ""))),
            ("audience", token(7, one, &claims(&site, "\"doc\"", now + 60, ""))),
            ("late", token(7, one, &claims(&site, "\"pdf\"", now - 1, ""))),
            ("early", token(7, one, &claims(&site, "\"pdf\"", now + 600, &format!(",\"nbf\":{}", now + 300)))),
            ("without an end", token(7, one, &format!(r#"{{"iss":"{site}","aud":"pdf"}}"#))),
            ("needs more", token(7, r#"{"alg":"ES256","crit":["b64"],"b64":false}"#, &good)),
            ("nothing", "a.b".into()),
        ] {
            assert_eq!(get(&t), 401, "{what}");
        }
        // Without a signature, or with one that a public key could make.
        let head = |alg: &str| format!("{}.{}", url64(format!(r#"{{"alg":"{alg}"}}"#).as_bytes()), url64(good.as_bytes()));
        assert_eq!(get(&format!("{}.", head("none"))), 401);
        let text = head("HS256");
        assert_eq!(get(&format!("{text}.{}", url64(&hmac(HashAlg::Sha256, public(7, "one").as_bytes(), &[text.as_bytes()])))), 401);
        let changed = token(7, one, &good).replacen(&url64(good.as_bytes()), &url64(good.replace("pdf", "PDF").as_bytes()), 1);
        assert_eq!(get(&changed), 401);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        // The other key, once it may be asked for again.
        let two = token(8, r#"{"alg":"ES256","kid":"two"}"#, &good);
        assert_eq!(get(&two), 401);
        s.auth.0.lock().unwrap().asked = None;
        assert_eq!((get(&two), get(&token(7, one, &good)), asked.load(Ordering::SeqCst)), (200, 401, 2));
        let r = ask(&s, "GET", "/version", "");
        assert_eq!((r.status, header(&r, "WWW-Authenticate")), (401, Some("Bearer")));
    }
}
