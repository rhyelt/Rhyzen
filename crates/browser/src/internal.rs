//! Built-in `about:` pages. All dynamic text is escaped.

use rz_store::Store;

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const STYLE: &str = "<style>body{font-family:sans-serif;margin:40px auto;max-width:720px;padding:0 24px;color:#222;background:#fff}
h1{font-size:28px}li{margin:6px 0}small{color:#777}a{color:#2563eb}
@media (prefers-color-scheme:dark){body{color:#e6e6e6;background:#1b1b1b}a{color:#7aa7ff}small{color:#999}}</style>";

pub fn error(message: &str) -> String {
    format!("<!doctype html><title>Page not loaded</title>{STYLE}<h1>Page not loaded</h1><p>{}</p>", escape(message))
}

fn links(title: &str, items: &[(String, String)]) -> String {
    let mut html = format!("<!doctype html><title>{title}</title>{STYLE}<h1>{title}</h1>");
    if items.is_empty() {
        html.push_str("<p>Nothing here yet.</p>");
    }
    html.push_str("<ul>");
    for (url, name) in items {
        let name = if name.is_empty() { url } else { name };
        html.push_str(&format!("<li><a href=\"{}\">{}</a><br><small>{}</small></li>", escape(url), escape(name), escape(url)));
    }
    html.push_str("</ul>");
    html
}

const SETTINGS_STYLE: &str = "<style>.card{border:1px solid #e3e3e3;border-radius:12px;padding:18px 20px;margin:14px 0;display:flex;justify-content:space-between;align-items:center}
h2{font-size:16px;margin:0 0 4px}.card small{font-size:13px}.choice{display:flex;background:#f0f0f0;border-radius:10px;padding:4px}
.choice a{display:block;padding:7px 16px;border-radius:7px;text-decoration:none;color:#444;font-size:14px}
.choice a.on{background:#2563eb;color:#fff}
@media (prefers-color-scheme:dark){.card{border-color:#333;background:#222}.choice{background:#2e2e2e}.choice a{color:#ccc}}</style>";

/// The `rhyzen://settings` page.
pub fn settings(s: crate::page::Settings) -> String {
    let choice = |key: &str, current: &str, options: &[(&str, &str)]| {
        let links: String = options
            .iter()
            .map(|(value, label)| {
                let class = if *value == current { " class=\"on\"" } else { "" };
                format!("<a{class} href=\"rhyzen://settings?{key}={value}\">{label}</a>")
            })
            .collect();
        format!("<div class=\"choice\">{links}</div>")
    };
    let theme = choice("theme", s.theme.name(), &[("system", "System"), ("light", "Light"), ("dark", "Dark")]);
    let bionic = choice("bionic", if s.bionic { "on" } else { "off" }, &[("off", "Off"), ("on", "On")]);
    format!(
        "<!doctype html><title>Settings</title>{STYLE}{SETTINGS_STYLE}<h1>Settings</h1>
<div class=\"card\"><div><h2>Display theme</h2><small>For Rhyzen and for sites that offer a dark style</small></div>{theme}</div>
<div class=\"card\"><div><h2>Bionic Reading</h2><small>Bolds the start of every word on every page</small></div>{bionic}</div>
<p><a href=\"about:bookmarks\">Bookmarks</a> · <a href=\"about:history\">History</a></p>"
    )
}

pub fn page(name: &str, store: Option<&Store>) -> String {
    match name {
        "history" => links("History", &store.and_then(|s| s.history(500).ok()).unwrap_or_default()),
        "bookmarks" => links("Bookmarks", &store.and_then(|s| s.bookmarks().ok()).unwrap_or_default()),
        "newtab" => format!(
            "<!doctype html><title>New tab</title>{STYLE}<h1>Rhyzen</h1><p>Type an address above.</p>
             <p><a href=\"about:bookmarks\">Bookmarks</a> · <a href=\"about:history\">History</a></p>"
        ),
        _ => "<!doctype html><title></title>".to_owned(),
    }
}
