//! The description of the routes, as OpenAPI 3.1.

use super::form::{Field, Kind};
use super::{office, routes, web, Server};
use mucraft::ops::{self, Effect};
use mucraft::util::json::Json;

/// Headers of the routes that make files.
const HEADERS: &[(&str, &str)] = &[
    ("Gotenberg-Output-Filename", "the name of the result, without its ending"),
    ("Gotenberg-Webhook-Url", "where the result goes; the answer is 204"),
    ("Gotenberg-Webhook-Events-Url", "where it is told how that went"),
    ("Gotenberg-Webhook-Method", "POST, PUT or PATCH"),
    ("Gotenberg-Webhook-Extra-Http-Headers", "a JSON object of headers for both"),
    (super::send::KEY, "the name of the result in the bucket of the server; the answer is 204"),
];

pub fn yaml(s: &Server) -> String {
    let root = s.config.get("api-root-path").trim_end_matches('/');
    let q = |s: &str| Json::from(s).to_string();
    let mut o = format!(
        "openapi: 3.1.0\ninfo:\n  title: MuCraft\n  description: Documents as PDF, and operations on PDF files, with the routes of Gotenberg 9.\n  version: {}\n  license:\n    name: MIT\nservers:\n  - url: {}\npaths:\n",
        q(env!("CARGO_PKG_VERSION")),
        q(if root.is_empty() { "/" } else { root })
    );
    for (path, what, kind) in [
        ("/", "A short note", "text/html"),
        ("/health", "Whether the server is up", "application/json"),
        ("/version", "The version", "text/plain"),
        ("/metrics", "Numbers for Prometheus", "text/plain"),
        ("/openapi.yaml", "This description", "application/yaml"),
        ("/debug", "The settings, if the server shows them", "application/json"),
    ] {
        o += &format!("  {path}:\n    get:\n      summary: {}\n      responses:\n        \"200\":\n          description: OK\n          content:\n            {kind}: {{}}\n", q(what));
    }
    let mut post = |path: &str, what: &str, fields: Vec<(String, &'static str, String, bool)>, kinds: &[&str]| {
        o += &format!("  {path}:\n    post:\n      summary: {}\n", q(what));
        if kinds != ["application/json"] {
            o += "      parameters:\n";
            HEADERS.iter().for_each(|h| o += &format!("        - $ref: \"#/components/parameters/{}\"\n", h.0));
        }
        o += "      requestBody:\n        required: true\n        content:\n          multipart/form-data:\n            schema:\n              type: object\n";
        let needed: Vec<&str> = Some("files").into_iter().filter(|_| !path.ends_with("/url")).chain(fields.iter().filter(|f| f.3).map(|f| f.0.as_str())).collect();
        o += &format!("              required: [{}]\n              properties:\n", needed.join(", "));
        o += "                files:\n                  type: array\n                  items: { type: string, format: binary }\n                archives:\n                  type: array\n                  description: ZIP files whose entries count as files\n                  items: { type: string, format: binary }\n";
        for (name, kind, help, _) in &fields {
            o += &format!("                {name}:\n                  type: {kind}\n");
            if !help.is_empty() {
                o += &format!("                  description: {}\n", q(help));
            }
        }
        o += "      responses:\n        \"200\":\n          description: The result; several files come in a ZIP file\n          content:\n";
        kinds.iter().for_each(|k| o += &format!("            {k}: {{}}\n"));
        if kinds != ["application/json"] {
            o += "        \"204\":\n          description: The result goes to the webhook, or is in the bucket\n";
        }
        o += "        \"400\":\n          description: A field, a stage or a file is wrong; the text says which\n          content:\n            text/plain: {}\n        \"429\":\n          description: Too many requests wait\n        \"503\":\n          description: The request took too long\n";
    };
    let of = |lists: &[&[Field]]| -> Vec<(String, &'static str, String, bool)> {
        lists
            .iter()
            .flat_map(|l| l.iter())
            .map(|f| {
                let kind = match f.kind {
                    Kind::Flag => "boolean",
                    Kind::Number => "number",
                    Kind::Integer => "integer",
                    _ => "string",
                };
                (f.name.to_string(), kind, f.help.to_string(), false)
            })
            .collect()
    };
    let pdf = ["application/pdf", "application/zip"];
    let images = ["image/png", "image/jpeg", "image/webp"];
    if !s.config.on("chromium-disable-routes") {
        for (kind, from, what) in routes::WEB {
            let own = |lists: &[&[Field]]| {
                let mut f = of(&[&[routes::own(from)], lists].concat());
                f.iter_mut().for_each(|f| f.3 = f.0 == "url");
                f
            };
            post(&format!("/forms/chromium/convert/{kind}"), &format!("{what} as PDF"), own(&[routes::COMMON, routes::STAGES, web::PRINT, web::PAGE]), &pdf);
            post(&format!("/forms/chromium/screenshot/{kind}"), &format!("{what} as an image"), own(&[routes::COMMON, web::PICTURE, web::PAGE]), &images);
        }
    }
    if !s.config.on("libreoffice-disable-routes") {
        post("/forms/libreoffice/convert", "Office documents, and many others, as PDF", of(&[routes::COMMON, routes::STAGES, office::FIELDS]), &pdf);
    }
    if !s.config.on("pdf-disable-routes") {
        post("/forms/pdf/pipe", "Several operations in turn", of(&[routes::COMMON, routes::STAGES]), &pdf);
        for op in ops::OPS.iter().flat_map(|o| o.iter()) {
            let fields = op
                .opts
                .iter()
                .map(|f| {
                    let kind = match f.kind {
                        ops::Kind::Flag => "boolean",
                        ops::Kind::Number => "number",
                        ops::Kind::Integer => "integer",
                        _ => "string",
                    };
                    (f.name.to_string(), kind, f.help.to_string(), f.required)
                })
                .collect();
            let kinds: &[&str] = match op.name {
                "render" => &["image/png", "image/jpeg", "application/zip"],
                "extract-text" => &["text/plain", "application/zip"],
                _ if op.effect == Effect::Reads => &["application/octet-stream", "application/zip"],
                _ => &pdf,
            };
            post(&format!("/forms/pdf/{}", op.name), &(op.help[..1].to_uppercase() + &op.help[1..]), fields, kinds);
        }
        for (name, what) in routes::READERS {
            let own: &[&[Field]] = if name == "form" { &[routes::COMMON, routes::READ, routes::READ_FORM] } else { &[routes::COMMON, routes::READ] };
            post(&format!("/forms/pdf/{name}"), &format!("Reads {what}"), of(own), &["application/json"]);
        }
    }
    o += "components:\n  parameters:\n";
    for (name, help) in HEADERS {
        o += &format!("    {name}:\n      name: {name}\n      in: header\n      description: {}\n      schema: {{ type: string }}\n", q(help));
    }
    o
}
