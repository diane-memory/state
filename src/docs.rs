//! The documentation site at /docs: the markdown in docs/ is embedded at build time and rendered
//! in the landing page's style. Every page is also served as raw markdown (/docs/<page>.md) for
//! agents, which read text better than HTML.

use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use pulldown_cmark::{html, CowStr, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// (slug, group, markdown) in navigation order.
const PAGES: &[(&str, &str, &str)] = &[
    ("index", "", include_str!("../docs/index.md")),
    ("install", "Start", include_str!("../docs/install.md")),
    ("quickstart", "Start", include_str!("../docs/quickstart.md")),
    ("connect", "Start", include_str!("../docs/connect.md")),
    ("pricing", "Start", include_str!("../docs/pricing.md")),
    ("agents", "Use", include_str!("../docs/agents.md")),
    ("operator", "Use", include_str!("../docs/operator.md")),
    ("dashboard", "Use", include_str!("../docs/dashboard.md")),
    ("use-case-four-agents", "Field tests", include_str!("../docs/use-case-four-agents.md")),
    ("case-fifty-agents", "Field tests", include_str!("../docs/case-fifty-agents.md")),
    ("scale", "Field tests", include_str!("../docs/scale.md")),
    ("mcp", "Reference", include_str!("../docs/mcp.md")),
    ("cli", "Reference", include_str!("../docs/cli.md")),
    ("configuration", "Reference", include_str!("../docs/configuration.md")),
    ("self-host", "Run and trust", include_str!("../docs/self-host.md")),
    ("guarantees", "Run and trust", include_str!("../docs/guarantees.md")),
    ("security", "Run and trust", include_str!("../docs/security.md")),
    ("architecture", "Run and trust", include_str!("../docs/architecture.md")),
];

/// Pictures the pages show (docs/img/), served at /docs/img/<name>.
const IMAGES: &[(&str, &[u8])] = &[
    ("four-agents-setup.svg", include_bytes!("../docs/img/four-agents-setup.svg")),
    ("four-agents-timeline.svg", include_bytes!("../docs/img/four-agents-timeline.svg")),
    ("four-agents-handoff.svg", include_bytes!("../docs/img/four-agents-handoff.svg")),
    ("guess-after.jpg", include_bytes!("../docs/img/guess-after.jpg")),
    ("guess-before.jpg", include_bytes!("../docs/img/guess-before.jpg")),
    ("guess-answer.jpg", include_bytes!("../docs/img/guess-answer.jpg")),
];

pub fn image(name: &str) -> Response {
    let mime = if name.ends_with(".svg") { "image/svg+xml" } else if name.ends_with(".png") { "image/png" } else { "image/jpeg" };
    match IMAGES.iter().find(|(n, _)| *n == name) {
        // the address carries the content's hash, so the picture can be cached for long
        Some((_, bytes)) => ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "public, max-age=86400")], *bytes).into_response(),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

fn title(md: &str) -> String {
    md.lines().find_map(|l| l.strip_prefix("# ")).unwrap_or("State").trim().to_string()
}

