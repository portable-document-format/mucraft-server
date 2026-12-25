# MuCraft server

MuCraft reads, draws, changes, signs and converts documents (PDF, Word, Excel, PowerPoint, OpenDocument, iWork, HTML, Markdown, EPUB, PostScript, CorelDRAW, Visio, images and many others) in place of MuPDF and Gotenberg: what `mutool` and PyMuPDF do with documents, and what Gotenberg answers over HTTP, faster than both ([numbers](https://github.com/portable-document-format/MuCraft/blob/main/docs/performance.md)). It is written in Rust with nothing but `std`, under the MIT licence, and clean-room: from the public specifications, with no code of MuPDF read or ported.

| Part | What it is |
|---|---|
| [MuCraft](https://github.com/portable-document-format/MuCraft) | the library, for Rust and C, and the program `mucraft`, which does what `mutool` does |
| [mucraft-server](https://github.com/portable-document-format/mucraft-server) | the routes of Gotenberg and the operations of MuPDF's tools over HTTP; the image `nbkabdulaxadov/mucraft-server` |
| [mucraft-python](https://github.com/portable-document-format/mucraft-python) | for Python, with the names of PyMuPDF: `pip install mucraft` |
| [mucraft-csharp](https://github.com/portable-document-format/mucraft-csharp) | for .NET: `dotnet add package MuCraft` |

This is the server: one program without a browser or an office program behind it. It answers the routes of Gotenberg 8 and 9, so that what talks to Gotenberg talks to it, and does to PDF files all that MuPDF's tools do ([operations](#operations)).

```sh
docker run --rm -p 3000:3000 nbkabdulaxadov/mucraft-server
curl http://localhost:3000/forms/chromium/convert/html -F files=@index.html -F files=@style.css -o page.pdf
```

Routes, fields and answers are those of [Gotenberg](https://gotenberg.dev) 9, so its clients work with it; `/version` therefore answers `9.14.0`, while `/` and `/debug` tell the version of MuCraft. `mucraft-server --help` lists the settings; each one can be given in the environment too (`API_PORT` for `--api-port`).

A form field that the route does not know does nothing, and the log has a warning that names it; so requests made for other versions of Gotenberg work. With `--api-strict-fields` the answer is 400, as that of Gotenberg 9. Fields of Gotenberg 8 that have another name now or became stages (`merge`, `pdfa`, `metadata`, `nativePageRanges`, …) are answered with 400 always, as the file would not be what was asked for.

```sh
curl http://localhost:3000/forms/chromium/convert/url -F url=https://example.com -F printBackground=true -o site.pdf
curl http://localhost:3000/forms/chromium/screenshot/html -F files=@index.html -F format=webp -o page.webp
curl http://localhost:3000/forms/libreoffice/convert -F files=@report.docx -F files=@table.xlsx -o both.zip
curl http://localhost:3000/forms/libreoffice/convert -F files=@a.docx -F files=@b.xlsx -F 'stages=[{"op":"merge"},{"op":"encrypt","userPassword":"x"}]' -o one.pdf
curl http://localhost:3000/forms/pdf/stamp-text -F files=@a.pdf -F text=DRAFT -F position=center -o draft.pdf
curl http://localhost:3000/forms/pdf/info -F files=@a.pdf
```

## Docker

The image `nbkabdulaxadov/mucraft-server` has the program as one static file, fonts and the certificates of public authorities, and nothing else: no shell, no system. It is for x64 and arm64.

```sh
docker run --rm -p 3000:3000 -e API_TIMEOUT=2m nbkabdulaxadov/mucraft-server   # with a setting
docker build -t mucraft-server .                                               # made from this folder
```

Its fonts are Liberation, Carlito and Caladea, which have the widths of Arial, Times New Roman, Courier New, Calibri and Cambria, for Latin, Greek and Cyrillic; DejaVu for signs; Droid Sans Fallback for Chinese and Japanese, and Nanum Gothic for Korean. More packages of Debian can be named: `docker build --build-arg FONTS="fonts-noto-cjk fonts-noto-core" -t mucraft-server .`; or mount a folder with fonts at `/usr/share/fonts/more`.

## Routes

| Route | Answer |
|---|---|
| `/forms/chromium/convert/html`, `…/markdown` | `index.html` with the files that it names as PDF; `{{ toHTML "a.md" }}` in it stands for a Markdown file |
| `/forms/chromium/convert/url` | the page at `url` as PDF |
| `/forms/chromium/screenshot/html`, `…/markdown`, `…/url` | the same as PNG, JPEG or WebP |
| `/forms/libreoffice/convert` | each document as PDF: office files and all others that MuCraft opens |
| `/forms/pdf/pipe` | PDF files after the operations in `stages` |
| `/forms/pdf/{op}` | the same with one [operation](#operations), its options as fields |
| `/forms/pdf/info`, `metadata`, `bookmarks`, `attachments`, `form`, `pages`, `signatures` | JSON about each file |
| `/`, `/health`, `/version`, `/debug`, `/metrics`, `/openapi.yaml` | about the server; `/openapi.yaml` has every route with every field |

One file is answered as it is, more of them in a ZIP file. Files are taken in the order of their names, `2.pdf` before `10.pdf`. ZIP files under `archives` are unpacked. `stages` works after a conversion too.

## Operations

`/forms/pdf/{op}` does one of these to each file, with its options as fields; `/forms/pdf/pipe` and the field `stages` of the other routes do several in turn. `GET /openapi.yaml` has all their options.

| Operation | What it does | As MuPDF's |
|---|---|---|
| `merge` | appends files into one | `mutool merge` |
| `split` | cuts a file into several |  |
| `select` | keeps pages, in the order given | `mutool merge` |
| `delete` | takes pages out |  |
| `insert` | puts pages of another file in |  |
| `rotate` | sets how pages are turned |  |
| `crop` | cuts the edges of pages off |  |
| `stamp-text` | draws a line of text over pages |  |
| `stamp-image` | draws an image over pages |  |
| `stamp-pdf` | draws a page of another file over pages |  |
| `compose` | draws pages on new ones: several on a sheet, labels |  |
| `set-metadata` | writes title, author, dates and the like |  |
| `clear-metadata` | takes title, author, dates and the like away for good |  |
| `set-bookmarks` | replaces the bookmarks |  |
| `attach` | puts a file into a document |  |
| `detach` | takes an attached file out |  |
| `extract-attachments` | writes the attached files |  |
| `encrypt` | protects a file with passwords | `mutool clean -E` |
| `decrypt` | ends the encryption of a file | `mutool clean -p` |
| `optimize` | makes a file smaller | `mutool clean -gggg -z` |
| `convert-colors` | all colours in one colour space | `mutool recolor` |
| `flatten-transparency` | replaces what is transparent by images |  |
| `render` | draws pages as images | `mutool draw` |
| `flatten-form` | draws the fields of a form into the pages | `mutool bake` |
| `add-field` | adds fields to a form |  |
| `annotate` | adds text, shapes, drawings and stamps |  |
| `set-form` | fills the fields of a form |  |
| `redact` | takes what is under rectangles out of the file |  |
| `extract-text` | writes the text of pages | `mutool draw -F txt` |
| `sign` | signs a file with a certificate | `mutool sign -s` |
| `timestamp` | adds a time stamp for the whole document |  |
| `extract-images` | writes the images of the pages as files of their own | `mutool extract` |
| `extract-fonts` | writes the fonts that the file has in it as files of their own | `mutool extract` |
| `poster` | cuts each page into pieces that are pages of their own, to be printed and put together | `mutool poster` |
| `verify` | checks the signatures: a JSON file of what each says and whether it holds | `mutool sign -v` |
| `ltv` | adds what checks the signatures later on: the certificates and their revocation answers |  |
| `show` | the objects of the file as text, as mutool show has them | `mutool show` |

`/forms/pdf/info`, `pages` (as `mutool pages`), `signatures` (as `mutool sign -v`), `metadata`, `bookmarks`, `attachments` and `form` answer JSON about each file.

## Who may ask

Without a setting, everybody who reaches the port. With one of these, a request without the right credentials is answered with 401, and only `/health` is open:

- `--api-enable-basic-auth`: the name and the word that `GOTENBERG_API_BASIC_AUTH_USERNAME` and `GOTENBERG_API_BASIC_AUTH_PASSWORD` have in the environment.
- `--api-enable-oidc-auth`: bearer tokens of the OpenID provider `--api-oidc-issuer` for `--api-oidc-audience`. They are signed with RSA (RS256 to PS512), ECDSA (ES256 to ES512) or Ed25519; the keys come from the provider, or from `--api-oidc-jwks-url`, and are asked for again when a token names one that is not known.

The server speaks HTTP only; put something that speaks HTTPS in front of it when others can listen.

## Headers and footers

`header.html` and `footer.html` go into the margins of each page, with the elements of the classes `pageNumber`, `totalPages`, `title`, `date` and `url` filled. As in browsers, both are parts of one page around the text: rules for `body` count for both, they are in `#header` and `#footer`, and text without a size of its own is one pixel high, so give one:

```html
<html><head><style>body { font: 10px sans-serif; margin: 0 1cm }</style></head>
<body><p><span class="pageNumber"></span> / <span class="totalPages"></span></p></body></html>
```

## Scripts of pages

Pages run their JavaScript before they are printed: until they are loaded and nothing has been asked for during two seconds, but no longer than five seconds after they were loaded (`skipNetworkIdleEvent=false`: twenty). Time that nobody uses is skipped, so `waitDelay=10s` takes no ten seconds. Then `waitForWindowStatus`, `waitForExpression`, `waitForSelector` and `waitDelay` are waited for, in this order; what does not come answers 503, as soon as it is certain. `failOnConsoleExceptions` and `failOnConsoleMessageTypes` answer 409 with what the scripts said.

## Files from the network

Pages load their stylesheets, scripts, pictures and fonts over http and https, with `userAgent`, `cookies` and `extraHttpHeaders` of the form. A header can be for some addresses only: `{"X-Key": "1;scope=^https://example\\.com/"}`. A page from the network cannot read files of the form, and no page reads files of the machine.

`downloadFrom` loads files before the operation, as if they had been sent: `[{"url": "https://example.com/a.pdf", "extraHttpHeaders": {"X-Key": "1"}}]`.

| Setting | |
|---|---|
| `--chromium-allow-list`, `--chromium-deny-list` | regular expressions, separated by commas: only addresses that match one, and none that match one |
| `--chromium-deny-private-ips`, `--chromium-deny-public-ips` | nothing from private networks, nothing from the internet; asked again after every redirect |
| `--chromium-cache-limit` | what pages load is kept for as long as its server allows and used again by later requests, up to 64 MB in all (`0`: nothing is kept); never what was asked for with cookies or headers of the form, nor the page itself |
| `--api-download-from-…` | the same for `downloadFrom`, and how many files, how many at a time, how often again |
| `--pdf-…` | the same for the time-stamp authorities of signatures |

An address that is not allowed answers 403.

## Results that go elsewhere

```sh
curl http://localhost:3000/forms/libreoffice/convert -F files=@report.docx \
  -H 'Gotenberg-Webhook-Url: https://example.com/upload' \
  -H 'Gotenberg-Webhook-Events-Url: https://example.com/events'
curl http://localhost:3000/forms/libreoffice/convert -F files=@report.docx -H 'MuCraft-Bucket-Key: reports/2026.pdf'
```

A webhook gets the result as a POST, or as `Gotenberg-Webhook-Method` says, with the headers of `Gotenberg-Webhook-Extra-Http-Headers`; the request is answered with 204 at once, or after that with `--webhook-enable-sync-mode`. The events URL is then told `webhook.success`, or `webhook.error` with the status and the message. An upload that finds nobody, or is answered with 429 or 5xx, is tried four more times, after 1, 2, 4 and 8 seconds. `--webhook-allow-list` and its like say where results may go.

The server can have a bucket on S3, or on a server that speaks its language such as MinIO: `--s3-bucket`, `--s3-region`, `--s3-endpoint`, with `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and `AWS_SESSION_TOKEN` in the environment. A request with `MuCraft-Bucket-Key` is answered with 204 when the result is there. A key that ends with `/` gets the name of the file; the answer has the whole key.

## Answers

| Status | |
|---|---|
| 400 | a field or a file is wrong; the text says which one, what it has and what it may have |
| 401 | the credentials are missing or wrong |
| 403 | the address is not allowed |
| 404, 405 | no such route, or not with this method |
| 409 | the page answered with 400 or more (`failOnHttpStatusCodes`), or it or the document lacks something and a `failOn…` field is set |
| 413 | more than `--api-body-limit` |
| 429 | the queue is full (`--…-max-queue-size`) |
| 502 | the bucket did not take the result |
| 503 | longer than `--api-timeout`, or the page never had what is waited for, or the server is about to end |

`Gotenberg-Trace` names a request: it is in the answer and in the log. A request without it gets one. The log has a line for each request, as JSON or text; `--log-format gcp` gives fields the names that Google Cloud reads.

On SIGTERM or SIGINT the server takes no more requests and ends when those that run are answered, or after `--gotenberg-graceful-shutdown-duration`.

## Not available

- Servers that have TLS 1.2 only.
- WebGL, WebSockets and workers in web pages.
- PDF/A, PDF/UA and tags: `nativePdfa` and `nativePdfua` answer 400, `nativeTaggedPdf` has no effect.
- Of office documents: comments of `.doc`, `.rtf`, `.xls` and `.ppt` files; protected OpenDocument files that need Blowfish, workbooks of Excel 95, and the pictures of protected `.ppt` files.
- `exportPlaceholders`, `exportLinksRelativeFsys`, `downscaleImagesTo` and `pagesPerExport` are taken and change nothing: links stay as they are in the document, and there is no office program whose memory has to be spared.

## Building

```sh
cargo build --release              # target/release/mucraft-server
cargo test --release
tools/sdktest.py                   # the tests that clients of Gotenberg in Python and C# have
tools/loadtest.py speed mucraft gotenberg=http://localhost:3000   # both under load; also burst, soak and big
```

The library comes from the repository of [MuCraft](https://github.com/portable-document-format/MuCraft); `Cargo.lock` says which commit. For work on both, put them side by side:

```sh
cargo build --config 'patch."https://github.com/portable-document-format/MuCraft".mucraft.path="../MuCraft/crates/mucraft"'
```
