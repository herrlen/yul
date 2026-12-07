//! Art einer Seite für den Stapel (Suche, Shopping, Social Media …) – lokal, ohne KI.
//!
//! Reihenfolge der Erkennung:
//! 1. Suchergebnisse an der Adresse (Suchmaschine + Suchpfad/-parameter).
//! 2. Bekannte Domains (Listen unten).
//! 3. Hinweise aus der Seite: `og:type` und schema.org-Typen (JSON-LD), großes Video –
//!    das Seitenskript liefert sie beim Parken als kurzen Text (`PageState::kind`).
//! 4. Muster in der Adresse (`/blog/`, `/produkt/`, `shop.` …).
//!
//! Unbekannte Seiten mit Artikel-Auszeichnung zählen als Blog – große Nachrichtenseiten
//! stehen in der Liste.

use crate::compiler::party::{host_of, site_of_host};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    Search,
    Shopping,
    Social,
    Video,
    News,
    Blog,
    Knowledge,
    Tools,
    Other,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Category::Search,
        Category::Shopping,
        Category::Social,
        Category::Video,
        Category::News,
        Category::Blog,
        Category::Knowledge,
        Category::Tools,
        Category::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Search => "Suche",
            Category::Shopping => "Shopping",
            Category::Social => "Social Media",
            Category::Video => "Video",
            Category::News => "Nachrichten",
            Category::Blog => "Blogs",
            Category::Knowledge => "Wissen",
            Category::Tools => "Werkzeuge",
            Category::Other => "Sonstiges",
        }
    }

    /// Schlüssel in der Datenbank.
    pub fn key(self) -> &'static str {
        match self {
            Category::Search => "search",
            Category::Shopping => "shop",
            Category::Social => "social",
            Category::Video => "video",
            Category::News => "news",
            Category::Blog => "blog",
            Category::Knowledge => "wiki",
            Category::Tools => "tools",
            Category::Other => "other",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.key() == key)
    }
}