fn slugify(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// Links between pages ("install.md", "mcp.md#state_sync") point at the rendered pages.
fn rewrite(dest: &str) -> String {
    if dest.contains("://") || dest.starts_with('#') || dest.starts_with('/') {
        return dest.to_string();
    }
    if let Some(img) = dest.strip_prefix("img/") {
        // the content's hash in the address: a changed picture is never served from a stale cache
        let v = IMAGES.iter().find(|(n, _)| *n == img).map(|(_, bytes)| crate::index::hash_hex(bytes)[..8].to_string()).unwrap_or_default();
        return format!("/docs/img/{img}?v={v}");
    }
    let (path, frag) = dest.split_once('#').map(|(p, f)| (p, format!("#{f}"))).unwrap_or((dest, String::new()));
    match path.strip_suffix(".md") {
        Some(p) if PAGES.iter().any(|(s, _, _)| *s == p) => format!("/docs/{p}{frag}"),
        Some("../README") => format!("/docs{frag}"),
        _ => match dest.strip_prefix("../") {
            Some(rest) => format!("https://github.com/one-state/state/blob/main/{rest}"),
            None => format!("https://github.com/one-state/state/blob/main/docs/{dest}"),
        },
    }
}

/// Markdown to HTML, with linkable headings and page links rewritten. Returns (html, toc).
fn render(md: &str) -> (String, Vec<(u8, String, String)>) {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    let mut events: Vec<Event> = Vec::new();
    let mut toc = Vec::new();
    let mut heading: Option<(HeadingLevel, Vec<Event>, String)> = None;
    for ev in Parser::new_ext(md, opts) {
        let ev = match ev {
            Event::Start(Tag::Link { link_type, dest_url, title, id }) => Event::Start(Tag::Link { link_type, dest_url: CowStr::from(rewrite(&dest_url)), title, id }),
            Event::Start(Tag::Image { link_type, dest_url, title, id }) => Event::Start(Tag::Image { link_type, dest_url: CowStr::from(rewrite(&dest_url)), title, id }),
            e => e,
        };
        match (&mut heading, ev) {
            (None, Event::Start(Tag::Heading { level, .. })) => heading = Some((level, Vec::new(), String::new())),
            (Some(_), Event::End(TagEnd::Heading(_))) => {
                let (level, inner, text) = heading.take().unwrap();
                let id = slugify(&text);
                let n = level as u8;
                if n == 2 || n == 3 {
                    toc.push((n, id.clone(), text.clone()));
                }
                let mut body = String::new();
                html::push_html(&mut body, inner.into_iter());
                let anchor = if n > 1 { format!("<a class=\"hash\" href=\"#{id}\" aria-label=\"Link to this section\">#</a>") } else { String::new() };
                events.push(Event::Html(CowStr::from(format!("<h{n} id=\"{id}\">{body}{anchor}</h{n}>\n"))));
            }
            (Some((_, inner, text)), e) => {
                if let Event::Text(t) | Event::Code(t) = &e {
                    text.push_str(t);
                }
                inner.push(e);
            }
            (None, e) => events.push(e),
        }
    }
    let mut out = String::new();
    html::push_html(&mut out, events.into_iter());
    (out, toc)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// GET /docs and /docs/<page>, or /docs/<page>.md for the markdown itself.
pub fn page(slug: &str) -> Response {
    if let Some(raw) = slug.strip_suffix(".md") {
        return match PAGES.iter().find(|(s, _, _)| *s == raw) {
            Some((_, _, md)) => ([(header::CONTENT_TYPE, "text/markdown; charset=utf-8"), (header::CACHE_CONTROL, "public, max-age=300")], *md).into_response(),
            None => (StatusCode::NOT_FOUND, "no such page").into_response(),
        };
    }
    let slug = if slug.is_empty() { "index" } else { slug };
    let Some((_, _, md)) = PAGES.iter().find(|(s, _, _)| *s == slug) else {
        return (StatusCode::NOT_FOUND, Html("<!doctype html><meta charset=utf-8><title>Not found</title><p>No such page. <a href=\"/docs\">Docs</a></p>".to_string())).into_response();
    };
    let (body, toc) = render(md);
    let mut nav = String::new();
    let mut group = "";
    for (s, g, m) in PAGES {
        if *g != group && !g.is_empty() {
            nav.push_str(&format!("<div class=\"g\">{}</div>", esc(g)));
            group = g;
        }
        let label = if *s == "index" { "Overview".to_string() } else { title(m) };
        nav.push_str(&format!("<a href=\"/docs{}\"{}>{}</a>", if *s == "index" { String::new() } else { format!("/{s}") }, if *s == slug { " class=\"on\"" } else { "" }, esc(&label)));
    }
    let toc_html: String = if toc.len() > 2 {
        format!("<div class=\"toc\"><div class=\"g\">On this page</div>{}</div>", toc.iter().filter(|t| t.0 == 2).map(|(_, id, t)| format!("<a href=\"#{id}\">{}</a>", esc(t))).collect::<String>())
    } else {
        String::new()
    };
    let html = TEMPLATE
        .replace("{{title}}", &esc(&title(md)))
        .replace("{{nav}}", &nav)
        .replace("{{toc}}", &toc_html)
        .replace("{{raw}}", &format!("/docs/{slug}.md"))
        .replace("{{body}}", &body);
    ([(header::CACHE_CONTROL, "public, max-age=300")], Html(html)).into_response()
}

pub(crate) const TEMPLATE: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{{title}} · State docs</title>
<link rel="icon" href="/favicon.ico" sizes="48x48">
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<link rel="apple-touch-icon" href="/apple-touch-icon.png">
<link rel="manifest" href="/site.webmanifest">
<meta name="theme-color" content="#111111">
<style>
:root { --bg: #fff; --text: #37352f; --muted: #787774; --faint: #9b9a97; --line: #ededec; --hover: #f1f1ef; --side: #fbfbfa; --code: #f7f6f3; --accent: #2383e2; }
@media (prefers-color-scheme: dark) { :root { --bg: #191919; --text: #e3e3e1; --muted: #9b9b9b; --faint: #6f6f6f; --line: #2f2f2f; --hover: #2a2a2a; --side: #202020; --code: #252525; --accent: #529cca; } }
* { box-sizing: border-box; }
html, body { margin: 0; }
body { background: var(--bg); color: var(--text); font: 15.5px/1.65 ui-sans-serif, -apple-system, BlinkMacSystemFont, "Segoe UI", Helvetica, Arial, sans-serif; -webkit-font-smoothing: antialiased; }
a { color: inherit; }
header { position: sticky; top: 0; background: var(--bg); z-index: 5; }
.bar { display: flex; align-items: center; gap: 10px; max-width: 1240px; margin: 0 auto; padding: 14px 24px; }
.mark { width: 22px; height: 22px; border-radius: 5px; background: var(--text); color: var(--bg); display: grid; place-items: center; font-size: 13px; font-weight: 700; text-decoration: none; }
.mark svg { width: 100%; height: 100%; display: block; }
.brand { font-weight: 600; text-decoration: none; white-space: nowrap; }
.brand small { color: var(--faint); font-weight: 500; margin-left: 6px; }
header nav { margin-left: auto; display: flex; gap: 4px; margin-right: -10px; }
header nav a { text-decoration: none; color: var(--muted); padding: 6px 10px; border-radius: 4px; font-size: 14.5px; white-space: nowrap; }
header nav a:hover { background: var(--hover); color: var(--text); }
.layout { display: grid; grid-template-columns: 220px minmax(0, 1fr) 200px; gap: 48px; max-width: 1240px; margin: 0 auto; padding: 28px 24px 80px; }
aside { position: sticky; top: 84px; align-self: start; max-height: calc(100vh - 100px); overflow-y: auto; font-size: 14.5px; padding: 0 10px; margin: 0 -10px; }
aside a, .toc a { display: block; text-decoration: none; color: var(--muted); padding: 4px 10px; margin: 0 -10px; border-radius: 4px; line-height: 1.45; }
aside a:hover, .toc a:hover { background: var(--hover); color: var(--text); }
aside a.on { background: var(--hover); color: var(--text); font-weight: 500; }
.g { color: var(--faint); font-size: 12px; font-weight: 500; padding: 18px 0 4px; text-transform: uppercase; letter-spacing: .04em; line-height: 1.45; }
.toc .g { padding-top: 0; }
.toc { position: sticky; top: 84px; align-self: start; font-size: 13.5px; padding-top: 4px; }
main { min-width: 0; max-width: 760px; }
main h1 { font-size: 34px; line-height: 1.2; letter-spacing: -0.015em; margin: 0 0 12px; }
main h2 { font-size: 22px; margin: 40px 0 10px; letter-spacing: -0.01em; }
main h3 { font-size: 16.5px; margin: 28px 0 8px; }
main h2 .hash, main h3 .hash { color: var(--faint); text-decoration: none; margin-left: 8px; opacity: 0; font-weight: 400; }
main h2:hover .hash, main h3:hover .hash { opacity: 1; }
main p, main li { color: var(--text); }
main ul, main ol { padding-left: 1.25em; }
main li { margin: 2px 0; }
main > :first-child { margin-top: 0; }
main a { color: var(--accent); text-decoration: none; }
main img { display: block; max-width: 100%; height: auto; margin: 18px 0; border: 1px solid var(--line); border-radius: 10px; }
main a:hover { text-decoration: underline; }
code { font: 13.5px ui-monospace, SFMono-Regular, Menlo, monospace; background: var(--code); padding: 2px 5px; border-radius: 4px; }
pre { background: var(--code); padding: 12px 14px; border-radius: 6px; overflow-x: auto; }
pre code { padding: 0; background: none; font-size: 13px; line-height: 1.55; }
table { border-collapse: collapse; width: 100%; font-size: 14px; margin: 12px 0; display: block; overflow-x: auto; }
th, td { text-align: left; vertical-align: top; padding: 7px 10px; border-bottom: 1px solid var(--line); }
th { color: var(--muted); font-weight: 500; }
.raw { font-size: 13px; color: var(--faint); margin-top: 48px; }
.raw a { color: var(--faint); }
@media (max-width: 1100px) { .layout { grid-template-columns: 200px minmax(0, 1fr); } .toc { display: none; } }
@media (max-width: 760px) {
  .layout { grid-template-columns: 1fr; gap: 0; padding: 0 16px 60px; }
  aside { position: static; max-height: none; display: flex; flex-wrap: wrap; gap: 2px 14px; padding: 0 0 10px; margin: 0 0 20px; border-bottom: 1px solid var(--line); }
  aside .g { width: 100%; padding: 10px 0 2px; }
  aside a { padding: 3px 0; margin: 0; }
  aside a.on { background: none; text-decoration: underline; text-underline-offset: 4px; }
  main h1 { font-size: 28px; }
  .bar { padding: 12px 16px; } header nav { margin-right: -6px; } header nav a { padding: 6px 6px; font-size: 14px; }
  .layout { padding-top: 12px; }
}
</style>
</head>
<body>
<header><div class="bar"><a class="mark" href="/" aria-label="State"><svg viewBox="0 0 512 512" aria-hidden="true"><path fill="currentColor" d="M324.5 193C309.2 170.5 288.1 158.1 260.6 158C244.9 158.1 222.7 159.7 209.2 168.6C203.8 172.4 202 175.5 202 182C202.1 191.4 203.7 197.3 210.6 203.9C223.8 216.3 248.1 224.9 265 230.4C314 246.5 370.6 269.7 371 330C370.7 356.9 357.2 377 333.7 389.5C310.2 401.6 282 403.9 256 404C211.7 403.9 166 391.6 141 352.1L183.4 325.6C198.2 348.9 230.7 353.9 256 354C271.8 353.9 294.1 352.3 307.7 343.4C313.2 339.6 315 336.5 315 330C314.9 322.1 312.6 318.3 306.6 313.1C291.6 300.5 265.4 291.6 247 285.6C194.9 268.5 146.3 244 146 182C146.3 155.1 159.7 135.1 183.1 122.5C206.6 110.4 234.6 108.1 260.6 108C304.9 108.2 341.2 128.6 366 165.1Z"/></svg></a><a class="brand" href="/docs">State <small>docs</small></a><nav><a href="/">Home</a><a href="/llms.txt">For agents</a><a href="/app">Sign in</a></nav></div></header>
<div class="layout">
<aside>{{nav}}</aside>
<main>{{body}}<p class="raw">For agents: <a href="{{raw}}">this page as markdown</a> · <a href="/llms.txt">llms.txt</a></p></main>
{{toc}}
</div>
</body>
</html>
"##;
