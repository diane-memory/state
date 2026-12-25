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
    ("recall", "Use", include_str!("../docs/recall.md")),
    ("land", "Use", include_str!("../docs/land.md")),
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
    ("roadmap", "Run and trust", include_str!("../docs/roadmap.md")),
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

/// The page around the text, in the landing page's style.
pub(crate) const TEMPLATE: &str = include_str!("../web/docs.html");

#[cfg(test)]
mod tests {
    use super::*;

    /// The site's pages name no page of the documentation that is not served.
    #[test]
    fn every_link_of_the_site_into_the_docs_has_a_page() {
        for (name, html) in [("landing", include_str!("../web/landing.html")), ("app", include_str!("../web/app.html")), ("index", include_str!("../web/index.html")), ("terms", include_str!("../web/terms.html"))] {
            for link in html.split("href=\"/docs/").skip(1) {
                let page = link.split(['"', '#', '?']).next().unwrap_or("").trim_end_matches(".md");
                assert!(PAGES.iter().any(|(slug, ..)| *slug == page), "{name} links to /docs/{page}");
            }
        }
    }

    /// A page that is not in `PAGES` is linked to on GitHub's main, where a new one is not before the release.
    #[test]
    fn every_page_of_the_docs_folder_is_served() {
        for f in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/docs")).unwrap() {
            let name = f.unwrap().file_name().into_string().unwrap();
            if let Some(slug) = name.strip_suffix(".md") {
                assert!(PAGES.iter().any(|(s, ..)| *s == slug), "docs/{name} is not in PAGES");
            }
        }
    }
}