/// Einträge ohne Punkt gelten für jede Endung (`amazon` → amazon.de, amazon.com …),
/// mit Punkt für genau diese Domain oder diesen Host samt Subdomains.
const SOCIAL: &[&str] = &[
    "facebook", "instagram", "x.com", "twitter", "tiktok", "linkedin", "reddit", "threads.net",
    "bsky.app", "pinterest", "xing", "snapchat", "discord.com", "tumblr", "mastodon.social",
    "chaos.social", "mastodon.online", "quora", "9gag", "jodel", "vk.com", "telegram.org",
    "web.whatsapp.com", "messenger.com",
];
const VIDEO: &[&str] = &[
    "youtube", "youtu.be", "vimeo", "twitch.tv", "netflix", "dailymotion", "ardmediathek.de",
    "zdf.de", "arte.tv", "joyn.de", "primevideo", "disneyplus", "rtl.de", "plus.rtl.de",
    "wow.tv", "kick.com", "rumble.com", "3sat.de", "mediathek",
];
const SHOPPING: &[&str] = &[
    "amazon", "ebay", "otto.de", "zalando", "idealo.de", "aliexpress", "temu", "etsy",
    "mediamarkt", "saturn.de", "kaufland", "ikea", "galaxus", "aboutyou", "geizhals",
    "alternate.de", "notebooksbilliger.de", "cyberport.de", "conrad.de", "thomann.de",
    "decathlon", "hm.com", "shein", "lidl.de", "aldi-onlineshop.de", "rossmann.de", "dm.de",
    "obi.de", "hornbach.de", "bauhaus.info", "tchibo.de", "mytoys.de", "check24.de",
    "kleinanzeigen.de", "vinted", "apple.com/de/shop", "store.steampowered.com", "bol.com",
    "booking.com", "airbnb",
];
const NEWS: &[&str] = &[
    "spiegel.de", "zeit.de", "faz.net", "sueddeutsche.de", "tagesschau.de", "heise.de",
    "golem.de", "t-online.de", "bild.de", "welt.de", "focus.de", "n-tv.de", "stern.de",
    "taz.de", "handelsblatt.com", "netzpolitik.org", "br.de", "ndr.de", "wdr.de", "mdr.de",
    "swr.de", "zdfheute.de", "deutschlandfunk.de", "tagesspiegel.de", "fr.de", "rnd.de",
    "merkur.de", "chip.de", "computerbild.de", "t3n.de", "nytimes.com", "bbc.com", "bbc.co.uk",
    "theguardian.com", "cnn.com", "reuters.com", "apnews.com", "washingtonpost.com",
    "theverge.com", "arstechnica.com", "derstandard.at", "orf.at", "nzz.ch", "srf.ch",
    "news.ycombinator.com", "kicker.de", "sport1.de", "sportschau.de",
];
const BLOG: &[&str] = &[
    "medium.com", "substack.com", "wordpress.com", "blogspot", "ghost.io", "dev.to",
    "hashnode.dev", "blogger.com", "tumblr.com",
];
const KNOWLEDGE: &[&str] = &[
    "wikipedia.org", "wiktionary.org", "wikimedia.org", "wikihow", "stackoverflow.com",
    "stackexchange.com", "superuser.com", "askubuntu.com", "developer.mozilla.org", "docs.rs",
    "doc.rust-lang.org", "learn.microsoft.com", "duden.de", "leo.org", "dict.cc", "linguee",
    "britannica.com", "arxiv.org", "scholar.google.com", "chefkoch.de", "wetter.com",
    "wetteronline.de", "dwd.de", "geo.de", "planet-wissen.de", "w3schools.com",
];
const TOOLS: &[&str] = &[
    "mail.google.com", "outlook.live.com", "outlook.office.com", "gmx.net", "gmx.de",
    "web.de", "posteo.de", "proton.me", "docs.google.com", "drive.google.com",
    "calendar.google.com", "maps.google.com", "google.com/maps", "notion.so", "github.com",
    "gitlab.com", "chatgpt.com", "claude.ai", "gemini.google.com", "deepl.com",
    "translate.google.com", "office.com", "onedrive.live.com", "dropbox.com", "trello.com",
    "figma.com", "canva.com", "miro.com", "openstreetmap.org", "bahn.de", "paypal.com",
];
/// Suchmaschinen (mit Suchpfad bzw. Suchparameter, siehe [`is_search`]).
const SEARCH: &[&str] = &[
    "google", "bing.com", "duckduckgo.com", "ecosia.org", "startpage.com", "qwant.com",
    "search.brave.com", "yandex", "yahoo", "baidu.com", "kagi.com", "metager.org",
    "search.marginalia.nu", "perplexity.ai", "you.com",
];

/// Ordnet eine Seite ein. `hints`: Hinweise aus der Seite (siehe Moduldoku), sonst leer.
pub fn classify(url: &str, hints: &str) -> Category {
    let Some(host) = host_of(url) else { return Category::Other };
    let site = site_of_host(&host);
    let path_query = url::Url::parse(url)
        .map(|u| format!("{}?{}", u.path(), u.query().unwrap_or_default()).to_lowercase())
        .unwrap_or_default();
    let hit = |list: &[&str]| list.iter().any(|e| matches(e, &host, &site, &path_query));

    if hit(SEARCH) && is_search(&path_query) {
        return Category::Search;
    }
    // Werkzeuge vor Video: google.com/maps, nicht google.com allgemein.
    for (list, cat) in [
        (TOOLS, Category::Tools),
        (SOCIAL, Category::Social),
        (VIDEO, Category::Video),
        (SHOPPING, Category::Shopping),
        (NEWS, Category::News),
        (BLOG, Category::Blog),
        (KNOWLEDGE, Category::Knowledge),
    ] {
        if hit(list) {
            return cat;
        }
    }
    if let Some(cat) = from_hints(hints) {
        return cat;
    }
    let segs: Vec<&str> = path_query.split(['/', '?', '&', '=']).collect();
    let has = |words: &[&str]| segs.iter().any(|s| words.contains(s));
    if host.starts_with("blog.") || has(&["blog", "blogs", "posts"]) {
        return Category::Blog;
    }
    if host.starts_with("shop.") || host.starts_with("store.") || has(&["shop", "produkt", "product", "products", "artikel-kaufen", "warenkorb", "cart", "dp"]) {
        return Category::Shopping;
    }
    if host.starts_with("docs.") || host.starts_with("wiki.") || has(&["wiki", "docs", "faq", "hilfe", "help"]) {
        return Category::Knowledge;
    }
    if hit(SEARCH) {
        return Category::Search;
    }
    Category::Other
}

/// Passt der Listeneintrag `entry` zu Host/Domain/Pfad?
fn matches(entry: &str, host: &str, site: &str, path_query: &str) -> bool {
    // Eintrag mit Pfad: „google.com/maps“.
    if let Some((domain, path)) = entry.split_once('/') {
        return (host == domain || host.ends_with(&format!(".{domain}"))) && path_query.starts_with(&format!("/{path}"));
    }
    if entry.contains('.') {
        return host == entry || host.ends_with(&format!(".{entry}")) || site == entry;
    }
    // Ohne Endung: Name der Domain (vor der Endung), z. B. amazon.de, amazon.co.uk.
    let label = site.split('.').next().unwrap_or(site);
    label == entry || host.split('.').any(|l| l == entry)
}

/// Sieht die Adresse nach einer Ergebnisseite aus?
fn is_search(path_query: &str) -> bool {
    let (path, query) = path_query.split_once('?').unwrap_or((path_query, ""));
    path.starts_with("/search")
        || path == "/s"
        || path.starts_with("/html")
        || path.starts_with("/web")
        || query.split('&').any(|p| matches!(p.split('=').next(), Some("q" | "query" | "p" | "wd" | "text" | "eingabe")))
}

/// Hinweise aus der Seite: Wörter wie `og:article`, `ld:product`, `video`.
fn from_hints(hints: &str) -> Option<Category> {
    let h = hints.to_lowercase();
    let words: Vec<&str> = h.split_whitespace().collect();
    let any = |xs: &[&str]| words.iter().any(|w| xs.contains(w));
    if any(&["og:product", "ld:product", "ld:offer", "ld:aggregateoffer", "og:product.item"]) {
        Some(Category::Shopping)
    } else if any(&["og:video", "og:video.other", "og:video.movie", "og:video.episode", "ld:videoobject"]) && any(&["video"]) {
        Some(Category::Video)
    } else if any(&["ld:newsarticle", "ld:reportagenewsarticle", "ld:liveblogposting"]) {
        Some(Category::News)
    } else if any(&["ld:blogposting", "ld:blog", "og:article", "ld:article"]) {
        Some(Category::Blog)
    } else if any(&["ld:recipe", "ld:faqpage", "ld:howto", "ld:techarticle"]) {
        Some(Category::Knowledge)
    } else if any(&["ld:profilepage", "og:profile"]) {
        Some(Category::Social)
    } else {
        None
    }
}

/// Dauer für den Stapel: „unter 1 Min.“, „12 Min.“, „1 Std. 5 Min.“.
pub fn fmt_duration(ms: i64) -> String {
    let min = ms / 60_000;
    match min {
        0 => "unter 1 Min.".to_owned(),
        1..=59 => format!("{min} Min."),
        _ if min % 60 == 0 => format!("{} Std.", min / 60),
        _ => format!("{} Std. {} Min.", min / 60, min % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Category::*;

    #[test]
    fn known_sites() {
        let cases = [
            ("https://www.google.com/search?q=yul", Search),
            ("https://www.google.de/search?q=wetter", Search),
            ("https://duckduckgo.com/?q=rust", Search),
            ("https://www.bing.com/search?q=x", Search),
            ("https://www.ecosia.org/search?method=index&q=x", Search),
            ("https://www.amazon.de/dp/B0123", Shopping),
            ("https://www.ebay.de/itm/123", Shopping),
            ("https://www.zalando.de/herren/", Shopping),
            ("https://www.instagram.com/someone/", Social),
            ("https://x.com/home", Social),
            ("https://old.reddit.com/r/rust/", Social),
            ("https://www.youtube.com/watch?v=abc", Video),
            ("https://m.youtube.com/", Video),
            ("https://www.ardmediathek.de/", Video),
            ("https://www.spiegel.de/politik/", News),
            ("https://www.heise.de/news/x.html", News),
            ("https://de.wikipedia.org/wiki/Rust", Knowledge),
            ("https://stackoverflow.com/questions/1", Knowledge),
            ("https://someone.medium.com/post", Blog),
            ("https://name.substack.com/p/x", Blog),
            ("https://mail.google.com/mail/u/0/", Tools),
            ("https://www.google.com/maps/place/x", Tools),
            ("https://github.com/herrlen/yul", Tools),
        ];
        for (url, want) in cases {
            assert_eq!(classify(url, ""), want, "{url}");
        }
    }

    #[test]
    fn google_without_search_is_not_search() {
        assert_eq!(classify("https://www.google.com/", ""), Search, "Startseite einer Suchmaschine");
        assert_eq!(classify("https://www.google.com/intl/de/about/", ""), Search);
        assert_ne!(classify("https://www.youtube.com/results?search_query=x", ""), Search, "YouTube bleibt Video");
    }

    #[test]
    fn hints_and_patterns() {
        assert_eq!(classify("https://kleiner-laden.example/x", "og:product"), Shopping);
        assert_eq!(classify("https://kleiner-laden.example/x", "ld:Product ld:Offer"), Shopping);
        assert_eq!(classify("https://tom.example/2026/12/gedanken", "og:article"), Blog);
        assert_eq!(classify("https://zeitung.example/a", "ld:NewsArticle"), News);
        assert_eq!(classify("https://clips.example/v/1", "og:video.other video"), Video);
        assert_eq!(classify("https://clips.example/v/1", "og:video.other"), Other, "ohne Videoelement");
        assert_eq!(classify("https://example.org/blog/eintrag", ""), Blog);
        assert_eq!(classify("https://blog.example.org/", ""), Blog);
        assert_eq!(classify("https://shop.example.org/", ""), Shopping);
        assert_eq!(classify("https://example.org/docs/start", ""), Knowledge);
        assert_eq!(classify("https://example.org/", ""), Other);
        assert_eq!(classify("about:blank", ""), Other);
        // Bekannte Domain schlägt Seitenhinweis.
        assert_eq!(classify("https://www.spiegel.de/x", "og:article"), News);
    }

    #[test]
    fn no_false_label_matches() {
        // „xing“ darf nicht in „boxing.example“ greifen, „ebay“ nicht in „ebayer.example“.
        assert_eq!(classify("https://boxing.example/", ""), Other);
        assert_eq!(classify("https://ebayer.example/", ""), Other);
        assert_eq!(classify("https://notx.com/", ""), Other);
    }

    #[test]
    fn keys_roundtrip() {
        for c in Category::ALL {
            assert_eq!(Category::from_key(c.key()), Some(c));
        }
        assert_eq!(Category::from_key(""), None);
    }

    #[test]
    fn durations() {
        assert_eq!(fmt_duration(20_000), "unter 1 Min.");
        assert_eq!(fmt_duration(12 * 60_000 + 5), "12 Min.");
        assert_eq!(fmt_duration(120 * 60_000), "2 Std.");
        assert_eq!(fmt_duration(65 * 60_000), "1 Std. 5 Min.");
    }
}
